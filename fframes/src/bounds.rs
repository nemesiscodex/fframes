//! Final on-screen boxes of a converted frame's elements.
//!
//! [`FrameBounds::from_tree`] walks a `usvgr::Tree` once and records each element's box in
//! root `viewBox` coordinates after all transforms and font shaping, its effective opacity,
//! and the portion visible on the canvas inside ancestor clip paths.
use std::collections::HashMap;
use std::fmt;

use serde::Serialize;

/// Parts drawn below this share of their group's opacity do not widen the group's box
/// (e.g. a faded-out outline or flash), unless every part of the group is that faint.
pub(crate) const MIN_OPACITY: f32 = 0.2;

/// Axis-aligned box in root `viewBox` units.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Bounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Bounds {
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.width / 2., self.y + self.height / 2.)
    }

    pub fn area(&self) -> f32 {
        self.width * self.height
    }

    pub fn to_array(&self) -> [f32; 4] {
        [self.x, self.y, self.width, self.height]
    }

    pub fn translate(&self, dx: f32, dy: f32) -> Self {
        Self::new(self.x + dx, self.y + dy, self.width, self.height)
    }

    pub fn intersect(&self, other: &Self) -> Option<Self> {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        let (width, height) = (right - left, bottom - top);
        (width > 0. && height > 0.).then_some(Self::new(left, top, width, height))
    }

    pub fn union(&self, other: &Self) -> Self {
        let left = self.x.min(other.x);
        let top = self.y.min(other.y);
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        Self::new(left, top, right - left, bottom - top)
    }

    /// Shortest distance between the edges of two boxes, 0 when they touch or overlap.
    pub fn distance_to(&self, other: &Self) -> f32 {
        let dx = (other.x - self.right()).max(self.x - other.right()).max(0.);
        let dy = (other.y - self.bottom())
            .max(self.y - other.bottom())
            .max(0.);
        dx.hypot(dy)
    }

    pub(crate) fn union_into(target: &mut Option<Self>, other: Option<Self>) {
        if let Some(other) = other {
            *target = Some(match *target {
                Some(current) => current.union(&other),
                None => other,
            });
        }
    }
}

impl From<usvgr::Rect> for Bounds {
    fn from(rect: usvgr::Rect) -> Self {
        Self::new(rect.x(), rect.y(), rect.width(), rect.height())
    }
}

/// Kind of SVG node represented by an [`ElementBounds`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementKind {
    Group,
    Text,
    Shape,
    Image,
}

/// Measured box and visibility of one element in paint order.
#[derive(Debug, Clone)]
pub struct ElementBounds {
    name: Option<Box<str>>,
    kind: ElementKind,
    bounds: Bounds,
    visible_bounds: Option<Bounds>,
    opacity: f32,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) parent: Option<usize>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) owner: Option<usize>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) subtree_end: usize,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fill_opacity: f32,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) masked: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) painted: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) clip: Option<Bounds>,
}

impl ElementBounds {
    /// The element's SVG `id`, if non-empty.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub fn kind(&self) -> ElementKind {
        self.kind
    }

    /// Final box after all transforms: shaped line box for text, stroke box for shapes,
    /// union of visible-opacity parts for groups. Not clipped by clip paths or the canvas.
    pub fn bounds(&self) -> Bounds {
        self.bounds
    }

    /// Painted portion of [`Self::bounds`] left on the canvas inside ancestor clip paths
    /// (approximated by each clip path's bounding box). `None` when invisible, clipped away,
    /// or off-canvas.
    pub fn visible_bounds(&self) -> Option<Bounds> {
        self.visible_bounds
    }

    /// Effective opacity: product of ancestor group opacities and the element's own opacity
    /// (for shapes and text, the higher of fill or stroke opacity).
    pub fn opacity(&self) -> f32 {
        self.opacity
    }
}

/// Why [`FrameBounds::get`] did not resolve to a single element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupError {
    Missing,
    Ambiguous { count: usize },
}

impl fmt::Display for LookupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("no element with that id"),
            Self::Ambiguous { count } => write!(f, "{count} elements share that id"),
        }
    }
}

impl std::error::Error for LookupError {}

#[derive(Debug, Clone, Copy)]
enum NameSlot {
    One(usize),
    Many(usize),
}

/// Every element of a converted frame in paint order, with exact boxes.
#[derive(Debug, Clone)]
pub struct FrameBounds {
    elements: Vec<ElementBounds>,
    by_name: HashMap<Box<str>, NameSlot>,
    canvas: Bounds,
}

/// Result of mapping an SVG `id` during [`FrameBounds::build_with`].
pub(crate) struct MappedId {
    pub name: Option<Box<str>>,
    pub exclude_from_parent: bool,
}

impl FrameBounds {
    /// Walks `tree` once and collects every element's bounds.
    pub fn from_tree(tree: &usvgr::Tree) -> Self {
        Self::build(tree, &mut |_, _| {})
    }

    pub(crate) fn build<'t>(
        tree: &'t usvgr::Tree,
        visit: &mut dyn FnMut(usize, &'t usvgr::Node),
    ) -> Self {
        Self::build_with(
            tree,
            &|id| MappedId {
                name: (!id.is_empty()).then(|| Box::from(id)),
                exclude_from_parent: false,
            },
            visit,
        )
    }

    /// Walks `tree` once, letting callers customize how SVG `id`s are indexed
    /// and observe each node alongside its index.
    pub(crate) fn build_with<'t>(
        tree: &'t usvgr::Tree,
        map_id: &dyn Fn(&str) -> MappedId,
        visit: &mut dyn FnMut(usize, &'t usvgr::Node),
    ) -> Self {
        let mut walk = Walk {
            elements: Vec::with_capacity(tree.root().children().len().max(64)),
            by_name: HashMap::new(),
            canvas: tree.view_box().rect.to_rect().into(),
            map_id,
            visit,
        };
        walk.children(
            tree.root(),
            &Inherited {
                opacity: 1.,
                clip: None,
                #[cfg(not(target_arch = "wasm32"))]
                parent: None,
                #[cfg(not(target_arch = "wasm32"))]
                owner: None,
                #[cfg(not(target_arch = "wasm32"))]
                masked: false,
            },
        );
        Self {
            elements: walk.elements,
            by_name: walk.by_name,
            canvas: walk.canvas,
        }
    }

    /// Elements in paint order; descendants immediately follow their ancestor group.
    pub fn elements(&self) -> &[ElementBounds] {
        &self.elements
    }

    /// The frame's `viewBox`.
    pub fn canvas(&self) -> Bounds {
        self.canvas
    }

    /// Looks up the single element with SVG `id == name`.
    pub fn get(&self, name: &str) -> Result<&ElementBounds, LookupError> {
        self.find(name).map(|index| &self.elements[index])
    }

    pub(crate) fn find(&self, name: &str) -> Result<usize, LookupError> {
        match self.by_name.get(name) {
            None => Err(LookupError::Missing),
            Some(&NameSlot::One(index)) => Ok(index),
            Some(&NameSlot::Many(count)) => Err(LookupError::Ambiguous { count }),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn is_within(&self, index: usize, ancestor: usize) -> bool {
        (ancestor..self.elements[ancestor].subtree_end).contains(&index)
    }

    #[cfg(all(feature = "compile-time-svgtree", not(target_arch = "wasm32")))]
    pub(crate) fn ancestors(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(self.elements[index].parent, |&i| self.elements[i].parent)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn painted_parts<'a>(
        &'a self,
        index: usize,
        skip_group: impl Fn(usize) -> bool + 'a,
    ) -> impl Iterator<Item = usize> + 'a {
        let mut skip_until = index;
        (index..self.elements[index].subtree_end).filter(move |&at| {
            let element = &self.elements[at];
            if at < skip_until {
                return false;
            }
            if at != index && element.kind == ElementKind::Group && skip_group(at) {
                skip_until = element.subtree_end;
                return false;
            }
            element.kind != ElementKind::Group && element.painted
        })
    }

    #[cfg(all(feature = "compile-time-svgtree", not(target_arch = "wasm32")))]
    pub(crate) fn is_shown(&self, index: usize, skip_group: impl Fn(usize) -> bool) -> bool {
        self.painted_parts(index, skip_group).any(|part| {
            let part = &self.elements[part];
            part.opacity >= MIN_OPACITY && part.visible_bounds.is_some()
        })
    }
}

struct Inherited {
    opacity: f32,
    clip: Option<Bounds>,
    #[cfg(not(target_arch = "wasm32"))]
    parent: Option<usize>,
    #[cfg(not(target_arch = "wasm32"))]
    owner: Option<usize>,
    #[cfg(not(target_arch = "wasm32"))]
    masked: bool,
}

struct Walk<'t, 'v> {
    elements: Vec<ElementBounds>,
    by_name: HashMap<Box<str>, NameSlot>,
    canvas: Bounds,
    map_id: &'v dyn Fn(&str) -> MappedId,
    visit: &'v mut dyn FnMut(usize, &'t usvgr::Node),
}

#[derive(Default, Clone, Copy)]
struct GroupBoxes {
    seen_bounds: Option<Bounds>,
    seen_visible: Option<Bounds>,
    all_bounds: Option<Bounds>,
    all_visible: Option<Bounds>,
}

impl GroupBoxes {
    fn merge(&mut self, other: Self) {
        Bounds::union_into(&mut self.seen_bounds, other.seen_bounds);
        Bounds::union_into(&mut self.seen_visible, other.seen_visible);
        Bounds::union_into(&mut self.all_bounds, other.all_bounds);
        Bounds::union_into(&mut self.all_visible, other.all_visible);
    }
}

fn has_geometry(bounds: &Bounds) -> bool {
    bounds.width > 0. || bounds.height > 0.
}

pub(crate) fn paint_opacity(fill: Option<&usvgr::Fill>, stroke: Option<&usvgr::Stroke>) -> f32 {
    let fill = fill.map_or(0., |fill| fill.opacity().get());
    let stroke = stroke.map_or(0., |stroke| stroke.opacity().get());
    fill.max(stroke)
}

fn clip_box(transform: usvgr::Transform, clip: &usvgr::ClipPath) -> Option<Bounds> {
    let transform = transform.pre_concat(clip.transform());
    let own = Bounds::from(clip.root().abs_bounding_box().transform(transform)?);
    match clip.clip_path() {
        Some(inner) => own.intersect(&clip_box(transform, inner)?),
        None => Some(own),
    }
}

fn leaf_path(path: &usvgr::Path) -> (ElementKind, f32, f32, bool, Option<Bounds>) {
    // A 2-verb path (e.g. `<line>`) has zero interior area even if `fill="none"` was omitted.
    let fill_opacity = if path.data().verbs().len() > 2 {
        path.fill().map_or(0., |fill| fill.opacity().get())
    } else {
        0.
    };
    (
        ElementKind::Shape,
        paint_opacity(path.fill(), path.stroke()),
        fill_opacity,
        path.visibility() == usvgr::Visibility::Visible,
        Some(path.abs_stroke_bounding_box().into()),
    )
}

impl<'t> Walk<'t, '_> {
    fn children(&mut self, group: &'t usvgr::Group, inherited: &Inherited) -> GroupBoxes {
        let mut boxes = GroupBoxes::default();
        for node in group.children() {
            boxes.merge(self.node(node, inherited));
        }
        boxes
    }

    fn node(&mut self, node: &'t usvgr::Node, inherited: &Inherited) -> GroupBoxes {
        let index = self.elements.len();
        let MappedId {
            name,
            exclude_from_parent,
        } = (self.map_id)(node.id());
        let named = name.is_some();
        let abs_transform = node.abs_transform();
        let (kind, own_opacity, own_fill, visible, bounds) = match node {
            usvgr::Node::Group(group) => {
                (ElementKind::Group, group.opacity().get(), 0., true, None)
            }
            usvgr::Node::Path(path) => leaf_path(path),
            usvgr::Node::FastShape(shape) => leaf_path(shape.path()),
            usvgr::Node::Image(image) => (
                ElementKind::Image,
                1.,
                0.,
                image.visibility() == usvgr::Visibility::Visible,
                Some(image.abs_bounding_box().into()),
            ),
            usvgr::Node::Text(text) => {
                let (mut opacity, mut visible) = (0.0_f32, false);
                for span in text.chunks().iter().flat_map(usvgr::TextChunk::spans) {
                    if span.visibility() == usvgr::Visibility::Visible {
                        visible = true;
                        opacity = opacity.max(paint_opacity(span.fill(), span.stroke()));
                    }
                }
                (
                    ElementKind::Text,
                    opacity,
                    0.,
                    visible,
                    Some(text.abs_bounding_box().into()),
                )
            }
        };

        if let Some(name) = &name {
            self.by_name
                .entry(name.clone())
                .and_modify(|slot| {
                    *slot = NameSlot::Many(match *slot {
                        NameSlot::One(_) => 2,
                        NameSlot::Many(n) => n + 1,
                    });
                })
                .or_insert(NameSlot::One(index));
        }

        let opacity = inherited.opacity * own_opacity;
        let finite = abs_transform.is_finite();
        let empty = Bounds::new(abs_transform.tx, abs_transform.ty, 0., 0.);
        self.elements.push(ElementBounds {
            name,
            kind,
            bounds: bounds.filter(|_| finite).unwrap_or(empty),
            visible_bounds: None,
            opacity,
            #[cfg(not(target_arch = "wasm32"))]
            parent: inherited.parent,
            #[cfg(not(target_arch = "wasm32"))]
            owner: inherited.owner,
            #[cfg(not(target_arch = "wasm32"))]
            subtree_end: index + 1,
            #[cfg(not(target_arch = "wasm32"))]
            fill_opacity: inherited.opacity * own_fill,
            #[cfg(not(target_arch = "wasm32"))]
            masked: inherited.masked,
            #[cfg(not(target_arch = "wasm32"))]
            painted: false,
            #[cfg(not(target_arch = "wasm32"))]
            clip: inherited.clip,
        });
        (self.visit)(index, node);

        let usvgr::Node::Group(group) = node else {
            let element = &mut self.elements[index];
            let painted = finite && visible && opacity > 0. && has_geometry(&element.bounds);
            #[cfg(not(target_arch = "wasm32"))]
            {
                element.painted = painted;
            }
            if painted {
                let mut vis = element.bounds.intersect(&self.canvas);
                if let Some(clip) = inherited.clip {
                    vis = vis.and_then(|v| v.intersect(&clip));
                }
                element.visible_bounds = vis;
            }
            let seen = painted && opacity >= MIN_OPACITY * inherited.opacity;
            return GroupBoxes {
                seen_bounds: seen.then_some(element.bounds),
                seen_visible: seen.then_some(element.visible_bounds).flatten(),
                all_bounds: has_geometry(&element.bounds).then_some(element.bounds),
                all_visible: element.visible_bounds,
            };
        };

        let clip = match group.clip_path() {
            Some(clip_path) => match clip_box(abs_transform, clip_path) {
                Some(clip) => match inherited.clip {
                    Some(parent) => match parent.intersect(&clip) {
                        Some(both) => Some(both),
                        None => Some(Bounds::new(0., 0., 0., 0.)),
                    },
                    None => Some(clip),
                },
                None => Some(Bounds::new(0., 0., 0., 0.)),
            },
            None => inherited.clip,
        };

        let child_inherited = Inherited {
            opacity,
            clip,
            #[cfg(not(target_arch = "wasm32"))]
            parent: Some(index),
            #[cfg(not(target_arch = "wasm32"))]
            owner: if named { Some(index) } else { inherited.owner },
            #[cfg(not(target_arch = "wasm32"))]
            masked: inherited.masked || group.mask().is_some(),
        };
        let _ = (named, own_fill);
        let child_boxes = self.children(group, &child_inherited);

        let group_bounds = child_boxes
            .seen_bounds
            .or(child_boxes.all_bounds)
            .unwrap_or(empty);
        let group_visible = if child_boxes.seen_bounds.is_some() {
            child_boxes.seen_visible
        } else {
            child_boxes.all_visible
        };
        #[cfg(not(target_arch = "wasm32"))]
        let subtree_end = self.elements.len();
        let element = &mut self.elements[index];
        element.bounds = group_bounds;
        element.visible_bounds = group_visible;
        #[cfg(not(target_arch = "wasm32"))]
        {
            element.subtree_end = subtree_end;
        }

        if exclude_from_parent {
            GroupBoxes::default()
        } else if own_opacity < MIN_OPACITY {
            GroupBoxes {
                seen_bounds: None,
                seen_visible: None,
                all_bounds: child_boxes.all_bounds,
                all_visible: child_boxes.all_visible,
            }
        } else {
            child_boxes
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dm_sans() -> (usvgr::Options<'static>, usvgr::fontdb::Database) {
        let mut fontdb = usvgr::fontdb::Database::new();
        fontdb
            .load_font_file(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../cargo-fframes/templates/DMSans-Medium.ttf"
            ))
            .expect("template font is in the repository");
        let options = usvgr::Options {
            font_family: "DM Sans".to_owned(),
            ..Default::default()
        };
        (options, fontdb)
    }

    fn bounds_of(svg: &str) -> FrameBounds {
        let (options, fontdb) = dm_sans();
        FrameBounds::from_tree(&usvgr::Tree::from_str(svg, &options, &fontdb).unwrap())
    }

    #[test]
    fn text_box_is_the_line_box_not_the_ink() {
        let fb = bounds_of(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200">
                <text id="low" x="10" y="100" font-size="80">x</text>
                <text id="tall" x="200" y="100" font-size="80">Hy</text>
            </svg>"#,
        );
        let low = fb.get("low").unwrap().bounds();
        let tall = fb.get("tall").unwrap().bounds();

        assert!((low.height - tall.height).abs() < 0.01, "{low:?} {tall:?}");
        assert!((low.y - tall.y).abs() < 0.01, "{low:?} {tall:?}");
        assert!(low.height > 80., "taller than em box: {low:?}");
    }

    #[test]
    fn clip_paths_cut_visible_bounds_not_bounds() {
        let fb = bounds_of(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200">
                <clipPath id="c"><rect x="0" y="0" width="50" height="50"/></clipPath>
                <g id="window" transform="translate(100 20)" clip-path="url(#c)">
                    <rect id="wide" x="0" y="0" width="200" height="40" fill="red"/>
                </g>
            </svg>"#,
        );
        let window = fb.get("window").unwrap();
        assert_eq!(window.bounds(), Bounds::new(100., 20., 200., 40.));
        assert_eq!(
            window.visible_bounds(),
            Some(Bounds::new(100., 20., 50., 40.))
        );
        assert_eq!(
            fb.get("wide").unwrap().visible_bounds(),
            Some(Bounds::new(100., 20., 50., 40.))
        );
    }

    #[test]
    fn boxes_are_final_and_opacity_multiplies() {
        let fb = bounds_of(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="960" height="540">
                <g id="camera" transform="translate(300 200) scale(2)" opacity="0.5">
                    <g id="chef">
                        <rect id="hat" x="10" y="10" width="20" height="30" fill="#fff" fill-opacity="0.5"/>
                    </g>
                    <rect id="wings" x="-400" y="0" width="10" height="10" fill="#000"/>
                </g>
                <rect x="0" y="0" width="10" height="10" fill="none"/>
            </svg>"##,
        );
        assert_eq!(fb.canvas(), Bounds::new(0., 0., 1920., 1080.));
        let hat = fb.get("hat").unwrap();
        assert_eq!(hat.kind(), ElementKind::Shape);
        assert_eq!(hat.bounds(), Bounds::new(320., 220., 40., 60.));
        assert!((hat.opacity() - 0.25).abs() < 1e-6);
        assert_eq!(fb.get("chef").unwrap().bounds(), hat.bounds());
        assert_eq!(fb.get("wings").unwrap().visible_bounds(), None);
        assert_eq!(fb.elements().last().unwrap().visible_bounds(), None);
        assert_eq!(fb.get("nobody").unwrap_err(), LookupError::Missing);
    }

    #[test]
    fn faded_child_does_not_widen_group_box() {
        let fb = bounds_of(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200">
                <g id="card">
                    <rect x="10" y="10" width="50" height="50" fill="#fff"/>
                    <rect x="0" y="0" width="300" height="150" fill="#fff" opacity="0.05"/>
                </g>
            </svg>"##,
        );
        assert_eq!(
            fb.get("card").unwrap().bounds(),
            Bounds::new(10., 10., 50., 50.)
        );
    }

    #[test]
    fn hidden_text_is_not_visible() {
        let fb = bounds_of(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200">
                <text id="hidden" x="10" y="50" font-size="20" visibility="hidden">hidden</text>
                <text id="spans" x="10" y="100" font-size="20"><tspan visibility="hidden">a</tspan><tspan visibility="hidden">b</tspan></text>
                <text id="half" x="10" y="150" font-size="20"><tspan visibility="hidden">a</tspan><tspan>b</tspan></text>
            </svg>"#,
        );
        assert_eq!(fb.get("hidden").unwrap().visible_bounds(), None);
        assert_eq!(fb.get("spans").unwrap().visible_bounds(), None);
        assert!(fb.get("half").unwrap().visible_bounds().is_some());
    }

    #[test]
    fn duplicate_names_are_ambiguous() {
        let fb = bounds_of(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
                <rect id="a" width="10" height="10"/><rect id="a" x="20" width="10" height="10"/>
            </svg>"#,
        );
        assert_eq!(
            fb.get("a").unwrap_err(),
            LookupError::Ambiguous { count: 2 }
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn previewer_bounds_reads_animated_frame() {
        struct Moving;
        impl crate::Video for Moving {
            const FPS: usize = 10;
            const WIDTH: usize = 200;
            const HEIGHT: usize = 100;

            fn duration(&self) -> crate::Duration<'_> {
                crate::Duration::Frames(5)
            }

            fn audio(&self) -> crate::AudioMap<'_> {
                crate::AudioMap::none()
            }

            fn render_frame<'a>(
                &'a self,
                frame: crate::Frame,
                _ctx: &crate::FFramesContext<'a, '_>,
            ) -> crate::Svgr<'a> {
                let x = frame.index * 10;
                crate::svgr!(
                    <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100" width="200" height="100">
                        <rect id="box" x={x} y="10" width="30" height="20" fill="#fff" />
                    </svg>
                )
            }
        }

        let video = Moving;
        let mut previewer =
            crate::Previewer::new(&video, &crate::RenderOptions::default()).unwrap();
        let fb = previewer.bounds(3).unwrap();
        assert_eq!(
            fb.get("box").unwrap().bounds(),
            Bounds::new(30., 10., 30., 20.)
        );
    }
}
