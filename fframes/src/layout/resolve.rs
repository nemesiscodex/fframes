//! Moves pinned labels next to their targets: a pure [`plan`] from the boxes of a converted
//! frame, written into the frame before it is converted again.
use std::collections::HashMap;

use super::{Bounds, Edge, ElementKind, Layout, LookupError, Pinned, Relation, role};
use crate::diagnostics::{self, Diagnostic};

/// What is written into a label's wrapper `<g>`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Action {
    /// `transform="translate(x y)"`, in the coordinates of the wrapper's parent.
    Move { x: f32, y: f32 },
    /// `display="none"`.
    Hide,
}

/// The `occurrence`-th of the `count` wrappers whose `id` is `id`, in paint order.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Placement {
    pub(crate) id: Box<str>,
    pub(crate) occurrence: usize,
    pub(crate) count: usize,
    pub(crate) action: Action,
}

#[derive(Debug, Default)]
pub(crate) struct Plan {
    pub(crate) placements: Vec<Placement>,
    pub(crate) problems: Vec<Diagnostic>,
}

/// Below this opacity a target counts as not shown, and labels pinned to it are not drawn.
pub(crate) const MIN_TARGET_OPACITY: f32 = 0.2;

/// The plan for a converted frame, `None` when it has no pinned label to place. Problems
/// go to the diagnostics collector.
pub(crate) fn place_pins(tree: &usvgr::Tree) -> Option<Plan> {
    if !role::roles_possible() || !has_pinned_labels(tree.root()) {
        return None;
    }
    let plan = plan(&Layout::from_tree(tree));
    for problem in &plan.problems {
        diagnostics::report(problem.clone());
    }
    (!plan.placements.is_empty()).then_some(plan)
}

fn has_pinned_labels(group: &usvgr::Group) -> bool {
    group.children().iter().any(|node| match node {
        usvgr::Node::Group(group) => role::is_pinned_label(group.id()) || has_pinned_labels(group),
        _ => false,
    })
}

/// The box of a label of `width` x `height` pinned next to `target`.
pub(crate) fn place(width: f32, height: f32, target: Bounds, pinned: &Pinned) -> Bounds {
    let along_x = target.left() + pinned.along * target.width - width / 2.;
    let along_y = target.top() + pinned.along * target.height - height / 2.;
    let (center_x, center_y) = target.center();
    let (x, y) = match pinned.edge {
        Edge::Top => (along_x, target.top() - pinned.gap - height),
        Edge::Bottom => (along_x, target.bottom() + pinned.gap),
        Edge::Left => (target.left() - pinned.gap - width, along_y),
        Edge::Right => (target.right() + pinned.gap, along_y),
        Edge::Center => (center_x - width / 2., center_y - height / 2.),
    };
    Bounds::new(x + pinned.offset.0, y + pinned.offset.1, width, height)
}

/// Whether labels pinned to the element can show: it is on the canvas and not faded out.
pub(crate) fn is_shown(layout: &Layout, index: usize) -> bool {
    let element = &layout.elements()[index];
    element.opacity >= MIN_TARGET_OPACITY && element.visible_bounds.is_some()
}

/// The screen offset of each placed label: it moves everything inside it.
type Moved = HashMap<usize, (f32, f32)>;

fn shift(layout: &Layout, moved: &Moved, index: usize) -> (f32, f32) {
    moved
        .iter()
        .filter(|&(&label, _)| layout.is_within(index, label))
        .fold((0., 0.), |(x, y), (_, (dx, dy))| (x + dx, y + dy))
}

/// [`is_shown`] once the labels in `moved` have moved. Clip paths inside a moved label are
/// left out: they move with it.
fn is_shown_after(layout: &Layout, moved: &Moved, index: usize) -> bool {
    let Some(outermost) = moved
        .keys()
        .copied()
        .filter(|&label| layout.is_within(index, label))
        .min()
    else {
        return is_shown(layout, index);
    };
    let elements = layout.elements();
    let canvas = layout.canvas();
    let area = match elements[outermost].clip {
        Some(clip) => clip.intersect(&canvas),
        None => Some(canvas),
    };
    let Some(area) = area.filter(|_| elements[index].opacity >= MIN_TARGET_OPACITY) else {
        return false;
    };
    let (dx, dy) = shift(layout, moved, index);
    let mut leaf = index;
    while leaf < elements[index].subtree_end {
        let element = &elements[leaf];
        if leaf != index && matches!(element.kind, ElementKind::Label { .. }) {
            leaf = element.subtree_end;
            continue;
        }
        if element.painted && element.bounds.translate(dx, dy).intersect(&area).is_some() {
            return true;
        }
        leaf += 1;
    }
    false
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

pub(crate) fn plan(layout: &Layout) -> Plan {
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

    let mut problems = Vec::new();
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
            problems.push(problem);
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
        if target_hidden || !is_shown_after(layout, &moved, target) {
            actions.insert(label, Action::Hide);
            continue;
        }

        let element = &elements[label];
        let body = element.bounds;
        let (target_dx, target_dy) = shift(layout, &moved, target);
        let target_box = elements[target].bounds.translate(target_dx, target_dy);
        let (body_dx, body_dy) = shift(layout, &moved, label);
        let wanted = place(body.width, body.height, target_box, pinned);
        let d = (wanted.x - (body.x + body_dx), wanted.y - (body.y + body_dy));

        // The wrapper's parent maps its translation `u` to the screen offset `A·u`.
        let parent = element
            .transform
            .invert()
            .map(|own| element.abs_transform.pre_concat(own));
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
                    element.transform.tx + point.x,
                    element.transform.ty + point.y,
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
            problems.push(Diagnostic::InvalidTransform { id: name(label) });
            actions.insert(label, Action::Hide);
        }
    }
    for left in pending {
        problems.push(Diagnostic::PinCycle {
            label: name(left.label),
            target: left.pinned.target.clone(),
        });
        actions.insert(left.label, Action::Hide);
    }

    let mut seen: HashMap<&str, usize> = HashMap::new();
    let mut placements = Vec::new();
    for (index, element) in elements.iter().enumerate() {
        let Some(id) = element.role_id.as_deref() else {
            continue;
        };
        let occurrence = seen.entry(id).or_default();
        if let Some(&action) = actions.get(&index) {
            placements.push(Placement {
                id: id.into(),
                occurrence: *occurrence,
                count: 0,
                action,
            });
        }
        *occurrence += 1;
    }
    for placement in &mut placements {
        placement.count = seen[&*placement.id];
    }
    Plan {
        placements,
        problems,
    }
}

#[cfg(all(feature = "compile-time-svgtree", not(target_arch = "wasm32")))]
mod nested {
    use std::collections::HashMap;

    use usvgr::svgtree::{
        AId, Attribute, EId, NestedNodeData, NestedNodeKind, SvgAttributeValue, svgrtypes,
    };

    use super::{Action, Plan};

    fn wrapper_id<'n>(node: &'n NestedNodeData<'_>) -> Option<&'n str> {
        if node.kind != (NestedNodeKind::Element { tag_name: EId::G }) {
            return None;
        }
        node.attrs.iter().find_map(|attr| match &attr.value {
            SvgAttributeValue::StringStorage(id) if attr.name == AId::Id => Some(id.as_str()),
            _ => None,
        })
    }

    fn count<'p>(
        nodes: &[Option<NestedNodeData<'_>>],
        plan: &'p Plan,
        counts: &mut HashMap<&'p str, usize>,
    ) {
        for node in nodes.iter().flatten() {
            if let Some(id) = wrapper_id(node)
                && let Some(placement) = plan.placements.iter().find(|p| &*p.id == id)
            {
                *counts.entry(&placement.id).or_default() += 1;
            }
            count(&node.children, plan, counts);
        }
    }

    fn apply<'p>(
        nodes: &mut [Option<NestedNodeData<'_>>],
        plan: &'p Plan,
        counts: &HashMap<&'p str, usize>,
        seen: &mut HashMap<&'p str, usize>,
    ) {
        for node in nodes.iter_mut().flatten() {
            let found = wrapper_id(node).and_then(|id| {
                let placement = plan.placements.iter().find(|p| &*p.id == id)?;
                let occurrence = seen.entry(&placement.id).or_default();
                let current = *occurrence;
                *occurrence += 1;
                plan.placements.iter().find(|p| {
                    &*p.id == id && p.occurrence == current && counts.get(&*p.id) == Some(&p.count)
                })
            });
            if let Some(placement) = found {
                let mut attrs = std::mem::take(&mut node.attrs).into_vec();
                attrs.retain(|attr| attr.name != AId::Transform && attr.name != AId::Display);
                attrs.push(match placement.action {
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
            }
            apply(&mut node.children, plan, counts, seen);
        }
    }

    impl Plan {
        /// Writes the plan into the wrappers of a compile-time tree. A wrapper id that occurs
        /// a different number of times than in the converted frame (a wrapper the converter
        /// dropped) is left as it is.
        pub(crate) fn apply_nested(&self, nodes: &mut [Option<NestedNodeData<'_>>]) {
            let mut counts = HashMap::new();
            count(nodes, self, &mut counts);
            apply(nodes, self, &counts, &mut HashMap::new());
        }
    }
}

impl Plan {
    /// Writes the plan into the wrappers of an SVG string built by `svgr!`, where a wrapper
    /// is exactly `<g id="...">` and everything after its `id` was written here.
    #[cfg_attr(
        all(feature = "compile-time-svgtree", not(target_arch = "wasm32")),
        allow(dead_code)
    )]
    pub(crate) fn apply_str(&self, svg: &str) -> String {
        let mut out = svg.to_owned();
        for placement in &self.placements {
            let token = format!("<g id=\"{}\"", placement.id);
            let starts: Vec<usize> = out.match_indices(&token).map(|(at, _)| at).collect();
            if starts.len() != placement.count {
                continue;
            }
            let start = starts[placement.occurrence] + token.len();
            let Some(end) = out[start..].find('>').map(|end| start + end) else {
                continue;
            };
            let attrs = match placement.action {
                Action::Move { x, y } => format!(" transform=\"translate({x} {y})\""),
                Action::Hide => " display=\"none\"".to_owned(),
            };
            out.replace_range(start..end, &attrs);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Svgr, label, svgr};

    fn convert(svgr: &Svgr) -> usvgr::Tree {
        svgr.convert(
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
        for (a, e) in actual.to_array().into_iter().zip(expected.to_array()) {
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
    fn placing_twice_is_placing_once() {
        let mut svgr = scene(
            label("pill", pill())
                .pin_to("chef", Edge::Bottom, 10.)
                .into(),
        );
        let first = plan(&Layout::from_tree(&convert(&svgr)));
        svgr.place(&first);
        let placed = Layout::from_tree(&convert(&svgr));
        let second = plan(&placed);
        assert_eq!(second.placements, first.placements);
        svgr.place(&second);
        assert_eq!(
            Layout::from_tree(&convert(&svgr))
                .get("pill")
                .unwrap()
                .bounds,
            placed.get("pill").unwrap().bounds
        );

        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                <rect id="chef" x="320" y="240" width="100" height="80"/>
                <g id="{}"><rect width="80" height="20"/></g>
            </svg>"#,
            role::encode(&role::Role::Label {
                name: "pill".into(),
                relation: Relation::Pinned(Pinned {
                    target: "chef".into(),
                    edge: Edge::Top,
                    gap: 10.,
                    along: 0.5,
                    offset: (0., 0.)
                })
            })
        );
        let layout = |svg: &str| {
            Layout::from_tree(
                &usvgr::Tree::from_str(
                    svg,
                    &usvgr::Options::default(),
                    &usvgr::fontdb::Database::new(),
                )
                .unwrap(),
            )
        };
        let once = plan(&layout(&svg)).apply_str(&svg);
        let twice = plan(&layout(&once)).apply_str(&once);
        assert_eq!(twice, once);
        assert_box(&layout(&once), "pill", Bounds::new(330., 210., 80., 20.));
    }
}
