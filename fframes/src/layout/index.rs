use std::collections::HashMap;

use super::{Bounds, MIN_OPACITY, Relation, role};

/// Every element of a converted frame in paint order, with exact boxes. Built by one walk
/// over the tree.
///
/// The position of an element in [`Layout::elements`] is its paint order: an element is
/// painted over everything before it. The descendants of an element follow it directly.
#[derive(Debug, Clone)]
pub struct Layout {
    elements: Vec<Element>,
    by_name: HashMap<Box<str>, NameSlot>,
    canvas: Bounds,
}

#[derive(Debug, Clone, Copy)]
enum NameSlot {
    One(usize),
    Many(usize),
}

#[derive(Debug, Clone)]
#[cfg_attr(
    target_arch = "wasm32",
    expect(dead_code, reason = "the checks and pins read these")
)]
pub struct Element {
    pub(crate) name: Option<Box<str>>,
    pub(crate) kind: ElementKind,
    pub(crate) bounds: Bounds,
    pub(crate) visible_bounds: Option<Bounds>,
    pub(crate) opacity: f32,
    /// [`Element::opacity`] with the fill opacity alone: how much of what is under it a shape
    /// hides. 0 for everything but filled shapes.
    pub(crate) fill_opacity: f32,
    /// The nearest ancestor with a name: the card a text is on.
    pub(crate) owner: Option<usize>,
    pub(crate) parent: Option<usize>,
    /// Descendants are `index + 1..subtree_end`.
    pub(crate) subtree_end: usize,
    /// Under a mask: what is painted cannot be told from the boxes.
    pub(crate) masked: bool,
    /// A leaf that paints something somewhere, on the canvas or not.
    pub(crate) painted: bool,
    /// The box the clip paths of the groups above it leave.
    pub(crate) clip: Option<Bounds>,
}

impl Element {
    /// The `id`, or the name of a label. `None` for an element without one.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// The box after all transforms: the line box of the shaped text (the advance of its
    /// glyphs by the font's ascent and descent, not the ink), the stroke box of a shape.
    /// For a group, the union of its painted parts without the labels in it (a label is not
    /// part of what it is drawn in), leaving out parts at less than a fifth of the group's
    /// opacity (an outline drawn at 0 between flashes); of all of them when every part is
    /// that faint. Clip paths and the canvas do not cut it.
    pub fn bounds(&self) -> Bounds {
        self.bounds
    }

    /// The painted part of [`Element::bounds`] that is left on the canvas, cut by the box of
    /// every clip path above it. An approximation: a round clip path cuts like its box.
    /// `None` when nothing of it is painted there: fully transparent, clipped away or off
    /// the canvas.
    pub fn visible_bounds(&self) -> Option<Bounds> {
        self.visible_bounds
    }

    /// The product of the opacities of the element and its groups. For shapes and text it
    /// includes the fill or stroke opacity, whichever is higher.
    pub fn opacity(&self) -> f32 {
        self.opacity
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ElementKind {
    Text,
    /// A path or a basic shape.
    Shape,
    Image,
    Group,
    /// A group made by [`super::label`]: its children are the label's body.
    Label {
        relation: Relation,
    },
}

/// Why [`Layout::get`] found no single element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupError {
    Missing,
    Ambiguous { count: usize },
}

#[cfg_attr(
    target_arch = "wasm32",
    expect(dead_code, reason = "the checks and pins read these")
)]
impl Layout {
    pub fn from_tree(tree: &usvgr::Tree) -> Self {
        Self::build(tree, &mut |_, _| {})
    }

    /// [`Layout::from_tree`] that also calls `visit` with each element's index and node.
    pub(crate) fn build<'t>(
        tree: &'t usvgr::Tree,
        visit: &mut dyn FnMut(usize, &'t usvgr::Node),
    ) -> Self {
        let mut walk = Walk {
            elements: Vec::with_capacity(tree.root().children().len().max(64)),
            by_name: HashMap::new(),
            canvas: tree.view_box().rect.to_rect().into(),
            visit,
        };
        walk.children(
            tree.root(),
            &Inherited {
                opacity: 1.,
                clip: None,
                masked: false,
                parent: None,
                owner: None,
            },
        );
        Self {
            elements: walk.elements,
            by_name: walk.by_name,
            canvas: walk.canvas,
        }
    }

    pub fn elements(&self) -> &[Element] {
        &self.elements
    }

    /// The `viewBox` of the frame.
    pub fn canvas(&self) -> Bounds {
        self.canvas
    }

    /// The one element named `name`.
    pub fn get(&self, name: &str) -> Result<&Element, LookupError> {
        self.find(name).map(|index| &self.elements[index])
    }

    pub(crate) fn find(&self, name: &str) -> Result<usize, LookupError> {
        match self.by_name.get(name) {
            None => Err(LookupError::Missing),
            Some(&NameSlot::One(index)) => Ok(index),
            Some(&NameSlot::Many(count)) => Err(LookupError::Ambiguous { count }),
        }
    }

    /// `index` is `ancestor` or one of its descendants.
    pub(crate) fn is_within(&self, index: usize, ancestor: usize) -> bool {
        (ancestor..self.elements[ancestor].subtree_end).contains(&index)
    }

    /// The leaves of `index` that paint something somewhere (itself when it is one), without
    /// the labels drawn inside it.
    pub(crate) fn painted_parts(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        parts(&self.elements, index).filter(|&part| self.elements[part].painted)
    }

    /// Whether labels pinned to the element can show: a part of it that is not faded out is
    /// on the canvas.
    pub(crate) fn is_shown(&self, index: usize) -> bool {
        self.painted_parts(index).any(|part| {
            let part = &self.elements[part];
            part.opacity >= MIN_OPACITY && part.visible_bounds.is_some()
        })
    }

    /// The groups above `index`, nearest first.
    #[cfg(all(
        not(target_arch = "wasm32"),
        any(feature = "cli", feature = "compile-time-svgtree")
    ))]
    pub(crate) fn ancestors(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(self.elements[index].parent, |&i| self.elements[i].parent)
    }
}

/// What a node takes over from the groups above it.
struct Inherited {
    opacity: f32,
    clip: Option<Bounds>,
    masked: bool,
    parent: Option<usize>,
    owner: Option<usize>,
}

struct Walk<'t, 'v> {
    elements: Vec<Element>,
    by_name: HashMap<Box<str>, NameSlot>,
    canvas: Bounds,
    visit: &'v mut dyn FnMut(usize, &'t usvgr::Node),
}

fn has_geometry(bounds: &Bounds) -> bool {
    bounds.width > 0. || bounds.height > 0.
}

/// The text, shapes and images of `index` (itself when it is one), without the labels drawn
/// inside it.
fn parts(elements: &[Element], index: usize) -> impl Iterator<Item = usize> + '_ {
    let mut skip_until = index;
    (index..elements[index].subtree_end).filter(move |&at| {
        let element = &elements[at];
        if at < skip_until {
            return false;
        }
        if at != index && matches!(element.kind, ElementKind::Label { .. }) {
            skip_until = element.subtree_end;
        }
        !matches!(element.kind, ElementKind::Group | ElementKind::Label { .. })
    })
}

pub(super) fn paint_opacity(fill: Option<&usvgr::Fill>, stroke: Option<&usvgr::Stroke>) -> f32 {
    let fill = fill.map_or(0., |fill| fill.opacity().get());
    let stroke = stroke.map_or(0., |stroke| stroke.opacity().get());
    fill.max(stroke)
}

/// The box a clip path leaves of a group, in canvas units.
fn clip_box(transform: usvgr::Transform, clip: &usvgr::ClipPath) -> Option<Bounds> {
    let transform = transform.pre_concat(clip.transform());
    let own = Bounds::from(clip.root().abs_bounding_box().transform(transform)?);
    match clip.clip_path() {
        Some(inner) => own.intersect(&clip_box(transform, inner)?),
        None => Some(own),
    }
}

/// Accumulated leaf boxes for a group, split into parts above the group's opacity floor and
/// all parts (fallback when every part is fainter).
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
        let id = node.id();
        let mut name: Option<Box<str>> = (!id.is_empty()).then(|| Box::from(id));
        let abs_transform = node.abs_transform();
        let (kind, own_opacity, own_fill, visible, bounds) = match node {
            usvgr::Node::Group(group) => {
                let kind = match role::decode(id) {
                    Some((label, relation)) => {
                        name = Some(label.into());
                        ElementKind::Label { relation }
                    }
                    None => ElementKind::Group,
                };
                (kind, group.opacity().get(), 0., true, None)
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
        let is_label = matches!(kind, ElementKind::Label { .. });
        let named = name.is_some();
        let opacity = inherited.opacity * own_opacity;
        let finite = abs_transform.is_finite();
        let empty = Bounds::new(abs_transform.tx, abs_transform.ty, 0., 0.);
        self.elements.push(Element {
            owner: inherited.owner,
            parent: inherited.parent,
            name,
            kind,
            bounds: bounds.filter(|_| finite).unwrap_or(empty),
            visible_bounds: None,
            opacity,
            fill_opacity: inherited.opacity * own_fill,
            subtree_end: index + 1,
            masked: inherited.masked,
            painted: false,
            clip: inherited.clip,
        });
        (self.visit)(index, node);

        let usvgr::Node::Group(group) = node else {
            let element = &mut self.elements[index];
            element.painted = finite && visible && opacity > 0. && has_geometry(&element.bounds);
            if element.painted {
                let mut vis = element.bounds.intersect(&self.canvas);
                if let Some(clip) = inherited.clip {
                    vis = vis.and_then(|v| v.intersect(&clip));
                }
                element.visible_bounds = vis;
            }
            let seen = element.painted && opacity >= MIN_OPACITY * inherited.opacity;
            return GroupBoxes {
                seen_bounds: seen.then_some(element.bounds),
                seen_visible: seen.then_some(element.visible_bounds).flatten(),
                all_bounds: has_geometry(&element.bounds).then_some(element.bounds),
                all_visible: element.visible_bounds,
            };
        };

        let clip = match group.clip_path() {
            Some(clip) => match (inherited.clip, clip_box(abs_transform, clip)) {
                (Some(outer), Some(own)) => outer.intersect(&own),
                (None, own) => own,
                (Some(_), None) => None,
            }
            // A clip that leaves nothing hides everything below, like a zero-sized box.
            .or(Some(Bounds::new(0., 0., 0., 0.))),
            None => inherited.clip,
        };
        let mut boxes = self.children(
            group,
            &Inherited {
                opacity,
                clip,
                parent: Some(index),
                masked: inherited.masked || group.mask().is_some(),
                owner: if named { Some(index) } else { inherited.owner },
            },
        );

        self.elements[index].subtree_end = self.elements.len();
        let (bounds, visible) = if boxes.seen_bounds.is_some() {
            (boxes.seen_bounds, boxes.seen_visible)
        } else {
            (boxes.all_bounds, boxes.all_visible)
        };
        let element = &mut self.elements[index];
        if finite {
            element.bounds = bounds.unwrap_or(element.bounds);
            element.visible_bounds = visible.filter(|_| opacity > 0.);
        }

        if is_label {
            return GroupBoxes::default();
        }
        // Only a group with its own opacity < 1 changes the floor `MIN_OPACITY * opacity`
        // seen by its parent; rescan its parts once when it can still contribute.
        if own_opacity < 1. {
            let floor = MIN_OPACITY * inherited.opacity;
            boxes.seen_bounds = None;
            boxes.seen_visible = None;
            if opacity >= floor {
                for part in parts(&self.elements, index) {
                    let part = &self.elements[part];
                    if part.painted && part.opacity >= floor {
                        Bounds::union_into(&mut boxes.seen_bounds, Some(part.bounds));
                        Bounds::union_into(&mut boxes.seen_visible, part.visible_bounds);
                    }
                }
            }
        }
        boxes
    }
}

fn leaf_path(path: &usvgr::Path) -> (ElementKind, f32, f32, bool, Option<Bounds>) {
    (
        ElementKind::Shape,
        paint_opacity(path.fill(), path.stroke()),
        path.fill().map_or(0., |fill| fill.opacity().get()),
        path.visibility() == usvgr::Visibility::Visible,
        Some(path.abs_stroke_bounding_box().into()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tests::dm_sans;

    fn layout(svg: &str) -> Layout {
        let (options, fontdb) = dm_sans();
        Layout::from_tree(&usvgr::Tree::from_str(svg, &options, &fontdb).unwrap())
    }

    #[test]
    fn text_box_is_the_line_box_not_the_ink() {
        let layout = layout(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200">
                <text id="low" x="10" y="100" font-size="80">x</text>
                <text id="tall" x="200" y="100" font-size="80">Hy</text>
            </svg>"#,
        );
        let low = layout.get("low").unwrap().bounds;
        let tall = layout.get("tall").unwrap().bounds;

        // An "x" has no ascender or descender, "Hy" has both: the ink differs, the line not.
        assert!((low.height - tall.height).abs() < 0.01, "{low:?} {tall:?}");
        assert!((low.y - tall.y).abs() < 0.01, "{low:?} {tall:?}");
        assert!(low.height > 80., "taller than the em box: {low:?}");
    }

    #[test]
    fn clip_paths_cut_the_visible_box_not_the_box() {
        let layout = layout(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200">
                <clipPath id="c"><rect x="0" y="0" width="50" height="50"/></clipPath>
                <g id="window" transform="translate(100 20)" clip-path="url(#c)">
                    <rect id="wide" x="0" y="0" width="200" height="40" fill="red"/>
                </g>
            </svg>"#,
        );
        let window = layout.get("window").unwrap();
        assert_eq!(window.bounds, Bounds::new(100., 20., 200., 40.));
        assert_eq!(
            window.visible_bounds,
            Some(Bounds::new(100., 20., 50., 40.))
        );
        assert_eq!(
            layout.get("wide").unwrap().visible_bounds,
            Some(Bounds::new(100., 20., 50., 40.))
        );
    }

    #[test]
    fn boxes_are_final_and_opacity_multiplies() {
        let layout = layout(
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
        assert_eq!(layout.canvas(), Bounds::new(0., 0., 1920., 1080.));
        let hat = layout.get("hat").unwrap();
        assert_eq!(hat.bounds, Bounds::new(320., 220., 40., 60.));
        assert!((hat.opacity - 0.25).abs() < 1e-6);
        assert_eq!(layout.get("chef").unwrap().bounds, hat.bounds);
        assert_eq!(
            layout.elements()[layout.find("hat").unwrap()].owner,
            layout.find("chef").ok()
        );
        assert_eq!(layout.get("wings").unwrap().visible_bounds, None);
        let unpainted = layout.elements().last().unwrap();
        assert_eq!(unpainted.visible_bounds, None);
        assert_eq!(layout.get("nobody").unwrap_err(), LookupError::Missing);
    }

    #[test]
    fn hidden_text_is_not_visible() {
        let layout = layout(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200">
                <text id="hidden" x="10" y="50" font-size="20" visibility="hidden">hidden</text>
                <text id="spans" x="10" y="100" font-size="20"><tspan visibility="hidden">a</tspan><tspan visibility="hidden">b</tspan></text>
                <text id="half" x="10" y="150" font-size="20"><tspan visibility="hidden">a</tspan><tspan>b</tspan></text>
            </svg>"#,
        );
        assert_eq!(layout.get("hidden").unwrap().visible_bounds, None);
        assert_eq!(layout.get("spans").unwrap().visible_bounds, None);
        assert!(layout.get("half").unwrap().visible_bounds.is_some());
    }

    #[test]
    fn duplicate_names_are_ambiguous() {
        let layout = layout(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
                <rect id="a" width="10" height="10"/><rect id="a" x="20" width="10" height="10"/>
            </svg>"#,
        );
        assert_eq!(
            layout.get("a").unwrap_err(),
            LookupError::Ambiguous { count: 2 }
        );
    }
}
