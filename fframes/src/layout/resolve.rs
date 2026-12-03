//! Moves pinned labels next to their targets: a [`plan`] from the boxes of a converted frame,
//! written into its compile-time tree before it is converted again.
//!
//! Known limit: a label pinned to a target inside another pinned label is placed as if the
//! clip paths inside that label moved with it, and they are not applied: a target such a clip
//! hides still gets its label.
use std::collections::HashMap;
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

/// The action for each pinned label, by the `id` of its wrapper. [`number_pins`] gives each
/// wrapper of a frame its own `id` before the first conversion.
type Plan = HashMap<Box<str>, Action>;

/// A pinned label's wrapper `<g>` as converted.
struct Wrapper {
    id: Box<str>,
    transform: usvgr::Transform,
    abs_transform: usvgr::Transform,
}

/// Calls `f` with each `<g>` of a compile-time tree whose `id` is a pinned label, and the id.
fn each_pinned_wrapper(
    nodes: &mut [Option<NestedNodeData<'_>>],
    f: &mut dyn FnMut(&mut NestedNodeData<'_>, &str),
) {
    for node in nodes.iter_mut().flatten() {
        // `svgr!` gives a static hash only to markup without `{}`, so no label.
        if node.static_hash.is_some() {
            continue;
        }
        let id = node.attrs.iter().find_map(|attr| match &attr.value {
            SvgAttributeValue::StringStorage(id)
                if attr.name == AId::Id && id.starts_with(role::PIN) =>
            {
                Some(id.as_str().to_owned())
            }
            _ => None,
        });
        if node.kind == (NestedNodeKind::Element { tag_name: EId::G })
            && let Some(id) = id
        {
            f(node, &id);
        }
        each_pinned_wrapper(&mut node.children, f);
    }
}

/// Numbers the pinned labels of a compile-time tree in document order, so that a wrapper
/// keeps its own `id` when the converter drops a copy of it. `false` when there is none,
/// and the frame converts once.
pub(crate) fn number_pins(nodes: &mut [Option<NestedNodeData<'_>>]) -> bool {
    if !role::LABELS_USED.load(Ordering::Relaxed) {
        return false;
    }
    let mut next = 0;
    each_pinned_wrapper(nodes, &mut |node, id| {
        if let Some(attr) = node.attrs.iter_mut().find(|attr| attr.name == AId::Id) {
            attr.value = format!("{id} {next}").into();
        }
        next += 1;
    });
    next > 0
}

/// Moves the numbered pinned labels of a compile-time tree to where its conversion `tree`
/// says they go. `false` when there is nothing to move.
pub(crate) fn place_pins(tree: &usvgr::Tree, nodes: &mut [Option<NestedNodeData<'_>>]) -> bool {
    let plan = plan(tree);
    apply(&plan, nodes);
    !plan.is_empty()
}

fn apply(plan: &Plan, nodes: &mut [Option<NestedNodeData<'_>>]) {
    each_pinned_wrapper(nodes, &mut |node, id| {
        let Some(action) = plan.get(id) else { return };
        let mut attrs = std::mem::take(&mut node.attrs).into_vec();
        attrs.retain(|attr| attr.name != AId::Transform && attr.name != AId::Display);
        attrs.push(match *action {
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
    let layout = Layout::build(tree, false, &mut |index, node| {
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
    let pins: Vec<(usize, &Pinned)> = elements
        .iter()
        .enumerate()
        .filter_map(|(index, element)| match &element.kind {
            ElementKind::Label {
                relation: Relation::Pinned(pinned),
            } => Some((index, pinned)),
            _ => None,
        })
        .collect();
    let is_pin = |index: usize| pins.iter().any(|(pin, _)| *pin == index);

    let mut actions: HashMap<usize, Action> = HashMap::new();
    let mut pending = Vec::new();
    for &(label, pinned) in &pins {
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
                    .filter(|&index| is_pin(index))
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
}
