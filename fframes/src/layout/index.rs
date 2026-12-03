use std::collections::HashMap;

use std::ops::Range;

use serde::Serialize;

use super::role::{self, Role};
use super::{Bounds, MIN_OPACITY, Relation};

/// Every element of a converted frame in paint order, with exact boxes. Built by one walk
/// over the tree.
///
/// The position of an element in [`Layout::elements`] is its paint order: an element is
/// painted over everything before it. The descendants of an element follow it directly.
#[derive(Debug, Clone)]
pub struct Layout {
    elements: Vec<Element>,
    by_name: HashMap<Box<str>, Vec<usize>>,
    canvas: Bounds,
}

#[derive(Debug, Clone)]
pub struct Element {
    /// The `id`, or the name of a label or zone. `None` for an element without one.
    pub name: Option<Box<str>>,
    pub kind: ElementKind,
    /// The box after all transforms: the line box of the shaped text (the advance of its
    /// glyphs by the font's ascent and descent, not the ink), the stroke box of a shape.
    /// For a group, the union of its painted parts without the labels in it (a label is not
    /// part of what it is drawn in), leaving out parts at less than a fifth of the group's
    /// opacity (an outline drawn at 0 between flashes); of all of them when every part is
    /// that faint. Clip paths and the canvas do not cut it.
    pub bounds: Bounds,
    /// The painted part of [`Element::bounds`] that is left on the canvas, cut by the box of
    /// every clip path above it. An approximation: a round clip path cuts like its box.
    /// `None` when nothing of it is painted there: fully transparent, clipped away or off
    /// the canvas.
    pub visible_bounds: Option<Bounds>,
    /// The product of the opacities of the element and its groups. For shapes and text it
    /// includes the fill or stroke opacity, whichever is higher.
    pub opacity: f32,
    /// [`Element::opacity`] with the fill opacity alone: how much of what is under it a shape
    /// hides. 0 for everything but filled shapes.
    pub(crate) fill_opacity: f32,
    /// The nearest ancestor with a name: the card a text is on.
    pub owner: Option<usize>,
    pub(crate) parent: Option<usize>,
    /// Descendants are `index + 1..subtree_end`.
    pub(crate) subtree_end: usize,
    /// Under a mask: what is painted cannot be told from the boxes.
    pub(crate) masked: bool,
    /// A leaf that paints something somewhere, on the canvas or not.
    pub(crate) painted: bool,
    /// The box the clip paths of the groups above it leave.
    pub(crate) clip: Option<Bounds>,
    pub(crate) abs_transform: usvgr::Transform,
    /// The element's own `transform` (groups only, identity for the rest).
    pub(crate) transform: usvgr::Transform,
    /// The `id` of a label's or zone's wrapper as written.
    pub(crate) role_id: Option<Box<str>>,
    /// The ink of a text: a box per contour of its glyph outlines, after all transforms, a
    /// little larger than a curve (it holds the control points). Empty for anything else.
    pub(crate) ink: Vec<Bounds>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ElementKind {
    Text {
        content: String,
    },
    /// A path or a basic shape. `filled` when it has a fill, which hides what is under it.
    Shape {
        filled: bool,
    },
    Image,
    Group,
    /// A group made by [`super::label`]: its children are the label's body.
    Label {
        #[serde(flatten)]
        relation: Relation,
    },
    /// A group made by [`super::keep_clear`].
    Zone,
}

/// Why [`Layout::get`] found no single element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum LookupError {
    Missing,
    Ambiguous { count: usize },
}

impl Element {
    /// A painted leaf: what a viewer sees of an element.
    pub fn is_painted(&self) -> bool {
        matches!(
            self.kind,
            ElementKind::Text { .. } | ElementKind::Shape { .. } | ElementKind::Image
        )
    }
}

impl Layout {
    pub fn from_tree(tree: &usvgr::Tree) -> Self {
        Self::build(tree, &mut |_, _| {})
    }

    /// [`Layout::from_tree`] that also calls `visit` with each element's index and node.
    pub(crate) fn build(tree: &usvgr::Tree, visit: &mut dyn FnMut(usize, &usvgr::Node)) -> Self {
        let rect = tree.view_box().rect;
        let mut walk = Walk {
            elements: Vec::new(),
            canvas: Bounds::new(rect.x(), rect.y(), rect.width(), rect.height()),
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

        let mut by_name: HashMap<Box<str>, Vec<usize>> = HashMap::new();
        for (index, element) in walk.elements.iter().enumerate() {
            if let Some(name) = &element.name {
                by_name.entry(name.clone()).or_default().push(index);
            }
        }
        Self {
            elements: walk.elements,
            by_name,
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
        match self.by_name.get(name).map(Vec::as_slice) {
            None | Some([]) => Err(LookupError::Missing),
            Some([index]) => Ok(*index),
            Some(all) => Err(LookupError::Ambiguous { count: all.len() }),
        }
    }

    pub(crate) fn descendants(&self, index: usize) -> Range<usize> {
        index + 1..self.elements[index].subtree_end
    }

    /// `index` is `ancestor` or one of its descendants.
    pub(crate) fn is_within(&self, index: usize, ancestor: usize) -> bool {
        index == ancestor || self.descendants(ancestor).contains(&index)
    }

    /// The leaves of `index` that paint something somewhere (itself when it is one), without
    /// the labels drawn inside it.
    pub(crate) fn painted_parts(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        parts(&self.elements, index).filter(|&part| self.elements[part].painted)
    }

    /// The groups above `index`, nearest first.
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

struct Walk<'v> {
    elements: Vec<Element>,
    canvas: Bounds,
    visit: &'v mut dyn FnMut(usize, &usvgr::Node),
}

fn has_geometry(bounds: &Bounds) -> bool {
    bounds.width > 0. || bounds.height > 0.
}

/// The text, shapes and images of `index` (itself when it is one), without the labels drawn
/// inside it.
fn parts(elements: &[Element], index: usize) -> impl Iterator<Item = usize> + '_ {
    let end = elements[index].subtree_end;
    let mut next = index;
    std::iter::from_fn(move || {
        while next < end {
            let at = next;
            let element = &elements[at];
            if at != index && matches!(element.kind, ElementKind::Label { .. }) {
                next = element.subtree_end;
                continue;
            }
            next += 1;
            if element.is_painted() {
                return Some(at);
            }
        }
        None
    })
}

fn paint_opacity(fill: Option<&usvgr::Fill>, stroke: Option<&usvgr::Stroke>) -> f32 {
    let fill = fill.map_or(0., |fill| fill.opacity().get());
    let stroke = stroke.map_or(0., |stroke| stroke.opacity().get());
    fill.max(stroke)
}

/// The box a clip path leaves of a group, in canvas units.
fn clip_box(transform: usvgr::Transform, clip: &usvgr::ClipPath) -> Option<Bounds> {
    let transform = transform.pre_concat(clip.transform());
    let own = Bounds::from_rect(clip.root().abs_bounding_box().transform(transform)?)?;
    match clip.clip_path() {
        Some(inner) => own.intersect(&clip_box(transform, inner)?),
        None => Some(own),
    }
}

impl Walk<'_> {
    fn children(&mut self, group: &usvgr::Group, inherited: &Inherited) {
        for node in group.children() {
            self.node(node, inherited);
        }
    }

    fn node(&mut self, node: &usvgr::Node, inherited: &Inherited) {
        let index = self.elements.len();
        let id = node.id();
        let mut name = (!id.is_empty()).then(|| Box::from(id));
        let mut role_id = None;
        let abs_transform = node.abs_transform();
        let (kind, own_opacity, visible, bounds) = match node {
            usvgr::Node::Group(group) => {
                let kind = match role::decode(id) {
                    Some(Role::Label {
                        name: label,
                        relation,
                    }) => {
                        name = Some(label.into());
                        role_id = Some(id.into());
                        ElementKind::Label { relation }
                    }
                    Some(Role::Zone { name: zone }) => {
                        name = Some(zone.into());
                        role_id = Some(id.into());
                        ElementKind::Zone
                    }
                    None => ElementKind::Group,
                };
                (kind, group.opacity().get(), true, None)
            }
            usvgr::Node::Path(path) => leaf_path(path),
            usvgr::Node::FastShape(shape) => leaf_path(shape.path()),
            usvgr::Node::Image(image) => (
                ElementKind::Image,
                1.,
                image.visibility() == usvgr::Visibility::Visible,
                Bounds::from_rect(image.abs_bounding_box()),
            ),
            usvgr::Node::Text(text) => {
                let shown = || {
                    text.chunks()
                        .iter()
                        .flat_map(usvgr::TextChunk::spans)
                        .filter(|span| span.visibility() == usvgr::Visibility::Visible)
                };
                let opacity = shown()
                    .map(|span| paint_opacity(span.fill(), span.stroke()))
                    .fold(0., f32::max);
                let visible = shown().next().is_some();
                let content = text
                    .chunks()
                    .iter()
                    .map(usvgr::TextChunk::text)
                    .collect::<Vec<_>>()
                    .join(" ");
                (
                    ElementKind::Text { content },
                    opacity,
                    visible,
                    Bounds::from_rect(text.abs_bounding_box()),
                )
            }
        };
        let opacity = inherited.opacity * own_opacity;
        let fill = match node {
            usvgr::Node::Path(path) => path.fill(),
            usvgr::Node::FastShape(shape) => shape.path().fill(),
            _ => None,
        };
        let fill_opacity = inherited.opacity * fill.map_or(0., |fill| fill.opacity().get());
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
            fill_opacity,
            subtree_end: index + 1,
            masked: inherited.masked,
            painted: false,
            clip: inherited.clip,
            abs_transform,
            transform: usvgr::Transform::identity(),
            role_id,
            ink: match node {
                usvgr::Node::Text(text) => {
                    let mut ink = Vec::new();
                    glyph_boxes(text.flattened(), &mut ink);
                    ink
                }
                _ => Vec::new(),
            },
        });
        (self.visit)(index, node);

        let usvgr::Node::Group(group) = node else {
            let element = &mut self.elements[index];
            element.painted = finite && visible && opacity > 0. && has_geometry(&element.bounds);
            if element.painted {
                let mut visible = element.bounds.intersect(&self.canvas);
                if let Some(clip) = inherited.clip {
                    visible = visible.and_then(|v| v.intersect(&clip));
                }
                element.visible_bounds = visible;
            }
            return;
        };

        let clip = match group.clip_path() {
            Some(clip) => {
                let own = clip_box(abs_transform, clip);
                match (inherited.clip, own) {
                    (Some(outer), Some(own)) => outer.intersect(&own),
                    (None, own) => own,
                    (Some(_), None) => None,
                }
                // A clip that leaves nothing hides everything below, like a zero-sized box.
                .or(Some(Bounds::new(0., 0., 0., 0.)))
            }
            None => inherited.clip,
        };
        let named = self.elements[index].name.is_some();
        self.children(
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
        let elements = &self.elements;
        let all = || parts(elements, index).map(|part| &elements[part]);
        let seen = |part: &&Element| part.painted && part.opacity >= MIN_OPACITY * opacity;
        let union = |boxes: &mut dyn Iterator<Item = Bounds>| boxes.reduce(|a, b| a.union(&b));
        let (bounds, visible) = if all().any(|part| seen(&part)) {
            (
                union(&mut all().filter(seen).map(|part| part.bounds)),
                union(&mut all().filter(seen).filter_map(|part| part.visible_bounds)),
            )
        } else {
            (
                union(&mut all().map(|part| part.bounds).filter(has_geometry)),
                union(&mut all().filter_map(|part| part.visible_bounds)),
            )
        };
        let element = &mut self.elements[index];
        element.transform = group.transform();
        if finite {
            element.bounds = bounds.unwrap_or(element.bounds);
            element.visible_bounds = visible.filter(|_| opacity > 0.);
        }
    }
}

/// The boxes of the contours of the glyph outlines in a text's flattened group, see
/// [`Element::ink`].
fn glyph_boxes(group: &usvgr::Group, ink: &mut Vec<Bounds>) {
    use usvgr::tiny_skia_path::PathSegment;

    for node in group.children() {
        match node {
            usvgr::Node::Path(path) if path.visibility() == usvgr::Visibility::Visible => {
                let transform = path.abs_transform();
                let mut push = |points: &[usvgr::tiny_skia_path::Point]| {
                    let rect = usvgr::tiny_skia_path::Rect::from_points(points)
                        .and_then(|rect| rect.transform(transform))
                        .and_then(Bounds::from_rect);
                    ink.extend(rect);
                };
                let mut contour = Vec::new();
                for segment in path.data().segments() {
                    match segment {
                        PathSegment::MoveTo(point) => {
                            if contour.len() > 1 {
                                push(&contour);
                            }
                            contour.clear();
                            contour.push(point);
                        }
                        PathSegment::LineTo(point) => contour.push(point),
                        PathSegment::QuadTo(control, point) => contour.extend([control, point]),
                        PathSegment::CubicTo(first, second, point) => {
                            contour.extend([first, second, point]);
                        }
                        PathSegment::Close => {}
                    }
                }
                if contour.len() > 1 {
                    push(&contour);
                }
            }
            usvgr::Node::Image(image) => ink.extend(Bounds::from_rect(image.abs_bounding_box())),
            usvgr::Node::Group(group) => glyph_boxes(group, ink),
            _ => {}
        }
    }
}

fn leaf_path(path: &usvgr::Path) -> (ElementKind, f32, bool, Option<Bounds>) {
    (
        ElementKind::Shape {
            filled: path.fill().is_some(),
        },
        paint_opacity(path.fill(), path.stroke()),
        path.visibility() == usvgr::Visibility::Visible,
        Bounds::from_rect(path.abs_stroke_bounding_box()),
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
        assert!((low.top() - tall.top()).abs() < 0.01, "{low:?} {tall:?}");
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
