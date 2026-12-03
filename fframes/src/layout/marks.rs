//! `frame --layout`: what `inspect --layout` checked in a frame and what it found there, as
//! one list of marks for a drawer to paint over the frame.
use std::collections::HashMap;

use super::check::{checked_boxes, zone_box};
use super::{Bounds, ElementKind, Layout, LayoutRules, Relation, resolve};
use crate::diagnostics::Diagnostic;

/// A box, area or line drawn over a frame, in `viewBox` units.
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub kind: MarkKind,
    pub bounds: Bounds,
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MarkKind {
    /// A keep-clear zone.
    Zone,
    /// Where two things overlap that should not: texts, a label and an element, text and a
    /// zone.
    Overlap,
    /// The element a pinned or `about` label labels.
    Target,
    /// From a label to its target, between the nearest points of their boxes. `bounds`
    /// spans the line.
    Link { from: (f32, f32), to: (f32, f32) },
    /// A label no finding involves.
    Passes,
    /// A label or element a finding involves.
    Fails,
}

/// The marks of a frame in drawing order, from its layout, the keep-clear zones of `rules`
/// and the findings in it (`found`, the frame's diagnostics).
pub fn marks(layout: &Layout, rules: &LayoutRules, found: &[Diagnostic]) -> Vec<Mark> {
    let elements = layout.elements();
    let visible = checked_boxes(layout);
    let mark = |kind, bounds, tag: Option<String>| Mark { kind, bounds, tag };

    let drawn_zones = (0..elements.len()).filter_map(|index| {
        Some((
            elements[index].name.as_deref()?.to_owned(),
            zone_box(layout, index)?,
        ))
    });
    let given_zones = rules
        .zones
        .iter()
        .map(|z| (z.name.clone(), z.on(layout.canvas())));
    let mut marks: Vec<Mark> = drawn_zones
        .chain(given_zones)
        .map(|(name, bounds)| mark(MarkKind::Zone, bounds, Some(name)))
        .collect();

    let label_names: Vec<&str> = elements
        .iter()
        .filter(|e| matches!(e.kind, ElementKind::Label { .. }))
        .filter_map(|e| e.name.as_deref())
        .collect();
    // What the findings say about each label, shown in its tag; present means it fails.
    let mut notes: HashMap<&str, Vec<String>> = HashMap::new();
    let mut failing = Vec::new();
    for diagnostic in found {
        match diagnostic {
            Diagnostic::TextOverText { bounds, .. } => {
                marks.push(mark(
                    MarkKind::Overlap,
                    *bounds,
                    Some("text over text".into()),
                ));
            }
            Diagnostic::TextInZone { zone, bounds, .. } => {
                let tag = format!("text in zone \"{zone}\"");
                marks.push(mark(MarkKind::Overlap, *bounds, Some(tag)));
            }
            Diagnostic::TextClipped { bbox, .. } => {
                let [x, y, width, height] = *bbox;
                let bounds = Bounds::new(x, y, width, height);
                failing.push(mark(
                    MarkKind::Fails,
                    bounds,
                    Some("cut off by edge".into()),
                ));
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
                    format!("covered {covered:.0}% by \"{label}\"")
                } else {
                    format!("drawn over \"{label}\"")
                };
                if label_names.contains(&element.as_str()) {
                    notes.entry(element).or_default().push(tag);
                } else {
                    let tag = format!("{element}: {tag}");
                    failing.push(mark(MarkKind::Fails, *element_bounds, Some(tag)));
                }
            }
            Diagnostic::LabelDrift {
                label, distance, ..
            } => {
                let note = format!("{distance:.0} px from target");
                notes.entry(label).or_default().push(note);
            }
            Diagnostic::LabelWithoutTarget { label, target } => {
                let note = format!("target \"{target}\" not on screen");
                notes.entry(label).or_default().push(note);
            }
            Diagnostic::AboutTargetMissing { label, target } => {
                let note = format!("no element has id \"{target}\"");
                notes.entry(label).or_default().push(note);
            }
            _ => {}
        }
    }

    let mut targets = Vec::new();
    let mut links = Vec::new();
    let mut labels = Vec::new();
    for (element, visible) in elements.iter().zip(&visible) {
        let (ElementKind::Label { relation }, Some(name), Some(body)) =
            (&element.kind, element.name.as_deref(), *visible)
        else {
            continue;
        };
        let target = match relation {
            Relation::Free => None,
            Relation::Pinned(pinned) => Some(&pinned.target),
            Relation::About { target, .. } => Some(target),
        };
        if let Some((target, index)) = target
            .and_then(|target| Some((target, layout.find(target).ok()?)))
            .filter(|&(_, index)| resolve::is_shown(layout, index))
        {
            let target_box = elements[index].bounds;
            let target_mark = mark(MarkKind::Target, target_box, Some(target.clone()));
            if !targets.contains(&target_mark) {
                targets.push(target_mark);
            }
            if let Some((from, to)) = nearest_points(&body, &target_box) {
                let span = Bounds::new(from.0.min(to.0), from.1.min(to.1), 0., 0.);
                let span = span.union(&Bounds::new(from.0.max(to.0), from.1.max(to.1), 0., 0.));
                links.push(mark(MarkKind::Link { from, to }, span, None));
            }
        }
        let (kind, tag) = match notes.get(name) {
            None => (MarkKind::Passes, name.to_owned()),
            Some(notes) if notes.is_empty() => (MarkKind::Fails, name.to_owned()),
            Some(notes) => (MarkKind::Fails, format!("{name}: {}", notes.join("; "))),
        };
        labels.push(mark(kind, body, Some(tag)));
    }

    marks.extend(targets);
    marks.extend(links);
    marks.extend(failing);
    marks.extend(labels);
    marks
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
    let (ax, bx) = axis(a.left(), a.right(), b.left(), b.right());
    let (ay, by) = axis(a.top(), a.bottom(), b.top(), b.bottom());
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
    fn zones_are_drawn_where_they_are_checked() {
        let frame = svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 540 960" width="1080" height="1920">
                {crate::keep_clear("webcam", svgr!(<rect x="300" y="400" width="200" height="150" opacity="0" />))}
            </svg>
        );
        let (options, fontdb) = dm_sans();
        let tree = frame
            .into_svg_tree(&options, &mut usvgr::Cache::default(), &fontdb)
            .unwrap();
        let layout = Layout::from_tree(&tree);
        let rules = LayoutRules {
            zones: crate::layout::Zone::shorts(),
        };
        let drawn = marks(&layout, &rules, &[]);
        let zones: Vec<(&str, Bounds)> = drawn
            .iter()
            .filter(|m| m.kind == MarkKind::Zone)
            .map(|m| (m.tag.as_deref().unwrap(), m.bounds))
            .collect();
        assert_eq!(zones[0], ("webcam", Bounds::new(300., 400., 200., 150.)));
        assert_eq!(zones[1], ("shorts top", Bounds::new(0., 0., 540., 110.)));
    }

    #[test]
    fn a_good_pinned_label_passes_a_bad_about_label_and_what_it_covers_fail() {
        let frame = svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="wall" x="0" y="0" width="1920" height="600" fill="#cba" />
                <circle id="clock" cx="742" cy="180" r="25" fill="#fff" />
                <rect id="lamp" x="1400" y="300" width="60" height="120" fill="#ff0" />
                {label("good", pill(0., 0., "good")).pin_to("lamp", Edge::Top, 10.)}
                {label("bad", pill(730., 170., "bad")).about("lamp")}
            </svg>
        );
        let (options, fontdb) = dm_sans();
        let tree = frame
            .into_svg_tree(&options, &mut usvgr::Cache::default(), &fontdb)
            .unwrap();
        let layout = Layout::from_tree(&tree);
        let rules = LayoutRules::default();
        let marks = marks(&layout, &rules, &check(&layout, &rules));

        let of = |kind: MarkKind| -> Vec<&str> {
            marks
                .iter()
                .filter(|m| m.kind == kind)
                .filter_map(|m| m.tag.as_deref())
                .collect()
        };
        assert_eq!(of(MarkKind::Passes), ["good"], "{marks:?}");
        let fails = of(MarkKind::Fails);
        assert!(
            fails
                .iter()
                .any(|tag| tag.starts_with("bad: ") && tag.contains("from target")),
            "{fails:?}"
        );
        let clock = marks
            .iter()
            .find(|m| {
                m.kind == MarkKind::Fails
                    && m.tag
                        .as_deref()
                        .is_some_and(|t| t.starts_with("clock: covered"))
            })
            .unwrap_or_else(|| panic!("{marks:?}"));
        assert!(
            clock.tag.as_deref().unwrap().contains("by \"bad\""),
            "{clock:?}"
        );
        assert_eq!(clock.bounds, Bounds::new(717., 155., 50., 50.));
        assert!(
            marks.iter().any(|m| m.kind == MarkKind::Overlap),
            "{marks:?}"
        );
        assert_eq!(of(MarkKind::Target), ["lamp"], "{marks:?}");
        let link = |m: &&Mark| matches!(m.kind, MarkKind::Link { .. });
        assert_eq!(marks.iter().filter(link).count(), 2, "{marks:?}");
    }
}
