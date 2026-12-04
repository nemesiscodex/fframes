//! Moves pinned labels next to their targets: a [`plan`] from the boxes of a converted frame,
//! written into its compile-time tree before it is converted again.
//!
//! Known limit: a label pinned to a target inside another pinned label is placed as if the
//! clip paths inside that label moved with it, and they are not applied: a target such a clip
//! hides still gets its label.
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

use usvgr::svgtree::{
    AId, Attribute, EId, NestedNodeData, NestedNodeKind, SvgAttributeValue, svgrtypes,
};

use super::{Bounds, Edge, ElementKind, Layout, LookupError, MIN_OPACITY, Pinned, Relation, role};
use crate::diagnostics::{self, Diagnostic};

/// What is written into a label's wrapper `<g>`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    /// `transform="translate(x y)"`, in the coordinates of the wrapper's parent.
    Move { x: f32, y: f32 },
    /// `display="none"`.
    Hide,
}

/// The action for each pinned label, by the `id` of its wrapper. [`prepare_pins`] gives each
/// wrapper of a frame its own `id` before the first conversion.
type Plan = HashMap<Box<str>, Action>;

/// A pinned label's wrapper `<g>` as converted.
struct Wrapper {
    id: Box<str>,
    transform: usvgr::Transform,
    abs_transform: usvgr::Transform,
}

/// Visits every `<g>` whose `id` is a pinned label, passing the node and its `id` attr.
fn each_pin(
    nodes: &mut [Option<NestedNodeData<'_>>],
    f: &mut impl FnMut(&mut NestedNodeData<'_>, usize),
) {
    for node in nodes.iter_mut().flatten() {
        // `svgr!` gives a static hash only to markup without `{}`, so no label.
        if node.static_hash.is_some() {
            continue;
        }
        if node.kind == (NestedNodeKind::Element { tag_name: EId::G })
            && let Some(id_idx) = node.attrs.iter().position(|a| {
                a.name == AId::Id
                    && matches!(&a.value, SvgAttributeValue::StringStorage(s) if s.starts_with(role::PIN))
            })
        {
            f(node, id_idx);
        }
        each_pin(&mut node.children, f);
    }
}

/// Pinned labels numbered in a frame, ready to prune unrelated subtrees for the measurement pass.
pub(crate) struct PreparedPins(HashSet<String>);

/// Subtrees detached for the measurement pass and restored before the real conversion.
pub(crate) struct Stash<'a>(Vec<StashOp<'a>>);

enum StashOp<'a> {
    Enter(usize),
    Take(usize, NestedNodeData<'a>),
    Leave,
}

impl<'a> Stash<'a> {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn restore(self, nodes: &mut [Option<NestedNodeData<'a>>]) {
        if !self.0.is_empty() {
            restore_into(nodes, &mut self.0.into_iter());
        }
    }
}

fn restore_into<'a>(
    nodes: &mut [Option<NestedNodeData<'a>>],
    ops: &mut std::vec::IntoIter<StashOp<'a>>,
) {
    while let Some(op) = ops.next() {
        match op {
            StashOp::Enter(i) => restore_into(&mut nodes[i].as_mut().unwrap().children, ops),
            StashOp::Take(i, node) => nodes[i] = Some(node),
            StashOp::Leave => return,
        }
    }
}

/// Numbers pinned labels in document order and records their targets. `None` when there
/// is none, so the frame converts once.
pub(crate) fn prepare_pins(nodes: &mut [Option<NestedNodeData<'_>>]) -> Option<PreparedPins> {
    if !role::LABELS_USED.load(Ordering::Relaxed) {
        return None;
    }
    let (mut next, mut targets) = (0usize, HashSet::new());
    each_pin(nodes, &mut |node, id_idx| {
        if let SvgAttributeValue::StringStorage(id) = &node.attrs[id_idx].value {
            if let Some((_, Relation::Pinned(pinned))) = role::decode(id.as_str()) {
                targets.insert(pinned.target);
            }
            node.attrs[id_idx].value = format!("{} {next}", id.as_str()).into();
            next += 1;
        }
    });
    (next > 0).then_some(PreparedPins(targets))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Prune {
    Drop,
    Keep,
    Abort,
}

fn needs_full_tree(node: &NestedNodeData<'_>) -> bool {
    let NestedNodeKind::Element { tag_name } = node.kind else {
        return false;
    };
    let is_pct = |v: &SvgAttributeValue<'_>| match v {
        SvgAttributeValue::Length(l) => l.unit == svgrtypes::LengthUnit::Percent,
        SvgAttributeValue::StringStorage(s) => s.as_str().trim_end().ends_with('%'),
        _ => false,
    };
    match tag_name {
        EId::Use | EId::Style | EId::TextPath => true,
        EId::Svg => {
            let (mut w, mut h) = (false, false);
            for a in &node.attrs {
                match a.name {
                    AId::ViewBox => return false,
                    AId::Width if !is_pct(&a.value) => w = true,
                    AId::Height if !is_pct(&a.value) => h = true,
                    _ => {}
                }
            }
            !(w && h)
        }
        EId::ClipPath => node.attrs.iter().any(|a| {
            a.name == AId::ClipPathUnits
                && !matches!(&a.value, SvgAttributeValue::StringStorage(s) if s.as_str() == "userSpaceOnUse")
        }),
        _ => false,
    }
}

fn has_abort_tag(nodes: &[Option<NestedNodeData<'_>>]) -> bool {
    nodes
        .iter()
        .flatten()
        .any(|n| needs_full_tree(n) || has_abort_tag(&n.children))
}

fn keep_whole(tag: EId, node: &NestedNodeData<'_>, targets: &HashSet<String>) -> bool {
    use EId::*;
    matches!(
        tag,
        Defs | ClipPath
            | Mask
            | LinearGradient
            | RadialGradient
            | Pattern
            | Marker
            | Filter
            | Symbol
            | Switch
    ) || node.attrs.iter().any(|a| match (a.name, &a.value) {
        (AId::Mask | AId::Filter | AId::Style, _) => true,
        (AId::Id, SvgAttributeValue::StringStorage(id)) => {
            let id = id.as_str();
            (tag == EId::G && id.starts_with(role::PIN))
                || if id.starts_with("fframes:") {
                    role::decode(id).is_some_and(|(name, _)| targets.contains(&name))
                } else {
                    targets.contains(id)
                }
        }
        _ => false,
    })
}

impl PreparedPins {
    /// Temporarily detaches subtrees that cannot affect any pinned label or its target, so the
    /// measurement pass only converts targets, pins, their ancestors and definitions. Aborts
    /// when `<use>`, `<style>`, `<textPath>`, an unsized `<svg>` or an `objectBoundingBox`
    /// `<clipPath>` exists, and keeps masked, filtered and styled subtrees whole.
    pub(crate) fn prune<'a>(&self, nodes: &mut [Option<NestedNodeData<'a>>]) -> Stash<'a> {
        let mut ops = Vec::new();
        if prune_slice(nodes, &self.0, &mut ops) == Prune::Abort {
            restore_into(nodes, &mut ops.into_iter());
            return Stash(Vec::new());
        }
        Stash(ops)
    }
}

fn prune_slice<'a>(
    nodes: &mut [Option<NestedNodeData<'a>>],
    targets: &HashSet<String>,
    ops: &mut Vec<StashOp<'a>>,
) -> Prune {
    let (mut any_kept, mut to_drop) = (false, Vec::new());
    for (i, slot) in nodes.iter_mut().enumerate() {
        let Some(node) = slot.as_mut() else { continue };
        let keep = match node.kind {
            NestedNodeKind::Text(_) => Prune::Drop,
            NestedNodeKind::Element { .. } if needs_full_tree(node) => Prune::Abort,
            NestedNodeKind::Element { tag_name } if keep_whole(tag_name, node, targets) => {
                if has_abort_tag(&node.children) {
                    Prune::Abort
                } else {
                    Prune::Keep
                }
            }
            NestedNodeKind::Element { .. } if node.children.is_empty() => Prune::Drop,
            NestedNodeKind::Root | NestedNodeKind::Element { .. } => {
                let mark = ops.len();
                ops.push(StashOp::Enter(i));
                let res = prune_slice(&mut node.children, targets, ops);
                if ops.len() == mark + 1 {
                    ops.pop();
                } else {
                    ops.push(StashOp::Leave);
                }
                res
            }
        };
        match keep {
            Prune::Abort => return Prune::Abort,
            Prune::Keep => any_kept = true,
            Prune::Drop => to_drop.push(i),
        }
    }
    if !any_kept {
        return Prune::Drop;
    }
    for i in to_drop {
        if let Some(node) = nodes[i].take() {
            ops.push(StashOp::Take(i, node));
        }
    }
    Prune::Keep
}

/// Moves the numbered pinned labels of a compile-time tree to where its conversion `tree`
/// says they go. `false` when there is nothing to move.
pub(crate) fn place_pins(tree: &usvgr::Tree, nodes: &mut [Option<NestedNodeData<'_>>]) -> bool {
    let plan = plan(tree);
    if !plan.is_empty() {
        apply(&plan, nodes);
    }
    !plan.is_empty()
}

fn apply(plan: &Plan, nodes: &mut [Option<NestedNodeData<'_>>]) {
    each_pin(nodes, &mut |node, id_idx| {
        let SvgAttributeValue::StringStorage(id) = &node.attrs[id_idx].value else {
            return;
        };
        let Some(&action) = plan.get(id.as_str()) else {
            return;
        };
        let mut attrs = std::mem::take(&mut node.attrs).into_vec();
        attrs.retain(|a| a.name != AId::Transform && a.name != AId::Display);
        attrs.push(match action {
            Action::Move { x, y } => Attribute {
                name: AId::Transform,
                value: SvgAttributeValue::Transform(svgrtypes::Transform {
                    a: 1.,
                    b: 0.,
                    c: 0.,
                    d: 1.,
                    e: f64::from(x),
                    f: f64::from(y),
                }),
            },
            Action::Hide => Attribute {
                name: AId::Display,
                value: SvgAttributeValue::from("none"),
            },
        });
        node.attrs = attrs.into_boxed_slice();
    });
}

/// The box of a label of `width` x `height` pinned next to `target`.
fn place(width: f32, height: f32, target: Bounds, pinned: &Pinned) -> Bounds {
    let along_x = target.x + pinned.along * target.width - width / 2.;
    let along_y = target.y + pinned.along * target.height - height / 2.;
    let (center_x, center_y) = target.center();
    let (x, y) = match pinned.edge {
        Edge::Top => (along_x, target.y - pinned.gap - height),
        Edge::Bottom => (along_x, target.bottom() + pinned.gap),
        Edge::Left => (target.x - pinned.gap - width, along_y),
        Edge::Right => (target.right() + pinned.gap, along_y),
        Edge::Center => (center_x - width / 2., center_y - height / 2.),
    };
    Bounds::new(x + pinned.offset.0, y + pinned.offset.1, width, height)
}

/// The screen offset of each placed label: it moves everything inside it.
type Moved = HashMap<usize, (f32, f32)>;

fn shift(layout: &Layout, moved: &Moved, index: usize) -> (f32, f32) {
    moved
        .iter()
        .filter(|&(&label, _)| layout.is_within(index, label))
        .fold((0., 0.), |(x, y), (_, (dx, dy))| (x + dx, y + dy))
}

/// [`Layout::is_shown`] once the labels in `moved` have moved. Clip paths inside a moved
/// label are left out: they move with it.
fn is_shown_after(layout: &Layout, moved: &Moved, index: usize) -> bool {
    let Some(outermost) = moved
        .keys()
        .copied()
        .filter(|&label| layout.is_within(index, label))
        .min()
    else {
        return layout.is_shown(index);
    };
    let elements = layout.elements();
    let canvas = layout.canvas();
    let area = match elements[outermost].clip {
        Some(clip) => clip.intersect(&canvas),
        None => Some(canvas),
    };
    let Some(area) = area else {
        return false;
    };
    let (dx, dy) = shift(layout, moved, index);
    layout.painted_parts(index).any(|part| {
        let part = &elements[part];
        part.opacity >= MIN_OPACITY && part.bounds.translate(dx, dy).intersect(&area).is_some()
    })
}

fn round(value: f32) -> f32 {
    (value * 1000.).round() / 1000.
}

struct Pending<'l> {
    label: usize,
    target: usize,
    pinned: &'l Pinned,
    /// Pinned labels that move the target or contain the label: placed first.
    after: Vec<usize>,
}

/// Where the pinned labels of a converted frame go. Problems go to the diagnostics collector.
fn plan(tree: &usvgr::Tree) -> Plan {
    let mut wrappers = HashMap::new();
    let layout = Layout::build(tree, &mut |index, node| {
        if let usvgr::Node::Group(group) = node
            && group.id().starts_with(role::PIN)
        {
            let wrapper = Wrapper {
                id: group.id().into(),
                transform: group.transform(),
                abs_transform: group.abs_transform(),
            };
            wrappers.insert(index, wrapper);
        }
    });
    let elements = layout.elements();
    let name = |index: usize| {
        elements[index]
            .name
            .as_deref()
            .unwrap_or_default()
            .to_owned()
    };
    let mut actions: HashMap<usize, Action> = HashMap::with_capacity(wrappers.len());
    let mut pending = Vec::with_capacity(wrappers.len());
    for (label, element) in elements.iter().enumerate() {
        let ElementKind::Label {
            relation: Relation::Pinned(pinned),
        } = &element.kind
        else {
            continue;
        };
        let problem = match layout.find(&pinned.target) {
            Err(LookupError::Missing) => Some(Diagnostic::PinTargetMissing {
                label: name(label),
                target: pinned.target.clone(),
            }),
            Err(LookupError::Ambiguous { count }) => Some(Diagnostic::PinTargetAmbiguous {
                label: name(label),
                target: pinned.target.clone(),
                count,
            }),
            Ok(target) if layout.is_within(target, label) || layout.is_within(label, target) => {
                Some(Diagnostic::PinCycle {
                    label: name(label),
                    target: pinned.target.clone(),
                })
            }
            Ok(target) => {
                let mut after: Vec<usize> = std::iter::once(target)
                    .chain(layout.ancestors(target))
                    .chain(layout.ancestors(label))
                    .filter(|index| wrappers.contains_key(index))
                    .collect();
                after.dedup();
                pending.push(Pending {
                    label,
                    target,
                    pinned,
                    after,
                });
                None
            }
        };
        if let Some(problem) = problem {
            diagnostics::report(problem);
            actions.insert(label, Action::Hide);
        }
    }

    let mut moved: Moved = HashMap::new();
    loop {
        let ready = pending
            .iter()
            .position(|p| p.after.iter().all(|index| actions.contains_key(index)));
        let Some(ready) = ready else { break };
        let Pending {
            label,
            target,
            pinned,
            ..
        } = pending.remove(ready);

        let target_hidden = std::iter::once(target)
            .chain(layout.ancestors(target))
            .any(|index| actions.get(&index) == Some(&Action::Hide));
        if target_hidden || !is_shown_after(&layout, &moved, target) {
            actions.insert(label, Action::Hide);
            continue;
        }

        let body = elements[label].bounds;
        let wrapper = &wrappers[&label];
        let (target_dx, target_dy) = shift(&layout, &moved, target);
        let target_box = elements[target].bounds.translate(target_dx, target_dy);
        let (body_dx, body_dy) = shift(&layout, &moved, label);
        let wanted = place(body.width, body.height, target_box, pinned);
        let d = (wanted.x - (body.x + body_dx), wanted.y - (body.y + body_dy));

        // The wrapper's parent maps its translation `u` to the screen offset `A·u`.
        let parent = wrapper
            .transform
            .invert()
            .map(|own| wrapper.abs_transform.pre_concat(own));
        let local = parent
            .and_then(|parent| {
                let linear =
                    usvgr::Transform::from_row(parent.sx, parent.ky, parent.kx, parent.sy, 0., 0.);
                linear.invert()
            })
            .map(|inverse| {
                let mut point = usvgr::tiny_skia_path::Point::from_xy(d.0, d.1);
                inverse.map_point(&mut point);
                (
                    wrapper.transform.tx + point.x,
                    wrapper.transform.ty + point.y,
                )
            })
            .filter(|(x, y)| x.is_finite() && y.is_finite());
        if let Some((x, y)) = local {
            moved.insert(label, d);
            actions.insert(
                label,
                Action::Move {
                    x: round(x),
                    y: round(y),
                },
            );
        } else {
            diagnostics::report(Diagnostic::InvalidTransform { id: name(label) });
            actions.insert(label, Action::Hide);
        }
    }
    for left in pending {
        diagnostics::report(Diagnostic::PinCycle {
            label: name(left.label),
            target: left.pinned.target.clone(),
        });
        actions.insert(left.label, Action::Hide);
    }

    actions
        .into_iter()
        .map(|(index, action)| (wrappers[&index].id.clone(), action))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Svgr, label, svgr};

    fn convert(svgr: &Svgr) -> usvgr::Tree {
        usvgr::Tree::from_nested_svgtree_with_cache(
            &svgr.svg_tree,
            &usvgr::Options::default(),
            &mut usvgr::Cache::default(),
            &usvgr::fontdb::Database::new(),
        )
        .unwrap()
    }

    fn resolve(svgr: Svgr) -> (Layout, Vec<Diagnostic>) {
        let (tree, found) = diagnostics::collect(|| {
            svgr.into_svg_tree(
                &usvgr::Options::default(),
                &mut usvgr::Cache::default(),
                &usvgr::fontdb::Database::new(),
            )
            .unwrap()
        });
        (Layout::from_tree(&tree), found)
    }

    fn pill() -> Svgr<'static> {
        svgr!(<rect x="500" y="900" width="80" height="20" fill="#f00" />)
    }

    /// The chef's box on screen is x 320..420, y 240..320.
    fn scene(label: Svgr<'_>) -> Svgr<'_> {
        svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                <g transform="translate(300 200) scale(2)">
                    <rect id="chef" x="10" y="20" width="50" height="40" fill="#000" />
                </g>
                {label}
            </svg>
        )
    }

    fn assert_box(layout: &Layout, name: &str, expected: Bounds) {
        let actual = layout.get(name).unwrap().bounds;
        let values = |b: Bounds| [b.x, b.y, b.width, b.height];
        for (a, e) in values(actual).into_iter().zip(values(expected)) {
            assert!(
                (a - e).abs() < 0.01,
                "{name}: {actual:?}, expected {expected:?}"
            );
        }
    }

    #[test]
    fn labels_go_next_to_each_edge_of_a_scaled_target() {
        for (edge, expected) in [
            (Edge::Top, Bounds::new(330., 210., 80., 20.)),
            (Edge::Bottom, Bounds::new(330., 330., 80., 20.)),
            (Edge::Left, Bounds::new(230., 270., 80., 20.)),
            (Edge::Right, Bounds::new(430., 270., 80., 20.)),
            (Edge::Center, Bounds::new(330., 270., 80., 20.)),
        ] {
            let (layout, found) = resolve(scene(
                label("pill", pill()).pin_to("chef", edge, 10.).into(),
            ));
            assert_box(&layout, "pill", expected);
            assert_eq!(found, vec![]);
        }

        let (layout, _) = resolve(scene(
            label("pill", pill())
                .pin_to("chef", Edge::Top, 10.)
                .along(0.)
                .offset(5., -3.)
                .into(),
        ));
        assert_box(&layout, "pill", Bounds::new(285., 207., 80., 20.));
    }

    #[test]
    fn a_label_inside_the_zoomed_camera_keeps_its_gap_on_screen() {
        let (layout, _) = resolve(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                <g id="camera" transform="translate(300 200) scale(2)">
                    <rect id="chef" x="10" y="20" width="50" height="40" fill="#000" />
                    {label("pill", pill()).pin_to("chef", Edge::Top, 10.)}
                </g>
            </svg>
        ));
        // Drawn at twice its size, 10 units above the chef on screen.
        assert_box(&layout, "pill", Bounds::new(290., 190., 160., 40.));
        assert_box(&layout, "camera", Bounds::new(320., 240., 100., 80.));
    }

    #[test]
    fn a_label_is_placed_when_a_copy_of_it_is_not_displayed() {
        let pinned = || label("pill", pill()).pin_to("chef", Edge::Top, 10.);
        let (layout, _) = resolve(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                <rect id="chef" x="320" y="240" width="100" height="80" fill="#000" />
                <g display="none">{pinned()}</g>
                {pinned()}
            </svg>
        ));
        assert_box(&layout, "pill", Bounds::new(330., 210., 80., 20.));
    }

    #[test]
    fn chains_place_in_dependency_order() {
        let (layout, found) = resolve(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                {label("c", pill()).pin_to("b", Edge::Top, 10.)}
                {label("b", pill()).pin_to("a", Edge::Top, 10.)}
                {label("a", pill()).pin_to("chef", Edge::Top, 10.)}
                <rect id="chef" x="320" y="240" width="100" height="80" fill="#000" />
            </svg>
        ));
        assert_eq!(found, vec![]);
        assert_box(&layout, "a", Bounds::new(330., 210., 80., 20.));
        assert_box(&layout, "b", Bounds::new(330., 180., 80., 20.));
        assert_box(&layout, "c", Bounds::new(330., 150., 80., 20.));
    }

    #[test]
    fn a_chained_label_shows_where_its_target_label_lands() {
        let off_canvas = || svgr!(<rect x="-500" y="-500" width="80" height="20" fill="#f00" />);
        let (layout, found) = resolve(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                <rect id="chef" x="320" y="240" width="100" height="80" fill="#000" />
                {label("a", pill()).pin_to("b", Edge::Top, 10.)}
                {label("b", off_canvas()).pin_to("chef", Edge::Top, 10.)}
            </svg>
        ));
        assert_eq!(found, vec![]);
        assert_box(&layout, "b", Bounds::new(330., 210., 80., 20.));
        assert_box(&layout, "a", Bounds::new(330., 180., 80., 20.));

        // Pushed off the canvas by its pin, b takes a with it.
        let (layout, found) = resolve(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                <rect id="chef" x="320" y="240" width="100" height="80" fill="#000" />
                {label("a", pill()).pin_to("b", Edge::Top, 10.)}
                {label("b", pill()).pin_to("chef", Edge::Left, 1000.)}
            </svg>
        ));
        assert_eq!(found, vec![]);
        assert_eq!(layout.get("b").unwrap().visible_bounds, None);
        assert_eq!(layout.get("a").unwrap_err(), LookupError::Missing);
    }

    #[test]
    fn a_label_pinned_to_hidden_text_is_not_drawn() {
        let frame = |visibility: &str| {
            let (options, fontdb) = crate::layout::tests::dm_sans();
            let tree = svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                    <text id="line" x="320" y="240" font-size="40" visibility={visibility}>"line"</text>
                    {label("pill", pill()).pin_to("line", Edge::Top, 10.)}
                </svg>
            )
            .into_svg_tree(&options, &mut usvgr::Cache::default(), &fontdb)
            .unwrap();
            Layout::from_tree(&tree)
        };
        assert!(frame("visible").get("pill").is_ok());
        assert_eq!(
            frame("hidden").get("pill").unwrap_err(),
            LookupError::Missing
        );
    }

    #[test]
    fn labels_that_cannot_be_placed_are_not_drawn() {
        let (layout, found) = resolve(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                <rect id="chef" x="320" y="240" width="100" height="80" fill="#000" />
                <rect id="twin" x="0" y="0" width="10" height="10" fill="#000" />
                <rect id="twin" x="20" y="0" width="10" height="10" fill="#000" />
                <g id="card">
                    <rect width="10" height="10" fill="#000" />
                    {label("inside", pill()).pin_to("card", Edge::Top, 10.)}
                </g>
                {label("a", pill()).pin_to("b", Edge::Top, 10.)}
                {label("b", pill()).pin_to("a", Edge::Top, 10.)}
                {label("lost", pill()).pin_to("ghost", Edge::Top, 10.)}
                {label("twins", pill()).pin_to("twin", Edge::Top, 10.)}
            </svg>
        ));
        for name in ["a", "b", "inside", "lost", "twins"] {
            assert_eq!(
                layout.get(name).unwrap_err(),
                LookupError::Missing,
                "{name}"
            );
        }
        let cycle = |label: &str, target: &str| Diagnostic::PinCycle {
            label: label.into(),
            target: target.into(),
        };
        assert!(found.contains(&cycle("a", "b")), "{found:?}");
        assert!(found.contains(&cycle("b", "a")), "{found:?}");
        assert!(found.contains(&cycle("inside", "card")), "{found:?}");
        assert!(found.contains(&Diagnostic::PinTargetMissing {
            label: "lost".into(),
            target: "ghost".into()
        }));
        assert!(found.contains(&Diagnostic::PinTargetAmbiguous {
            label: "twins".into(),
            target: "twin".into(),
            count: 2
        }));
        assert_eq!(found.len(), 5, "{found:?}");
    }

    #[test]
    fn a_label_comes_and_goes_with_its_target() {
        let frame = |opacity: f32, x: f32| {
            resolve(svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                    <rect id="chef" x={x} y="240" width="100" height="80" fill="#000" opacity={opacity} />
                    {label("pill", pill()).pin_to("chef", Edge::Top, 10.)}
                </svg>
            ))
        };
        for (opacity, x) in [(0.19, 320.), (1., -500.)] {
            let (layout, found) = frame(opacity, x);
            assert!(layout.get("pill").is_err(), "{opacity} {x}");
            assert_eq!(found, vec![]);
        }
        assert!(frame(0.2, 320.).0.get("pill").is_ok());
    }

    #[test]
    fn faint_parts_do_not_widen_a_target_or_show_it() {
        // The Railway clock: its flash ring is drawn every frame, at opacity 0 between flashes.
        let (layout, found) = resolve(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                <g id="clock">
                    <rect x="320" y="240" width="100" height="80" fill="#000" />
                    <rect x="280" y="200" width="180" height="160" fill="none" stroke="#f00" stroke-width="6" opacity="0" />
                    <rect x="300" y="180" width="140" height="160" fill="none" stroke="#f00" stroke-width="6" stroke-opacity="0.1" />
                </g>
                <g id="ghost">
                    <rect x="600" y="240" width="100" height="80" fill="#000" opacity="0.1" />
                </g>
                {label("pill", pill()).pin_to("clock", Edge::Top, 10.)}
                {label("boo", pill()).pin_to("ghost", Edge::Top, 10.)}
            </svg>
        ));
        assert_eq!(found, vec![]);
        assert_box(&layout, "pill", Bounds::new(330., 210., 80., 20.));
        assert_eq!(layout.get("boo").unwrap_err(), LookupError::Missing);

        // A whole target fading keeps its box, the label fades with nothing.
        let (layout, _) = resolve(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                <g id="clock" opacity="0.5">
                    <rect x="320" y="240" width="100" height="80" fill="#000" />
                    <rect x="300" y="180" width="140" height="160" fill="none" stroke="#f00" stroke-width="6" stroke-opacity="0.3" />
                </g>
                {label("pill", pill()).pin_to("clock", Edge::Top, 10.)}
            </svg>
        ));
        assert_box(&layout, "pill", Bounds::new(330., 147., 80., 20.));
    }

    #[test]
    fn placing_twice_is_placing_once() {
        let mut svgr = scene(
            label("pill", pill())
                .pin_to("chef", Edge::Bottom, 10.)
                .into(),
        );
        let first = plan(&convert(&svgr));
        apply(&first, &mut svgr.svg_tree.nodes);
        let placed = Layout::from_tree(&convert(&svgr));
        apply(&plan(&convert(&svgr)), &mut svgr.svg_tree.nodes);
        assert_eq!(
            Layout::from_tree(&convert(&svgr))
                .get("pill")
                .unwrap()
                .bounds,
            placed.get("pill").unwrap().bounds
        );
    }

    #[test]
    fn pruned_measurement_restores_siblings_and_handles_use() {
        let mut frame = svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 1000" width="1000" height="1000">
                <g id="scenery">
                    <rect id="wall" x="0" y="0" width="1000" height="500" fill="#eee" />
                    <circle cx="50" cy="50" r="20" fill="#ccc" />
                </g>
                <g transform="translate(300 200) scale(2)">
                    <rect id="chef" x="10" y="20" width="50" height="40" fill="#000" />
                </g>
                {label("pill", pill()).pin_to("chef", Edge::Top, 10.)}
            </svg>
        );
        let prepared = prepare_pins(&mut frame.svg_tree.nodes).unwrap();
        let stash = prepared.prune(&mut frame.svg_tree.nodes);
        assert!(!stash.is_empty(), "unrelated scenery should be pruned");
        let pruned = Layout::from_tree(&convert(&frame));
        assert_eq!(pruned.get("wall").unwrap_err(), LookupError::Missing);
        stash.restore(&mut frame.svg_tree.nodes);

        let (layout, found) = resolve(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 1000" width="1000" height="1000">
                <rect id="scenery" x="0" y="0" width="1000" height="500" fill="#eee" />
                <g transform="translate(300 200) scale(2)">
                    <rect id="chef" x="10" y="20" width="50" height="40" fill="#000" />
                </g>
                {label("pill", pill()).pin_to("chef", Edge::Top, 10.)}
            </svg>
        ));
        assert_eq!(found, vec![]);
        assert_box(&layout, "pill", Bounds::new(330., 210., 80., 20.));
        assert_box(&layout, "scenery", Bounds::new(0., 0., 1000., 500.));

        // `<use>` aborts pruning so referenced siblings outside `<defs>` stay intact.
        let (layout, found) = resolve(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 1000" width="1000" height="1000">
                <rect id="shared" x="10" y="20" width="50" height="40" fill="#000" />
                <g id="chef" transform="translate(300 200) scale(2)">
                    <use href="#shared" />
                </g>
                {label("pill", pill()).pin_to("chef", Edge::Top, 10.)}
            </svg>
        ));
        assert_eq!(found, vec![]);
        assert_box(&layout, "pill", Bounds::new(330., 210., 80., 20.));

        // A filter region follows its group's box, so a filtered group is measured whole: alone,
        // the flat line would give it no height and no region.
        let (layout, found) = resolve(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 1000" width="1000" height="1000">
                <filter id="soft"><feGaussianBlur stdDeviation="2" /></filter>
                <g filter="url(#soft)">
                    <rect x="0" y="0" width="1000" height="500" fill="#eee" />
                    <path id="chef" d="M300 600 L500 600" stroke="#000" stroke-width="4" />
                </g>
                {label("pill", pill()).pin_to("chef", Edge::Top, 10.)}
            </svg>
        ));
        assert_eq!(found, vec![]);
        assert!(layout.get("pill").is_ok());
    }
}
