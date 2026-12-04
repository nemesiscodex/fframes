//! `frame --layout`: the facts `inspect --layout` reports for a frame, as one list of marks for
//! a drawer to paint over the frame.
use std::collections::HashMap;

use super::check::{checked_boxes, is_solid};
use super::{Bounds, ElementKind, Layout, Relation, Zone};
use crate::diagnostics::Diagnostic;

/// What `frame --layout` draws over a frame, in `viewBox` units.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Marks {
    /// In drawing order.
    pub marks: Vec<Mark>,
    /// What no tag may cover: the box of every label and of every text.
    pub keep_clear: Vec<Bounds>,
}

/// A box, area or line drawn over a frame.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Mark {
    pub kind: MarkKind,
    pub bounds: Bounds,
    /// Written next to the box, outside it. A label drawn only with lines (a leader) has none.
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum MarkKind {
    /// A zone of `--zone`.
    Zone,
    /// The common part of two things a fact names: texts, a label and an element, text and a
    /// zone.
    Overlap,
    /// The element a pinned or `about` label labels.
    Target,
    /// From a label to its target, between the nearest points of their boxes. `bounds`
    /// spans the line.
    Link { from: (f32, f32), to: (f32, f32) },
    /// A label no fact names.
    Clear,
    /// A label or element a fact names.
    Named,
}

/// The marks of a frame, from its layout, the `zones` and the facts found in it (`found`, the
/// frame's diagnostics).
pub(crate) fn marks<'a>(
    layout: &Layout,
    zones: &[Zone],
    found: impl IntoIterator<Item = &'a Diagnostic>,
) -> Marks {
    let elements = layout.elements();
    let mark = |kind, bounds, tag: Option<String>| Mark { kind, bounds, tag };
    let mut marks: Vec<Mark> = zones
        .iter()
        .map(|zone| mark(MarkKind::Zone, zone.bounds, Some(zone.name.clone())))
        .collect();

    let is_label = |name: &str| {
        elements
            .iter()
            .any(|e| matches!(e.kind, ElementKind::Label { .. }) && e.name.as_deref() == Some(name))
    };
    let label_of = |owner: &Option<String>| {
        let owner = layout.find(owner.as_deref()?).ok()?;
        std::iter::once(owner)
            .chain(layout.ancestors(owner))
            .find(|&index| matches!(elements[index].kind, ElementKind::Label { .. }))
            .and_then(|label| elements[label].name.as_deref())
    };
    // What the facts say about each label, shown in its tag; present means a fact names it.
    let mut notes: HashMap<&str, Vec<String>> = HashMap::new();
    let mut named = Vec::new();
    for diagnostic in found {
        match diagnostic {
            Diagnostic::TextOverText {
                a_owner,
                b_owner,
                bounds,
                ..
            } => {
                let tag = "text over text";
                marks.push(mark(MarkKind::Overlap, *bounds, Some(tag.into())));
                for label in [a_owner, b_owner].into_iter().filter_map(label_of) {
                    notes.entry(label).or_default().push(tag.into());
                }
            }
            Diagnostic::TextInZone {
                owner,
                zone,
                bounds,
                ..
            } => {
                let tag = format!("text in \"{zone}\"");
                if let Some(label) = label_of(owner) {
                    notes.entry(label).or_default().push(tag.clone());
                }
                marks.push(mark(MarkKind::Overlap, *bounds, Some(tag)));
            }
            Diagnostic::TextClipped { bbox, owner, .. } => {
                let [x, y, width, height] = *bbox;
                let bounds = Bounds::new(x, y, width, height);
                if let Some(label) = label_of(owner) {
                    notes.entry(label).or_default().push("cut off".into());
                }
                named.push(mark(MarkKind::Named, bounds, Some("cut off".into())));
            }
            Diagnostic::LabelCovers {
                label,
                element,
                covered,
                label_on_top,
                bounds,
                element_bounds,
            } => {
                marks.push(mark(MarkKind::Overlap, *bounds, None));
                notes.entry(label).or_default();
                let covered = covered * 100.;
                let tag = if *label_on_top {
                    format!("{covered:.0}% under \"{label}\"")
                } else {
                    format!("over \"{label}\"")
                };
                if is_label(element) {
                    notes.entry(element).or_default().push(tag);
                } else {
                    let tag = format!("{element}: {tag}");
                    named.push(mark(MarkKind::Named, *element_bounds, Some(tag)));
                }
            }
            Diagnostic::LabelDrift {
                label, distance, ..
            } => {
                let note = format!("{distance:.0} from target");
                notes.entry(label).or_default().push(note);
            }
            Diagnostic::LabelWithoutTarget { label, target } => {
                let note = format!("\"{target}\" not on screen");
                notes.entry(label).or_default().push(note);
            }
            _ => {}
        }
    }

    let visible = checked_boxes(layout);
    let mut keep_clear: Vec<Bounds> = elements
        .iter()
        .zip(&visible)
        .filter(|(element, _)| element.kind == ElementKind::Text)
        .filter_map(|(_, visible)| *visible)
        .collect();
    let mut targets = Vec::new();
    let mut links = Vec::new();
    let mut labels = Vec::new();
    for (index, element) in elements.iter().enumerate() {
        let (ElementKind::Label { relation }, Some(name), Some(body)) =
            (&element.kind, element.name.as_deref(), visible[index])
        else {
            continue;
        };
        keep_clear.push(body);
        let target = match relation {
            Relation::Free => None,
            Relation::Pinned(pinned) => Some(&pinned.target),
            Relation::About { target, .. } => Some(target),
        };
        if let Some((target, index)) = target
            .and_then(|target| Some((target, layout.find(target).ok()?)))
            .filter(|&(_, index)| layout.is_shown(index))
        {
            let target_box = elements[index].bounds;
            let target_mark = mark(MarkKind::Target, target_box, Some(target.clone()));
            if !targets.contains(&target_mark) {
                targets.push(target_mark);
            }
            if let Some((from, to)) = nearest_points(&body, &target_box) {
                let span = Bounds::new(
                    from.0.min(to.0),
                    from.1.min(to.1),
                    (from.0 - to.0).abs(),
                    (from.1 - to.1).abs(),
                );
                links.push(mark(MarkKind::Link { from, to }, span, None));
            }
        }
        let (kind, tag) = match notes.get(name) {
            None => (MarkKind::Clear, name.to_owned()),
            Some(notes) if notes.is_empty() => (MarkKind::Named, name.to_owned()),
            Some(notes) => (MarkKind::Named, format!("{name}: {}", notes.join("; "))),
        };
        let leader = !layout
            .painted_parts(index)
            .any(|part| visible[part].is_some() && is_solid(&elements[part]));
        labels.push(mark(kind, body, (!leader).then_some(tag)));
    }

    marks.extend(targets);
    marks.extend(links);
    marks.extend(named);
    marks.extend(labels);
    Marks { marks, keep_clear }
}

/// The closest pair of points of two boxes, `None` when they touch or overlap.
fn nearest_points(a: &Bounds, b: &Bounds) -> Option<((f32, f32), (f32, f32))> {
    if a.distance_to(b) == 0. {
        return None;
    }
    let axis = |a_start: f32, a_end: f32, b_start: f32, b_end: f32| {
        if a_end < b_start {
            (a_end, b_start)
        } else if b_end < a_start {
            (a_start, b_end)
        } else {
            let middle = f32::midpoint(a_start.max(b_start), a_end.min(b_end));
            (middle, middle)
        }
    };
    let (ax, bx) = axis(a.x, a.right(), b.x, b.right());
    let (ay, by) = axis(a.y, a.bottom(), b.y, b.bottom());
    Some(((ax, ay), (bx, by)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::check;
    use crate::layout::tests::dm_sans;
    use crate::{Edge, Svgr, label, svgr};

    fn pill(x: f32, y: f32, text: &str) -> Svgr<'_> {
        svgr!(
            <g>
                <rect x={x} y={y} width="90" height="30" rx="15" fill="#111" />
                <text x={x + 12.} y={y + 21.} font-size="18" fill="#fff">{text}</text>
            </g>
        )
    }

    #[test]
    fn marks_show_the_facts_of_the_frame() {
        // Coverage is by part boxes: the round clock counts as its 50x50 box, and "bad" is over
        // 37x30 of it, 44%. "bad" is 589 units from the lamp: 580 to the left of it and 100
        // above.
        let frame = svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="wall" x="0" y="0" width="1920" height="600" fill="#cba" />
                <circle id="clock" cx="742" cy="180" r="25" fill="#fff" />
                <rect id="lamp" x="1400" y="300" width="60" height="120" fill="#ff0" />
                {label("good", pill(0., 0., "good")).pin_to("lamp", Edge::Top, 10.)}
                {label("bad", pill(730., 170., "bad")).about("lamp")}
                {label("leader", svgr!(<path d="M1300 700 L1420 430" fill="none" stroke="#fff" stroke-width="3" />))}
            </svg>
        );
        let (options, fontdb) = dm_sans();
        let tree = frame
            .into_svg_tree(&options, &mut usvgr::Cache::default(), &fontdb)
            .unwrap();
        let zones = [Zone {
            name: "webcam".into(),
            bounds: Bounds::new(1500., 0., 420., 300.),
        }];
        let (layout, found) = check(&tree, &zones);
        let marks = marks(&layout, &zones, &found).marks;

        let tags = |kind: MarkKind| -> Vec<&str> {
            marks
                .iter()
                .filter(|m| m.kind == kind)
                .filter_map(|m| m.tag.as_deref())
                .collect()
        };
        assert_eq!(tags(MarkKind::Zone), ["webcam"]);
        assert_eq!(
            tags(MarkKind::Clear),
            ["good"],
            "a leader has no tag: {marks:?}"
        );
        let clear = marks.iter().filter(|m| m.kind == MarkKind::Clear);
        assert_eq!(clear.count(), 2, "{marks:?}");
        assert_eq!(
            tags(MarkKind::Named),
            ["clock: 44% under \"bad\"", "bad: 589 from target"],
            "{marks:?}"
        );
        assert_eq!(tags(MarkKind::Target), ["lamp"], "{marks:?}");
        let overlaps: Vec<Bounds> = marks
            .iter()
            .filter(|m| m.kind == MarkKind::Overlap)
            .map(|m| m.bounds)
            .collect();
        assert_eq!(overlaps, [Bounds::new(730., 170., 37., 30.)]);
        let links = marks
            .iter()
            .filter(|m| matches!(m.kind, MarkKind::Link { .. }));
        assert_eq!(links.count(), 2, "{marks:?}");
    }

    #[test]
    fn a_label_whose_text_a_fact_names_is_red() {
        // "over" sets its text on a caption, "cut" runs off the right edge, "zoned" is in the
        // webcam zone, "fine" is alone.
        let frame = svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <text x="105" y="125" font-size="40" fill="#000">"caption"</text>
                {label("over", pill(100., 100., "over"))}
                {label("cut", pill(1895., 500., "cut"))}
                {label("zoned", pill(1600., 100., "zoned"))}
                {label("fine", pill(800., 800., "fine"))}
            </svg>
        );
        let (options, fontdb) = dm_sans();
        let tree = frame
            .into_svg_tree(&options, &mut usvgr::Cache::default(), &fontdb)
            .unwrap();
        let zones = [Zone {
            name: "webcam".into(),
            bounds: Bounds::new(1500., 0., 420., 300.),
        }];
        let mut found = crate::diagnostics::inspect_tree(&tree, 1920., 1080.);
        let (layout, checks) = check(&tree, &zones);
        crate::layout::name_text_owners(&layout, &mut found);
        found.extend(checks);
        let marks = marks(&layout, &zones, &found).marks;
        let kinds: Vec<(MarkKind, &str)> = marks
            .iter()
            .filter(|m| matches!(m.kind, MarkKind::Clear | MarkKind::Named))
            .filter_map(|m| Some((m.kind, m.tag.as_deref()?)))
            .filter(|(_, tag)| !tag.starts_with("cut off"))
            .collect();
        assert_eq!(
            kinds,
            [
                (MarkKind::Named, "over: text over text"),
                (MarkKind::Named, "cut: cut off"),
                (MarkKind::Named, "zoned: text in \"webcam\""),
                (MarkKind::Clear, "fine"),
            ],
            "{found:?}"
        );
    }
}
