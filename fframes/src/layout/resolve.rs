//! Moves pinned labels next to their targets: a pure [`plan`] from the boxes of a converted
//! frame, written into the frame before it is converted again.
use std::collections::HashMap;

use super::{Bounds, Edge, ElementKind, Layout, LookupError, MIN_OPACITY, Pinned, Relation, role};
use crate::diagnostics::{self, Diagnostic};

/// What is written into a label's wrapper `<g>`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Action {
    /// `transform="translate(x y)"`, in the coordinates of the wrapper's parent.
    Move { x: f32, y: f32 },
    /// `display="none"`.
    Hide,
}

/// The action for the wrapper whose `id` is `id`. Numbering gives each pinned wrapper of a
/// frame its own `id` before the first conversion, see `number_pins`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Placement {
    pub(crate) id: Box<str>,
    pub(crate) action: Action,
}

#[derive(Debug, Default)]
pub(crate) struct Plan {
    pub(crate) placements: Vec<Placement>,
    pub(crate) problems: Vec<Diagnostic>,
}

/// The plan for a converted frame whose pinned labels are numbered, `None` when none is
/// left to place. Problems go to the diagnostics collector.
pub(crate) fn place_pins(tree: &usvgr::Tree) -> Option<Plan> {
    let plan = plan(&Layout::from_tree(tree));
    for problem in &plan.problems {
        diagnostics::report(problem.clone());
    }
    (!plan.placements.is_empty()).then_some(plan)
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

/// Whether labels pinned to the element can show: a part of it that is not faded out is on
/// the canvas.
pub(crate) fn is_shown(layout: &Layout, index: usize) -> bool {
    layout.painted_parts(index).any(|part| {
        let part = &layout.elements()[part];
        part.opacity >= MIN_OPACITY && part.visible_bounds.is_some()
    })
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

    let placements = elements
        .iter()
        .enumerate()
        .filter_map(|(index, element)| {
            Some(Placement {
                id: element.role_id.clone()?,
                action: *actions.get(&index)?,
            })
        })
        .collect();
    Plan {
        placements,
        problems,
    }
}

#[cfg(all(feature = "compile-time-svgtree", not(target_arch = "wasm32")))]
mod nested {
    use usvgr::svgtree::{
        AId, Attribute, EId, NestedNodeData, NestedNodeKind, SvgAttributeValue, svgrtypes,
    };

    use super::{Action, Plan, role};

    fn is_group(node: &NestedNodeData<'_>) -> bool {
        node.kind == (NestedNodeKind::Element { tag_name: EId::G })
    }

    fn wrapper_id<'n>(node: &'n NestedNodeData<'_>) -> Option<&'n str> {
        if !is_group(node) {
            return None;
        }
        node.attrs.iter().find_map(|attr| match &attr.value {
            SvgAttributeValue::StringStorage(id) if attr.name == AId::Id => Some(id.as_str()),
            _ => None,
        })
    }

    /// Numbers the pinned labels of a compile-time tree in document order, so that a wrapper
    /// keeps its own `id` when the converter drops a copy of it. `false` when there is none,
    /// and the frame converts once.
    pub(crate) fn number_pins(nodes: &mut [Option<NestedNodeData<'_>>]) -> bool {
        fn walk(nodes: &mut [Option<NestedNodeData<'_>>], next: &mut usize) {
            for node in nodes.iter_mut().flatten() {
                // `svgr!` gives a static hash only to markup without `{}`, so no label.
                if node.static_hash.is_some() {
                    continue;
                }
                if is_group(node) {
                    for attr in &mut node.attrs {
                        let numbered = match &attr.value {
                            SvgAttributeValue::StringStorage(id)
                                if attr.name == AId::Id && role::is_pinned_label(id) =>
                            {
                                role::numbered(id, *next)
                            }
                            _ => continue,
                        };
                        attr.value = numbered.into();
                        *next += 1;
                    }
                }
                walk(&mut node.children, next);
            }
        }

        if !role::roles_possible() {
            return false;
        }
        let mut next = 0;
        walk(nodes, &mut next);
        next > 0
    }

    impl Plan {
        /// Writes the plan into the wrappers of a compile-time tree.
        pub(crate) fn apply_nested(&self, nodes: &mut [Option<NestedNodeData<'_>>]) {
            for node in nodes.iter_mut().flatten() {
                if node.static_hash.is_some() {
                    continue;
                }
                let found =
                    wrapper_id(node).and_then(|id| self.placements.iter().find(|p| &*p.id == id));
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
                self.apply_nested(&mut node.children);
            }
        }
    }
}

#[cfg(all(feature = "compile-time-svgtree", not(target_arch = "wasm32")))]
pub(crate) use nested::number_pins;

/// `number_pins` for an SVG string built by `svgr!`, where a wrapper is exactly
/// `<g id="...">`. `None` when there is no pinned label.
#[cfg_attr(
    all(feature = "compile-time-svgtree", not(target_arch = "wasm32")),
    allow(dead_code)
)]
pub(crate) fn number_pins_str(svg: &str) -> Option<String> {
    const OPEN: &str = "<g id=\"";
    if !role::roles_possible() {
        return None;
    }
    let mut out = String::with_capacity(svg.len());
    let mut rest = svg;
    let mut next = 0;
    while let Some(at) = rest.find(OPEN) {
        let start = at + OPEN.len();
        let Some(end) = rest[start..].find('"').map(|end| start + end) else {
            break;
        };
        let id = &rest[start..end];
        out.push_str(&rest[..start]);
        if role::is_pinned_label(id) {
            out.push_str(&role::numbered(id, next));
            next += 1;
        } else {
            out.push_str(id);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    (next > 0).then_some(out)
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
            let Some(start) = out.find(&token).map(|at| at + token.len()) else {
                continue;
            };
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
