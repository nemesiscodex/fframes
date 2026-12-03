//! `inspect --layout`: what covers what in a frame, measured from its exact boxes.
//!
//! The checks report facts and leave judging them to the reader. They compare boxes, not
//! painted pixels: the box of each part (text, shape, image) for labels, the box of each glyph
//! contour for text, so a label in the hole of a ring still covers the ring. They share what
//! counts as painted: a part takes part only at an effective opacity (its groups' times its
//! paint's) of at least 0.2 and with a visible box, a group only through such parts, and
//! masked content not at all, its painted area cannot be told from boxes.
use super::{Bounds, Element, ElementKind, Layout, MIN_OPACITY, Relation};
use crate::diagnostics::Diagnostic;

/// Below this a common part is noise: glyph boxes that touch at a corner, a label grazing an
/// element's edge.
const MIN_OVERLAP: f32 = 1.;
/// A label covering less than this share of an element's part boxes is not reported...
const MIN_COVERED: f32 = 0.02;
/// ...nor less than this area, in square units.
const MIN_COVERED_AREA: f32 = 16.;

/// A rectangle text has to stay out of, in `viewBox` units (`inspect --zone`).
#[derive(Debug, Clone, PartialEq)]
pub struct Zone {
    pub name: String,
    pub bounds: Bounds,
}

/// The layout facts of one frame: text over text, labels over named elements, `about` labels
/// away from their target, text in `zones`.
pub(crate) fn check(layout: &Layout, zones: &[Zone]) -> Vec<Diagnostic> {
    let checked = Checked {
        layout,
        visible: checked_boxes(layout),
    };
    let mut found = Vec::new();
    text_over_text(&checked, &mut found);
    label_covers(&checked, &mut found);
    about_labels(&checked, &mut found);
    text_in_zones(&checked, zones, &mut found);
    found
}

/// The visible box of every element as the checks see it, `None` for one that takes no part,
/// see the module documentation.
pub(super) fn checked_boxes(layout: &Layout) -> Vec<Option<Bounds>> {
    let elements = layout.elements();
    let seen = |part: &Element| {
        (part.opacity >= MIN_OPACITY && !part.masked)
            .then_some(part.visible_bounds)
            .flatten()
    };
    (0..elements.len())
        .map(|index| {
            layout
                .painted_parts(index)
                .filter_map(|part| seen(&elements[part]))
                .reduce(|a, b| a.union(&b))
        })
        .collect()
}

/// A part that paints its whole box: text, an image or a filled shape, not a stroke-only line
/// (a leader, a lamp cord).
pub(super) fn is_solid(part: &Element) -> bool {
    part.kind != ElementKind::Shape || part.fill_opacity >= MIN_OPACITY
}

/// Names the nearest named element around the text of `TextClipped` and `TextOffCanvas`.
pub(crate) fn name_text_owners(layout: &Layout, diagnostics: &mut [Diagnostic]) {
    let elements = layout.elements();
    for diagnostic in diagnostics {
        let (Diagnostic::TextClipped { bbox, owner, .. }
        | Diagnostic::TextOffCanvas { bbox, owner, .. }) = diagnostic
        else {
            continue;
        };
        *owner = elements
            .iter()
            .find(|e| matches!(e.kind, ElementKind::Text { .. }) && e.bounds.to_array() == *bbox)
            .and_then(|text| text.owner)
            .and_then(|owner| elements[owner].name.as_deref())
            .map(str::to_owned);
    }
}

struct Checked<'l> {
    layout: &'l Layout,
    visible: Vec<Option<Bounds>>,
}

impl Checked<'_> {
    fn name(&self, index: usize) -> String {
        self.layout.elements()[index]
            .name
            .as_deref()
            .unwrap_or_default()
            .to_owned()
    }

    fn owner(&self, index: usize) -> Option<String> {
        Some(self.name(self.layout.elements()[index].owner?))
    }

    /// The visible texts with their content and the boxes of their glyphs left on the canvas
    /// and inside their clip paths.
    fn texts(&self) -> Vec<(usize, &str, Vec<Bounds>)> {
        let canvas = self.layout.canvas();
        self.layout
            .elements()
            .iter()
            .enumerate()
            .filter_map(|(index, element)| {
                let ElementKind::Text { content } = &element.kind else {
                    return None;
                };
                self.visible[index]?;
                let area = match element.clip {
                    Some(clip) => clip.intersect(&canvas)?,
                    None => canvas,
                };
                let ink = element.ink.iter().filter_map(|g| g.intersect(&area));
                Some((index, content.as_str(), ink.collect()))
            })
            .collect()
    }

    /// The visible boxes of the [solid](is_solid) parts of `root`, without the labels drawn
    /// inside it.
    fn solid_parts(&self, root: usize) -> Vec<Bounds> {
        let elements = self.layout.elements();
        self.layout
            .painted_parts(root)
            .filter(|&part| is_solid(&elements[part]))
            .filter_map(|part| self.visible[part])
            .collect()
    }

    /// The element a label is pinned to or about.
    fn target(&self, index: usize) -> Option<usize> {
        let target = match &self.layout.elements()[index].kind {
            ElementKind::Label {
                relation: Relation::Pinned(pinned),
            } => &pinned.target,
            ElementKind::Label {
                relation: Relation::About { target, .. },
            } => target,
            _ => return None,
        };
        self.layout.find(target).ok()
    }

    /// One of `a` and `b` is inside the other.
    fn nested(&self, a: usize, b: usize) -> bool {
        self.layout.is_within(a, b) || self.layout.is_within(b, a)
    }
}

/// The overlap of two sets of glyph boxes, `None` below [`MIN_OVERLAP`].
fn ink_overlap(a: &[Bounds], b: &[Bounds]) -> Option<Bounds> {
    a.iter()
        .flat_map(|a| b.iter().filter_map(|b| a.intersect(b)))
        .filter(|touch| touch.width > MIN_OVERLAP && touch.height > MIN_OVERLAP)
        .reduce(|a, b| a.union(&b))
}

fn text_over_text(checked: &Checked, found: &mut Vec<Diagnostic>) {
    let texts = checked.texts();
    let reach: Vec<Option<Bounds>> = texts
        .iter()
        .map(|(_, _, ink)| ink.iter().copied().reduce(|a, b| a.union(&b)))
        .collect();
    for (at, (first, first_text, first_ink)) in texts.iter().enumerate() {
        for (offset, (second, second_text, second_ink)) in texts[at + 1..].iter().enumerate() {
            let near = reach[at]
                .zip(reach[at + 1 + offset])
                .is_some_and(|(a, b)| a.intersect(&b).is_some());
            if !near {
                continue;
            }
            if let Some(bounds) = ink_overlap(first_ink, second_ink) {
                found.push(Diagnostic::TextOverText {
                    a: (*first_text).to_owned(),
                    a_owner: checked.owner(*first),
                    b: (*second_text).to_owned(),
                    b_owner: checked.owner(*second),
                    bounds,
                });
            }
        }
    }
}

fn label_covers(checked: &Checked, found: &mut Vec<Diagnostic>) {
    let layout = checked.layout;
    let elements = layout.elements();
    let is_label = |index: usize| matches!(elements[index].kind, ElementKind::Label { .. });
    for label in (0..elements.len()).filter(|&i| is_label(i)) {
        let Some(body) = checked.visible[label] else {
            continue;
        };
        let own = checked.solid_parts(label);
        let target = checked.target(label);
        for (index, element) in elements.iter().enumerate() {
            let Some(name) = &element.name else { continue };
            let Some(element_bounds) = checked.visible[index] else {
                continue;
            };
            // Two labels are one fact, reported from the one painted later. An element inside
            // a label is part of that label.
            let subject = if is_label(index) {
                index < label
            } else {
                !layout.ancestors(index).any(is_label)
            };
            let related = checked.nested(index, label)
                || target.is_some_and(|t| checked.nested(index, t))
                || checked
                    .target(index)
                    .is_some_and(|t| checked.nested(label, t));
            if !subject || related {
                continue;
            }
            let parts = checked.solid_parts(index);
            let common: Vec<Bounds> = parts
                .iter()
                .flat_map(|part| own.iter().filter_map(|b| b.intersect(part)))
                .collect();
            let (under, total) = (union_area(&common), union_area(&parts));
            if under < MIN_COVERED_AREA || under < MIN_COVERED * total {
                continue;
            }
            let Some(bounds) = element_bounds.intersect(&body) else {
                continue;
            };
            found.push(Diagnostic::LabelCovers {
                label: checked.name(label),
                element: name.to_string(),
                covered: under / total,
                label_on_top: label > index,
                bounds,
                element_bounds,
            });
        }
    }
}

/// The area of the union of `rects`, where they overlap counted once.
fn union_area(rects: &[Bounds]) -> f32 {
    let mut xs: Vec<f32> = rects.iter().flat_map(|r| [r.x, r.right()]).collect();
    xs.sort_by(f32::total_cmp);
    xs.dedup();
    xs.windows(2)
        .map(|strip| {
            let (left, right) = (strip[0], strip[1]);
            let mut spans: Vec<(f32, f32)> = rects
                .iter()
                .filter(|r| r.x <= left && r.right() >= right)
                .map(|r| (r.y, r.bottom()))
                .collect();
            spans.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut height = 0.;
            let mut reached = f32::NEG_INFINITY;
            for (top, bottom) in spans {
                height += (bottom - top.max(reached)).max(0.);
                reached = reached.max(bottom);
            }
            height * (right - left)
        })
        .sum()
}

/// An `about` label is as far from its target as its nearest visible part, a leader line
/// included.
fn about_labels(checked: &Checked, found: &mut Vec<Diagnostic>) {
    let layout = checked.layout;
    for (label, element) in layout.elements().iter().enumerate() {
        let ElementKind::Label {
            relation: Relation::About { target, within },
        } = &element.kind
        else {
            continue;
        };
        if checked.visible[label].is_none() {
            continue;
        }
        let shown = layout
            .find(target)
            .ok()
            .filter(|&index| layout.is_shown(index));
        let Some(index) = shown else {
            found.push(Diagnostic::LabelWithoutTarget {
                label: checked.name(label),
                target: target.clone(),
            });
            continue;
        };
        let target_box = layout.elements()[index].bounds;
        let distance = layout
            .painted_parts(label)
            .filter_map(|part| checked.visible[part])
            .map(|part| part.distance_to(&target_box))
            .fold(f32::INFINITY, f32::min)
            .round();
        if distance > *within {
            found.push(Diagnostic::LabelDrift {
                label: checked.name(label),
                target: target.clone(),
                distance,
                limit: *within,
            });
        }
    }
}

fn text_in_zones(checked: &Checked, zones: &[Zone], found: &mut Vec<Diagnostic>) {
    for (text, content, ink) in checked.texts() {
        for zone in zones {
            if let Some(bounds) = ink_overlap(&ink, &[zone.bounds]) {
                found.push(Diagnostic::TextInZone {
                    text: content.to_owned(),
                    owner: checked.owner(text),
                    zone: zone.name.clone(),
                    bounds,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tests::dm_sans;
    use crate::{Edge, Svgr, label, svgr};

    fn check_frame(frame: Svgr, zones: &[Zone]) -> Vec<Diagnostic> {
        let (options, fontdb) = dm_sans();
        let tree = frame
            .into_svg_tree(&options, &mut usvgr::Cache::default(), &fontdb)
            .unwrap();
        check(&Layout::with_ink(&tree), zones)
    }

    fn checked(frame: Svgr) -> Vec<String> {
        check_frame(frame, &[])
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    fn pill(x: f32, y: f32, text: &str) -> Svgr<'_> {
        svgr!(
            <g>
                <rect x={x} y={y} width="90" height="30" rx="15" fill="#111" />
                <text x={x + 12.} y={y + 21.} font-size="18" fill="#fff">{text}</text>
            </g>
        )
    }

    /// A wall of 1920x600 and a clock of 100x50 at 700, 150.
    fn room(over: Svgr<'_>) -> Svgr<'_> {
        svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="wall" x="0" y="0" width="1920" height="600" fill="#cba" />
                <g id="clock">
                    <rect x="700" y="150" width="100" height="50" fill="#fff" />
                </g>
                {over}
            </svg>
        )
    }

    #[test]
    fn a_label_covering_part_of_a_named_element_is_reported_with_the_share() {
        // The pill's 90x30 box from 730, 170 is over 70x30 of the clock's 100x50, and over
        // 0.2% of the wall, under the 2% floor.
        assert_eq!(
            checked(room(label("pstack", pill(730., 170., "pstack")).into())),
            ["label \"pstack\" covers 42% of \"clock\" by part boxes (x=730 y=170 w=70 h=30)"]
        );
        let pinned = label("pstack", pill(0., 0., "pstack")).pin_to("clock", Edge::Top, 8.);
        assert_eq!(checked(room(pinned.into())), Vec::<String>::new());
    }

    #[test]
    fn overlapping_parts_of_an_element_count_once() {
        // The pair's parts cover 150x100; the label is over 50x100 of it.
        let found = check_frame(
            svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                    <g id="pair">
                        <rect x="100" y="100" width="100" height="100" fill="#fff" />
                        <rect x="150" y="100" width="100" height="100" fill="#fff" />
                    </g>
                    {label("note", svgr!(<rect x="100" y="100" width="50" height="100" fill="#111" />))}
                </svg>
            ),
            &[],
        );
        let covered: Vec<f32> = found
            .iter()
            .filter_map(|d| match d {
                Diagnostic::LabelCovers { covered, .. } => Some(*covered),
                _ => None,
            })
            .collect();
        assert_eq!(covered.len(), 1, "{found:?}");
        assert!((covered[0] - 1. / 3.).abs() < 1e-4, "{found:?}");
    }

    #[test]
    fn invisible_spans_have_no_ink() {
        // "BCDEFGH" is drawn at fill-opacity 0 from about x 127 to 317: "Other" and the zone
        // are only over it.
        let (options, fontdb) = dm_sans();
        let tree = usvgr::Tree::from_str(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <text x="100" y="100" font-size="40">A<tspan fill-opacity="0">BCDEFGH</tspan></text>
                <text x="200" y="100" font-size="40">Other</text>
            </svg>"#,
            &options,
            &fontdb,
        )
        .unwrap();
        let zone = Zone {
            name: "webcam".into(),
            bounds: Bounds::new(150., 0., 40., 1080.),
        };
        assert_eq!(check(&Layout::with_ink(&tree), &[zone]), vec![]);
    }

    #[test]
    fn a_label_does_not_cover_its_own_target() {
        let centred = label("pstack", pill(0., 0., "pstack")).pin_to("clock", Edge::Center, 0.);
        assert_eq!(checked(room(centred.into())), Vec::<String>::new());
    }

    #[test]
    fn a_text_on_its_own_card_is_not_a_fact() {
        let found = checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <g id="card">
                    <rect x="100" y="100" width="400" height="200" rx="20" fill="#eee" />
                    <text x="120" y="160" font-size="40" fill="#000">"Title"</text>
                    <text x="120" y="204" font-size="40" fill="#000">"Second line"</text>
                </g>
                {label("pill", pill(1100., 100., "pill"))}
            </svg>
        ));
        assert_eq!(found, Vec::<String>::new());
    }

    #[test]
    fn labels_over_each_other_are_one_fact() {
        let found = checked(room(svgr!(
            <g>
                {label("a", pill(1200., 700., "a"))}
                {label("b", pill(1220., 705., "b"))}
            </g>
        )));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].starts_with("label \"b\" covers"), "{found:?}");
        assert!(found[0].contains("of \"a\""), "{found:?}");
    }

    #[test]
    fn a_label_under_an_element_is_reported_as_drawn_over() {
        let found = checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                {label("pstack", pill(700., 150., "pstack"))}
                <rect id="lamp" x="700" y="150" width="45" height="30" fill="#ff0" />
            </svg>
        ));
        assert_eq!(
            found,
            [
                "label \"pstack\" overlaps 100% of \"lamp\" by part boxes; \"lamp\" is drawn over it (x=700 y=150 w=45 h=30)"
            ]
        );
    }

    #[test]
    fn what_shows_through_the_gap_of_a_label_is_not_covered() {
        let badges = svgr!(
            <g>
                <rect x="100" y="700" width="90" height="30" fill="#111" />
                <rect x="400" y="700" width="90" height="30" fill="#111" />
            </g>
        );
        let found = checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="dot" x="250" y="705" width="20" height="20" fill="#f00" />
                <rect id="under" x="150" y="705" width="20" height="20" fill="#f00" />
                {label("tags", badges)}
            </svg>
        ));
        assert_eq!(
            found,
            ["label \"tags\" covers 100% of \"under\" by part boxes (x=150 y=705 w=20 h=20)"]
        );
    }

    #[test]
    fn faded_parts_and_lines_cover_nothing() {
        // A leader runs from the pill past the gatehouse to the attacker, a lamp's cord under
        // a pill; a label at 0.19 opacity over the clock.
        let found = checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="gatehouse" x="500" y="300" width="120" height="100" fill="#865" />
                <rect id="attacker" x="700" y="600" width="40" height="80" fill="#a33" />
                <g id="pendant">
                    <path d="M1200 0 L1260 100" stroke="#000" stroke-width="3" fill="none" />
                    <rect x="1240" y="100" width="40" height="30" fill="#ee5" />
                </g>
                <rect id="clock" x="700" y="150" width="100" height="50" fill="#fff" />
                {label("attacker pill", svgr!(
                    <g>
                        <rect x="300" y="150" width="200" height="40" fill="#111" />
                        <path d="M400 190 L720 600" stroke="#fff" stroke-width="2" fill="none" />
                    </g>
                )).about("attacker")}
                {label("pstack", svgr!(<rect x="1195" y="10" width="120" height="60" fill="#4f46e5" />))}
                <g opacity="0.19">{label("ghost", pill(730., 170., "ghost"))}</g>
            </svg>
        ));
        assert_eq!(found, Vec::<String>::new());
    }

    #[test]
    fn about_labels_report_their_distance_and_a_target_off_screen() {
        // "near" is 50 units above the rail, "command" 470. "joined" is far but its leader
        // reaches the rail, "faded" has a leader at 0.1 opacity and is 600 right of the rail
        // and 570 above it.
        let joined = |x: f32, y: f32, text: &'static str, leader_opacity: f32| {
            svgr!(
                <g>
                    {pill(x, y, text)}
                    <path d={format!("M{} {} L400 900", x + 45., y + 30.)} stroke="#fff" stroke-width="2" fill="none" opacity={leader_opacity} />
                </g>
            )
        };
        let found = checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="rail" x="100" y="900" width="600" height="20" fill="#333" />
                <rect id="moon" x="2000" y="100" width="50" height="50" fill="#fff" />
                {label("near", pill(300., 820., "near")).about("rail")}
                {label("command", pill(300., 400., "command")).about("rail")}
                {label("joined", joined(900., 300., "joined", 1.)).about("rail")}
                {label("faded", joined(1300., 300., "faded", 0.1)).about("rail")}
                {label("moonlit", pill(1500., 100., "moon")).about("moon")}
                {label("lost", pill(1500., 500., "lost")).about("ghost")}
            </svg>
        ));
        assert_eq!(
            found,
            [
                "label \"command\" is 470 units from its target \"rail\" (more than 96)",
                "label \"faded\" is 828 units from its target \"rail\" (more than 96)",
                "label \"moonlit\" is about \"moon\", which is not on screen",
                "label \"lost\" is about \"ghost\", which is not on screen",
            ]
        );
    }

    #[test]
    fn texts_overlap_by_their_glyphs() {
        let found = checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <text x="100" y="100" font-size="40" fill="#000">"Overlap"</text>
                <text x="130" y="110" font-size="40" fill="#000">"Other"</text>
                // Two lines of one title with tight leading: the line boxes overlap, the
                // glyphs not.
                <text x="100" y="300" font-size="80" fill="#fff">"CHAPTER"</text>
                <text x="100" y="370" font-size="80" fill="#fff">"FOUR"</text>
                <text x="100" y="500" font-size="40" fill="#000" opacity="0.19">"Ghost"</text>
                <text x="110" y="500" font-size="40" fill="#000">"Solid"</text>
            </svg>
        ));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].starts_with("text \"Overlap\" and text \"Other\" overlap by glyph boxes"),
            "{found:?}"
        );
    }

    #[test]
    fn text_in_a_zone_by_its_glyphs() {
        let found = check_frame(
            svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                    <g id="sign"><text x="1600" y="300" font-size="40" fill="#fff">"setup"</text></g>
                    // Its line box reaches into the zone, its letters stay below.
                    <text x="1600" y="420" font-size="60" fill="#fff">"xo"</text>
                </svg>
            ),
            &[Zone {
                name: "webcam".into(),
                bounds: Bounds::new(1500., 0., 420., 380.),
            }],
        );
        let zones: Vec<(&str, Option<&str>, &str)> = found
            .iter()
            .filter_map(|d| match d {
                Diagnostic::TextInZone {
                    text, owner, zone, ..
                } => Some((text.as_str(), owner.as_deref(), zone.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(zones, [("setup", Some("sign"), "webcam")], "{found:?}");
    }

    #[test]
    fn clipped_text_names_its_owner() {
        let (options, fontdb) = dm_sans();
        let frame = svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" width="200" height="100">
                <g id="card"><text x="150" y="50" font-size="40">"clipped"</text></g>
            </svg>
        );
        let tree = frame
            .into_svg_tree(&options, &mut usvgr::Cache::default(), &fontdb)
            .unwrap();
        let mut found = crate::diagnostics::inspect_tree(&tree, 200., 100.);
        name_text_owners(&Layout::from_tree(&tree), &mut found);
        assert!(
            matches!(&found[..], [Diagnostic::TextClipped { owner: Some(owner), .. }] if owner == "card"),
            "{found:?}"
        );
        assert!(
            found[0].to_string().contains("(in \"card\")"),
            "{}",
            found[0]
        );
    }
}
