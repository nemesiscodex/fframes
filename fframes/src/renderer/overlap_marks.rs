//! `frame --overlaps`: the facts `inspect --overlaps` reports for a frame, as one list of
//! marks for [`super::overlaps_overlay`] to paint over the frame.
use std::collections::HashMap;

use crate::bounds::{Bounds, ElementKind, FrameBounds};
use crate::diagnostics::Diagnostic;
use crate::overlaps::{OverlapOptions, checked_boxes, is_solid};
use crate::pin::Relation;

/// What `frame --overlaps` draws over a frame, in `viewBox` units.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Marks {
    /// In drawing order.
    pub marks: Vec<Mark>,
    /// What no tag may cover: the box of every checked element and of every text.
    pub keep_clear: Vec<Bounds>,
}

/// A box, area or line drawn over a frame.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Mark {
    pub kind: MarkKind,
    pub bounds: Bounds,
    /// Written next to the box, outside it. An element drawn only with lines (a leader) has
    /// none.
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum MarkKind {
    /// A zone of `--zone`.
    Zone,
    /// The common part of two things a fact names: texts, a checked element and another
    /// element, text and a zone.
    Overlap,
    /// The element a pinned or `about` element relates to.
    Target,
    /// From a pinned or `about` element to its target, between the nearest points of their
    /// boxes. `bounds` spans the line.
    Link { from: (f32, f32), to: (f32, f32) },
    /// A checked element (pinned, `about` or `--check-overlap`) no fact names.
    Clear,
    /// An element a fact names.
    Named,
}

/// The marks of a frame, from its bounds, the zones and `--check-overlap` elements of
/// `options`, the `relations` of its pinned and `about` elements and the facts found in it
/// (`found`, the frame's diagnostics).
pub(crate) fn marks<'a>(
    bounds: &FrameBounds,
    options: &OverlapOptions,
    relations: &[Relation],
    found: impl IntoIterator<Item = &'a Diagnostic>,
) -> Marks {
    let elements = bounds.elements();
    // The checked elements, with the target of the pinned and `about` ones.
    let mut checked: HashMap<usize, Option<usize>> = HashMap::new();
    let subjects = relations
        .iter()
        .map(|relation| (&relation.element, Some(&relation.target)))
        .chain(options.elements.iter().map(|check| (&check.id, None)));
    for (id, target) in subjects {
        if let Ok(index) = bounds.find(id) {
            let target = target.and_then(|target| bounds.find(target).ok());
            checked.entry(index).or_insert(target);
        }
    }
    let is_checked = |name: &str| {
        bounds
            .find(name)
            .is_ok_and(|index| checked.contains_key(&index))
    };
    // The checked element a text is in, from the nearest named group the text is in.
    let checked_owner = |owner: &Option<String>| {
        let owner = bounds.find(owner.as_deref()?).ok()?;
        std::iter::successors(Some(owner), |&index| elements[index].parent)
            .find(|index| checked.contains_key(index))
            .and_then(|index| elements[index].name())
    };

    let mark = |kind, bounds, tag: Option<String>| Mark { kind, bounds, tag };
    let mut marks: Vec<Mark> = options
        .zones
        .iter()
        .map(|zone| mark(MarkKind::Zone, zone.bounds, Some(zone.name.clone())))
        .collect();
    // What the facts say about each checked element, shown in its tag; present means a fact
    // names it.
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
                for owner in [a_owner, b_owner].into_iter().filter_map(checked_owner) {
                    notes.entry(owner).or_default().push(tag.into());
                }
            }
            Diagnostic::TextInZone {
                owner,
                zone,
                bounds,
                ..
            } => {
                let tag = format!("text in \"{zone}\"");
                if let Some(owner) = checked_owner(owner) {
                    notes.entry(owner).or_default().push(tag.clone());
                }
                marks.push(mark(MarkKind::Overlap, *bounds, Some(tag)));
            }
            Diagnostic::TextClipped { bbox, owner, .. } => {
                let [x, y, width, height] = *bbox;
                if let Some(owner) = checked_owner(owner) {
                    notes.entry(owner).or_default().push("cut off".into());
                }
                let bounds = Bounds::new(x, y, width, height);
                named.push(mark(MarkKind::Named, bounds, Some("cut off".into())));
            }
            Diagnostic::ElementOverlap {
                element,
                other,
                covered,
                on_top,
                bounds,
                other_bounds,
            } => {
                marks.push(mark(MarkKind::Overlap, *bounds, None));
                notes.entry(element).or_default();
                let covered = covered * 100.;
                let tag = if *on_top {
                    format!("{covered:.0}% under \"{element}\"")
                } else {
                    format!("over \"{element}\"")
                };
                if is_checked(other) {
                    notes.entry(other).or_default().push(tag);
                } else {
                    let tag = format!("{other}: {tag}");
                    named.push(mark(MarkKind::Named, *other_bounds, Some(tag)));
                }
            }
            Diagnostic::AboutDrift {
                element, distance, ..
            } => {
                let note = format!("{distance:.0} from target");
                notes.entry(element).or_default().push(note);
            }
            Diagnostic::AboutTargetMissing { element, target } => {
                let note = format!("\"{target}\" not on screen");
                notes.entry(element).or_default().push(note);
            }
            _ => {}
        }
    }

    // The boxes the checks compare: seen parts only, a checked element not in its parent's.
    let visible = checked_boxes(bounds, &checked);
    let mut keep_clear: Vec<Bounds> = elements
        .iter()
        .zip(&visible)
        .filter(|(element, _)| element.kind() == ElementKind::Text)
        .filter_map(|(_, visible)| *visible)
        .collect();
    let mut targets = Vec::new();
    let mut links = Vec::new();
    let mut subjects = Vec::new();
    for (index, element) in elements.iter().enumerate() {
        let (Some(&target), Some(name), Some(body)) =
            (checked.get(&index), element.name(), visible[index])
        else {
            continue;
        };
        keep_clear.push(body);
        if let Some(target) = target
            && let Some(target_box) = visible[target]
        {
            let tag = elements[target].name().map(str::to_owned);
            let target_mark = mark(MarkKind::Target, target_box, tag);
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
        let leader = !bounds
            .painted_parts(index, |at| checked.contains_key(&at))
            .any(|part| visible[part].is_some() && is_solid(&elements[part]));
        subjects.push(mark(kind, body, (!leader).then_some(tag)));
    }

    marks.extend(targets);
    marks.extend(links);
    marks.extend(named);
    marks.extend(subjects);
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
pub(super) mod tests {
    use super::*;
    use crate::overlaps::{ElementCheck, Zone};
    use crate::{Svgr, svgr};

    pub(in crate::renderer) fn dm_sans() -> (usvgr::Options<'static>, usvgr::fontdb::Database) {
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

    /// Converts `frame` like `frame --overlaps` does and returns its marks and every fact
    /// found in it.
    pub(in crate::renderer) fn checked_frame(
        frame: Svgr<'_>,
        options: &OverlapOptions,
    ) -> (FrameBounds, Marks, Vec<Diagnostic>) {
        let (usvg_options, fontdb) = dm_sans();
        let (tree, relations) = crate::pin::collect_relations(|| {
            frame
                .into_svg_tree(&usvg_options, &mut usvgr::Cache::default(), &fontdb)
                .unwrap()
        });
        let size = tree.size();
        let mut found = crate::diagnostics::inspect_tree(&tree, size.width(), size.height());
        found.extend(crate::overlaps::check_with(&tree, options, &relations));
        let bounds = FrameBounds::from_tree(&tree);
        let marks = marks(&bounds, options, &relations, &found);
        (bounds, marks, found)
    }

    pub(in crate::renderer) fn pill(x: f32, y: f32, text: &str) -> Svgr<'_> {
        svgr!(
            <g>
                <rect x={x} y={y} width="90" height="30" rx="15" fill="#111" />
                <text x={x + 12.} y={y + 21.} font-size="18" fill="#fff">{text}</text>
            </g>
        )
    }

    fn webcam() -> Zone {
        Zone {
            name: "webcam".into(),
            bounds: Bounds::new(1500., 0., 420., 300.),
        }
    }

    fn check(id: &str) -> ElementCheck {
        ElementCheck {
            id: id.into(),
            allow: None,
        }
    }

    #[cfg(feature = "compile-time-svgtree")]
    #[test]
    fn marks_show_the_facts_of_the_frame() {
        use crate::{Edge, pin};
        // Coverage is by part boxes: the round clock counts as its 50x50 box, and "bad" is over
        // 37x30 of it, 44%. "bad" is 589 units from the lamp: 580 to the left of it and 100
        // above. "leader" is a line, checked with --check-overlap.
        let frame = svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="wall" x="0" y="0" width="1920" height="600" fill="#cba" />
                <circle id="clock" cx="742" cy="180" r="25" fill="#fff" />
                <rect id="lamp" x="1400" y="300" width="60" height="120" fill="#ff0" />
                {pin(pill(0., 0., "good")).id("good").to("lamp", Edge::Top, 10.)}
                {pin(pill(730., 170., "bad")).id("bad").about("lamp")}
                <g id="leader"><path d="M1300 700 L1420 430" fill="none" stroke="#fff" stroke-width="3" /></g>
            </svg>
        );
        let options = OverlapOptions {
            zones: vec![webcam()],
            elements: vec![check("leader")],
        };
        let (_, marks, found) = checked_frame(frame, &options);
        let marks = marks.marks;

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
            "{found:?}"
        );
        assert_eq!(tags(MarkKind::Target), ["lamp"], "{marks:?}");
        let overlaps: Vec<Bounds> = marks
            .iter()
            .filter(|m| m.kind == MarkKind::Overlap)
            .map(|m| m.bounds)
            .collect();
        assert_eq!(overlaps, [Bounds::new(730., 170., 37., 30.)]);
        let links: Vec<_> = marks
            .iter()
            .filter_map(|m| match m.kind {
                MarkKind::Link { from, to } => Some((from, to)),
                _ => None,
            })
            .collect();
        // "good" sits 10 above the lamp; "bad" is up and to the left of it.
        assert_eq!(
            links,
            [
                ((1430., 290.), (1430., 300.)),
                ((820., 200.), (1400., 300.))
            ],
            "{marks:?}"
        );
    }

    #[test]
    fn a_checked_element_whose_text_a_fact_names_is_red() {
        // "over" sets its text on a caption, "cut" runs off the right edge, "zoned" is in the
        // webcam zone, "fine" is alone.
        let frame = svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <text x="105" y="125" font-size="40" fill="#000">"caption"</text>
                <g id="over">{pill(100., 100., "over")}</g>
                <g id="cut">{pill(1895., 500., "cut")}</g>
                <g id="zoned">{pill(1600., 100., "zoned")}</g>
                <g id="fine">{pill(800., 800., "fine")}</g>
            </svg>
        );
        let options = OverlapOptions {
            zones: vec![webcam()],
            elements: ["over", "cut", "zoned", "fine"].map(check).into(),
        };
        let (_, marks, found) = checked_frame(frame, &options);
        let kinds: Vec<(MarkKind, &str)> = marks
            .marks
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
