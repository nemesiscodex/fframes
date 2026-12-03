//! `inspect --layout`: collisions found from the exact boxes of a frame.
//!
//! Every rule shares three choices that keep the findings precise enough to act on:
//!
//! - a painted part (text, shape, image) takes part only at an effective opacity (its groups'
//!   times its paint's) of at least 0.2 and with a visible box, and a group only through such
//!   parts; masked content does not take part, its painted area cannot be told from boxes,
//! - text is never compared with an unnamed shape, so a card's backing never collides with
//!   the card's own text,
//! - what is painted counts, not group boxes: a label over the empty part of a sparse group
//!   is not on it.
use super::resolve::{self, place};
use super::{Bounds, Element, ElementKind, Layout, LookupError, MIN_OPACITY, Relation};
use crate::diagnostics::Diagnostic;

/// A shape with a fill at least this opaque hides text painted under it.
const OPAQUE: f32 = 0.9;
/// Glyph boxes touch when their common part is wider and taller than this: text is compared
/// by its ink, so the line boxes of a title set with tight leading, or of letters set one by
/// one, may overlap.
const INK_OVERLAP: f32 = 1.;
/// Two texts with equal content this close (as a share of their height) are a shadow or an
/// outline copy.
const SHADOW_OFFSET: f32 = 0.15;
/// A label covers an element when it is over this share of the element's painted area...
const COVERED: f32 = 0.25;
/// ...and the element paints at least this area.
const MIN_COVERED_AREA: f32 = 16.;
/// A pinned label further than this from where its pin puts it has drifted.
const PIN_TOLERANCE: f32 = 2.;

/// What `inspect --layout` checks against besides the frame.
#[derive(Debug, Clone, Default)]
pub struct LayoutRules {
    pub zones: Vec<Zone>,
}

/// A rectangle text has to stay out of.
#[derive(Debug, Clone, PartialEq)]
pub struct Zone {
    pub name: String,
    pub bounds: Bounds,
    pub units: ZoneUnits,
}

/// What the [`Zone::bounds`] are measured in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ZoneUnits {
    /// The units of the root `viewBox`, the ones the markup is written in.
    ViewBox,
    /// Pixels of a `width` x `height` picture stretched over the canvas: an app's interface
    /// drawn over the whole video, whatever its `viewBox`.
    Picture { width: f32, height: f32 },
}

impl Zone {
    /// A zone in `viewBox` units.
    pub fn new(name: impl Into<String>, bounds: Bounds) -> Self {
        Self {
            name: name.into(),
            bounds,
            units: ZoneUnits::ViewBox,
        }
    }

    /// The interface `YouTube` Shorts and X draw over a 1080x1920 video: the top bar, the
    /// caption and the buttons on the right.
    pub fn shorts() -> Vec<Zone> {
        [
            ("shorts top", Bounds::new(0., 0., 1080., 220.)),
            ("shorts bottom", Bounds::new(0., 1345., 1080., 575.)),
            ("shorts buttons", Bounds::new(940., 900., 140., 1020.)),
        ]
        .into_iter()
        .map(|(name, bounds)| Zone {
            name: name.to_owned(),
            bounds,
            units: ZoneUnits::Picture {
                width: 1080.,
                height: 1920.,
            },
        })
        .collect()
    }

    /// The zone in the `viewBox` units of a frame whose canvas is `canvas`.
    pub fn on(&self, canvas: Bounds) -> Bounds {
        match self.units {
            ZoneUnits::ViewBox => self.bounds,
            ZoneUnits::Picture { width, height } => {
                let (sx, sy) = (canvas.width / width, canvas.height / height);
                Bounds::new(
                    canvas.x + self.bounds.x * sx,
                    canvas.y + self.bounds.y * sy,
                    self.bounds.width * sx,
                    self.bounds.height * sy,
                )
            }
        }
    }
}

type Rule = fn(&Checked, &mut Vec<Diagnostic>);

const RULES: [Rule; 5] = [
    text_over_text,
    label_covers,
    label_drift,
    label_without_target,
    text_in_zone,
];

/// Layout problems of one frame, see the module documentation.
pub fn check(layout: &Layout, rules: &LayoutRules) -> Vec<Diagnostic> {
    let checked = Checked {
        layout,
        rules,
        visible: checked_boxes(layout),
    };
    let mut found = Vec::new();
    for rule in RULES {
        rule(&checked, &mut found);
    }
    found
}

/// The visible box of every element as the rules see it, `None` for one that takes no part,
/// see the module documentation. A group or label takes part through its painted parts
/// alone: a wrapper at full opacity whose parts all fade out is not seen.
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

/// The box of the keep-clear zone `index` left on the canvas and inside its clip paths,
/// `None` when it is not a zone. Its paint does not matter: a webcam corner may be an
/// invisible rectangle.
pub(super) fn zone_box(layout: &Layout, index: usize) -> Option<Bounds> {
    let element = &layout.elements()[index];
    if element.kind != ElementKind::Zone {
        return None;
    }
    let on_canvas = element.bounds.intersect(&layout.canvas())?;
    match element.clip {
        Some(clip) => on_canvas.intersect(&clip),
        None => Some(on_canvas),
    }
}

/// Names the nearest named element around the text of `TextClipped` and `TextOffCanvas`.
#[cfg(not(target_arch = "wasm32"))]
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
    rules: &'l LayoutRules,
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
        let owner = self.layout.elements()[index].owner?;
        Some(self.name(owner))
    }

    fn visible(&self, index: usize) -> Option<Bounds> {
        self.visible[index]
    }

    fn texts(&self) -> impl Iterator<Item = (usize, &str, Bounds)> + '_ {
        self.layout
            .elements()
            .iter()
            .enumerate()
            .filter_map(|(index, element)| match &element.kind {
                ElementKind::Text { content } => {
                    Some((index, content.as_str(), self.visible(index)?))
                }
                _ => None,
            })
    }

    /// The glyph boxes of a text left on the canvas and inside its clip paths, empty when it
    /// takes no part.
    fn ink(&self, text: usize) -> Vec<Bounds> {
        let element = &self.layout.elements()[text];
        let canvas = self.layout.canvas();
        let area = match element.clip {
            Some(clip) => clip.intersect(&canvas),
            None => Some(canvas),
        };
        let Some(area) = area.filter(|_| self.visible(text).is_some()) else {
            return Vec::new();
        };
        element
            .ink
            .iter()
            .filter_map(|glyph| glyph.intersect(&area))
            .collect()
    }

    fn labels(&self) -> impl Iterator<Item = (usize, &Relation, Bounds)> + '_ {
        self.layout
            .elements()
            .iter()
            .enumerate()
            .filter_map(|(index, element)| match &element.kind {
                ElementKind::Label { relation } => Some((index, relation, self.visible(index)?)),
                _ => None,
            })
    }

    /// The visible boxes of the painted parts of `root` that take part, without the labels
    /// drawn inside it.
    fn parts(&self, root: usize) -> impl Iterator<Item = (usize, Bounds)> + '_ {
        self.layout
            .painted_parts(root)
            .filter_map(|part| Some((part, self.visible(part)?)))
    }

    /// [`Checked::parts`] whose box is what they paint: text, images and filled shapes. A
    /// line (a leader, a lamp cord) paints a thin stroke across its box, so it neither
    /// covers nor is covered.
    fn leaves(&self, root: usize) -> impl Iterator<Item = (usize, Bounds)> + '_ {
        let elements = self.layout.elements();
        self.parts(root)
            .filter(|&(part, _)| match elements[part].kind {
                ElementKind::Shape { .. } => elements[part].fill_opacity >= MIN_OPACITY,
                _ => true,
            })
    }

    /// The opaque fills that take part, in paint order: what they are over is hidden.
    fn occluders(&self) -> Vec<(usize, Bounds)> {
        self.layout
            .elements()
            .iter()
            .enumerate()
            .filter(|(_, e)| e.is_painted() && e.fill_opacity >= OPAQUE)
            .filter_map(|(index, _)| Some((index, self.visible(index)?)))
            .collect()
    }

    /// The share of the painted area of `leaves` under the painted leaves `by`, `None` below
    /// the minimum area.
    fn covered(leaves: &[Bounds], by: &[Bounds]) -> Option<f32> {
        let total: f32 = leaves.iter().map(Bounds::area).sum();
        let under: f32 = leaves
            .iter()
            .map(|leaf| {
                let parts: Vec<Bounds> = by.iter().filter_map(|b| b.intersect(leaf)).collect();
                union_area(&parts)
            })
            .sum();
        (total >= MIN_COVERED_AREA).then_some(under / total)
    }

    fn target(&self, relation: &Relation) -> Option<usize> {
        let target = match relation {
            Relation::Free => return None,
            Relation::Pinned(pinned) => &pinned.target,
            Relation::About { target, .. } => target,
        };
        self.layout.find(target).ok()
    }

    /// Inside a label other than `index` itself.
    fn in_other_label(&self, index: usize) -> bool {
        self.layout.ancestors(index).any(|ancestor| {
            matches!(
                self.layout.elements()[ancestor].kind,
                ElementKind::Label { .. }
            )
        })
    }
}

fn text_over_text(checked: &Checked, found: &mut Vec<Diagnostic>) {
    let elements = checked.layout.elements();
    let mut texts: Vec<(usize, &str, Bounds, Vec<Bounds>)> = checked
        .texts()
        .filter_map(|(index, content, _)| {
            let glyphs = checked.ink(index);
            let ink = glyphs.iter().copied().reduce(|a, b| a.union(&b))?;
            Some((index, content, ink, glyphs))
        })
        .collect();
    texts.sort_by(|a, b| a.2.left().total_cmp(&b.2.left()));
    let occluders = checked.occluders();

    for (at, (first, first_text, first_ink, first_glyphs)) in texts.iter().enumerate() {
        let (first, first_text) = (*first, *first_text);
        for (second, second_text, second_ink, second_glyphs) in &texts[at + 1..] {
            let (second, second_text) = (*second, *second_text);
            if second_ink.left() >= first_ink.right() {
                break;
            }
            if first_ink.intersect(second_ink).is_none() {
                continue;
            }
            let Some(overlap) = first_glyphs
                .iter()
                .flat_map(|a| second_glyphs.iter().filter_map(|b| a.intersect(b)))
                .filter(|touch| touch.width > INK_OVERLAP && touch.height > INK_OVERLAP)
                .reduce(|a, b| a.union(&b))
            else {
                continue;
            };
            let first_box = elements[first].bounds;
            let second_box = elements[second].bounds;
            let tolerance = SHADOW_OFFSET * first_box.height.max(second_box.height);
            if first_text == second_text
                && (first_box.x - second_box.x).abs() <= tolerance
                && (first_box.y - second_box.y).abs() <= tolerance
            {
                continue;
            }
            let (lower, upper) = (first.min(second), first.max(second));
            let hidden = occluders
                .iter()
                .any(|&(index, bounds)| lower < index && bounds.contains(&overlap));
            if hidden {
                continue;
            }
            let content = |index: usize| match &elements[index].kind {
                ElementKind::Text { content } => content.clone(),
                _ => String::new(),
            };
            found.push(Diagnostic::TextOverText {
                a: content(lower),
                a_owner: checked.owner(lower),
                b: content(upper),
                b_owner: checked.owner(upper),
                bounds: overlap,
            });
        }
    }
}

fn label_covers(checked: &Checked, found: &mut Vec<Diagnostic>) {
    let layout = checked.layout;
    let elements = layout.elements();
    let labels: Vec<(usize, &Relation, Bounds)> = checked.labels().collect();
    if labels.is_empty() {
        return;
    }
    // The opaque fills painted over each part, whole: the part is already hidden unless the
    // fill is the label's own. A box approximation: a round fill hides like its box.
    let occluders = checked.occluders();
    let mut hidden_by: Vec<Vec<usize>> = vec![Vec::new(); elements.len()];
    for (part, part_box) in (0..elements.len()).filter_map(|i| Some((i, checked.visible(i)?))) {
        if elements[part].is_painted() {
            let after = occluders.partition_point(|&(index, _)| index <= part);
            hidden_by[part] = occluders[after..]
                .iter()
                .filter(|(_, bounds)| bounds.contains(&part_box))
                .map(|&(index, _)| index)
                .collect();
        }
    }

    for &(label, relation, body) in &labels {
        let own: Vec<Bounds> = checked.leaves(label).map(|(_, b)| b).collect();
        let target = checked.target(relation);
        let related = |index: usize| {
            layout.is_within(index, label)
                || layout.is_within(label, index)
                || target.is_some_and(|t| layout.is_within(index, t) || layout.is_within(t, index))
        };

        for (index, element) in elements.iter().enumerate() {
            let Some(name) = &element.name else { continue };
            let subject = match element.kind {
                ElementKind::Zone => false,
                // Two labels are one finding, reported from the one painted later.
                ElementKind::Label { .. } => index < label,
                _ => !checked.in_other_label(index),
            };
            if !subject || related(index) || checked.visible(index).is_none() {
                continue;
            }
            let other_target = match &element.kind {
                ElementKind::Label { relation } => checked.target(relation),
                _ => None,
            };
            if other_target
                .is_some_and(|t| layout.is_within(label, t) || layout.is_within(t, label))
            {
                continue;
            }

            let leaves: Vec<Bounds> = checked
                .leaves(index)
                .filter(|&(part, _)| {
                    !hidden_by[part]
                        .iter()
                        .any(|&occluder| !layout.is_within(occluder, label))
                })
                .map(|(_, b)| b)
                .collect();
            let area = |leaves: &[Bounds]| leaves.iter().map(Bounds::area).sum::<f32>();
            let covered = match element.kind {
                ElementKind::Label { .. } if area(&own) < area(&leaves) => {
                    Checked::covered(&own, &leaves)
                }
                _ => Checked::covered(&leaves, &own),
            };
            let Some(covered) = covered.filter(|&covered| covered >= COVERED) else {
                continue;
            };
            let Some(element_bounds) = checked.visible(index) else {
                continue;
            };
            let Some(bounds) = element_bounds.intersect(&body) else {
                continue;
            };
            found.push(Diagnostic::LabelCovers {
                label: checked.name(label),
                element: name.to_string(),
                covered,
                label_on_top: label > index,
                bounds,
                element_bounds,
            });
        }
    }
}

/// The area of the union of `rects`, where they overlap counted once.
fn union_area(rects: &[Bounds]) -> f32 {
    let mut xs: Vec<f32> = rects.iter().flat_map(|r| [r.left(), r.right()]).collect();
    xs.sort_by(f32::total_cmp);
    xs.dedup();
    xs.windows(2)
        .map(|strip| {
            let (left, right) = (strip[0], strip[1]);
            let mut spans: Vec<(f32, f32)> = rects
                .iter()
                .filter(|r| r.left() <= left && r.right() >= right)
                .map(|r| (r.top(), r.bottom()))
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

fn label_drift(checked: &Checked, found: &mut Vec<Diagnostic>) {
    let layout = checked.layout;
    for (label, relation, _) in checked.labels() {
        let Some(target) = checked
            .target(relation)
            .filter(|&target| resolve::is_shown(layout, target))
        else {
            continue;
        };
        let body = layout.elements()[label].bounds;
        let target_box = layout.elements()[target].bounds;
        let (distance, limit, target_name) = match relation {
            Relation::Pinned(pinned) => {
                let wanted = place(body.width, body.height, target_box, pinned);
                let distance = (wanted.x - body.x).hypot(wanted.y - body.y);
                (distance, PIN_TOLERANCE, &pinned.target)
            }
            // From the nearest visible part, a leader line included: a pill placed away on
            // purpose and joined to its target by a leader is on target.
            Relation::About { target, within } => {
                let distance = checked
                    .parts(label)
                    .map(|(_, part)| part.distance_to(&target_box))
                    .fold(f32::INFINITY, f32::min);
                (distance, *within, target)
            }
            Relation::Free => continue,
        };
        let distance = distance.round();
        if distance > limit {
            found.push(Diagnostic::LabelDrift {
                label: checked.name(label),
                target: target_name.clone(),
                distance,
                limit,
            });
        }
    }
}

fn label_without_target(checked: &Checked, found: &mut Vec<Diagnostic>) {
    for (label, relation, _) in checked.labels() {
        let Relation::About { target, .. } = relation else {
            continue;
        };
        let (label, target) = (checked.name(label), target.clone());
        match checked.layout.find(&target) {
            Err(LookupError::Missing) => {
                found.push(Diagnostic::AboutTargetMissing { label, target });
            }
            Ok(index) if resolve::is_shown(checked.layout, index) => {}
            _ => found.push(Diagnostic::LabelWithoutTarget { label, target }),
        }
    }
}

/// The texts of one zone and one named owner, one finding: a sign set letter by letter. A
/// text without an owner is its own (`owner` is then `Err` of the text).
struct InZone<'c> {
    zone: usize,
    owner: Result<usize, usize>,
    texts: Vec<&'c str>,
    bounds: Bounds,
}

fn text_in_zone(checked: &Checked, found: &mut Vec<Diagnostic>) {
    let layout = checked.layout;
    let drawn = (0..layout.elements().len())
        .filter_map(|index| Some((Some(index), checked.name(index), zone_box(layout, index)?)));
    let given = checked
        .rules
        .zones
        .iter()
        .map(|zone| (None, zone.name.clone(), zone.on(layout.canvas())));
    let zones: Vec<(Option<usize>, String, Bounds)> = drawn.chain(given).collect();

    let mut in_zones: Vec<InZone> = Vec::new();
    for (text, content, _) in checked.texts() {
        let glyphs = checked.ink(text);
        for (zone, (element, _, zone_box)) in zones.iter().enumerate() {
            if element.is_some_and(|element| layout.is_within(text, element)) {
                continue;
            }
            let Some(overlap) = glyphs
                .iter()
                .filter_map(|glyph| glyph.intersect(zone_box))
                .filter(|part| part.width > INK_OVERLAP && part.height > INK_OVERLAP)
                .reduce(|a, b| a.union(&b))
            else {
                continue;
            };
            let owner = layout.elements()[text].owner.ok_or(text);
            match in_zones
                .iter_mut()
                .find(|found| found.zone == zone && found.owner == owner && owner.is_ok())
            {
                Some(found) => {
                    found.texts.push(content);
                    found.bounds = found.bounds.union(&overlap);
                }
                None => in_zones.push(InZone {
                    zone,
                    owner,
                    texts: vec![content],
                    bounds: overlap,
                }),
            }
        }
    }
    for in_zone in in_zones {
        let letters = in_zone.texts.iter().all(|text| text.chars().count() == 1);
        found.push(Diagnostic::TextInZone {
            text: in_zone.texts.join(if letters { "" } else { " " }),
            owner: in_zone.owner.ok().map(|owner| checked.name(owner)),
            zone: zones[in_zone.zone].1.clone(),
            bounds: in_zone.bounds,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tests::dm_sans;
    use crate::{Edge, Svgr, keep_clear, label, svgr};

    fn check_frame(frame: Svgr, rules: &LayoutRules) -> Vec<Diagnostic> {
        let (options, fontdb) = dm_sans();
        let tree = frame
            .into_svg_tree(&options, &mut usvgr::Cache::default(), &fontdb)
            .unwrap();
        check(&Layout::from_tree(&tree), rules)
    }

    fn checked(frame: Svgr) -> Vec<Diagnostic> {
        check_frame(frame, &LayoutRules::default())
    }

    fn pill(x: f32, y: f32, text: &str) -> Svgr<'_> {
        svgr!(
            <g>
                <rect x={x} y={y} width="90" height="30" rx="15" fill="#111" />
                <text x={x + 12.} y={y + 21.} font-size="18" fill="#fff">{text}</text>
            </g>
        )
    }

    fn room(over: Svgr<'_>) -> Svgr<'_> {
        svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="wall" x="0" y="0" width="1920" height="600" fill="#cba" />
                <g id="clock">
                    <circle cx="742" cy="180" r="25" fill="#fff" />
                    <text x="730" y="186" font-size="12" fill="#000">"12"</text>
                </g>
                {over}
            </svg>
        )
    }

    #[test]
    fn card_holding_its_own_text_is_quiet() {
        let found = checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect x="0" y="0" width="1920" height="1080" fill="#fff" />
                <g id="card">
                    <rect x="100" y="100" width="400" height="200" rx="20" fill="#eee" />
                    <text x="120" y="160" font-size="40" fill="#000">"Title"</text>
                    <text x="120" y="204" font-size="40" fill="#000">"Second line"</text>
                </g>
                <rect x="600" y="100" width="400" height="200" fill="#ddd" />
                <text x="620" y="160" font-size="40" fill="#000">"Unnamed card"</text>
                {label("pill", pill(1100., 100., "pill"))}
            </svg>
        ));
        assert_eq!(found, vec![]);
    }

    #[test]
    fn a_label_over_a_small_named_element_is_reported_over_a_backdrop_not() {
        let found = checked(room(label("pstack", pill(730., 170., "pstack")).into()));
        assert_eq!(found.len(), 1, "{found:?}");
        let Diagnostic::LabelCovers {
            label: name,
            element,
            covered,
            label_on_top,
            ..
        } = &found[0]
        else {
            panic!("{found:?}");
        };
        assert_eq!((name.as_str(), element.as_str()), ("pstack", "clock"));
        assert!(*covered > 0.25 && *covered < 0.75, "{covered}");
        assert!(label_on_top);
        assert!(found[0].to_string().contains("covers"), "{}", found[0]);

        let pinned = room(
            label("pstack", pill(0., 0., "pstack"))
                .pin_to("clock", Edge::Top, 8.)
                .into(),
        );
        assert_eq!(checked(pinned), vec![]);
    }

    #[test]
    fn labels_overlapping_each_other_are_one_finding() {
        let found = checked(room(svgr!(
            <g>
                {label("a", pill(1200., 700., "a"))}
                {label("b", pill(1220., 705., "b"))}
            </g>
        )));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            matches!(&found[0], Diagnostic::LabelCovers { label, element, .. } if label == "b" && element == "a"),
            "{found:?}"
        );
    }

    #[test]
    fn overlapping_texts_are_reported_unless_shadowed_or_hidden() {
        let found = checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <text x="100" y="100" font-size="40" fill="#000">"Overlap"</text>
                <text x="130" y="110" font-size="40" fill="#000">"Other"</text>

                <text x="502" y="102" font-size="40" fill="#000">"Shadow"</text>
                <text x="500" y="100" font-size="40" fill="#fff">"Shadow"</text>

                <text x="900" y="100" font-size="40" fill="#000">"Under"</text>
                <rect x="880" y="40" width="300" height="100" fill="#fff" />
                <text x="910" y="104" font-size="40" fill="#000">"On top"</text>

                <text x="100" y="300" font-size="40" fill="#000">"First line of"</text>
                <text x="100" y="344" font-size="40" fill="#000">"a paragraph"</text>

                <text x="100" y="500" font-size="40" fill="#000" opacity="0.19">"Ghost"</text>
                <text x="110" y="500" font-size="40" fill="#000">"Solid"</text>
            </svg>
        ));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            matches!(&found[0], Diagnostic::TextOverText { a, b, .. } if a == "Overlap" && b == "Other"),
            "{found:?}"
        );
    }

    fn overlapping_texts_around(shape: Svgr<'_>, after_both: bool) -> Vec<Diagnostic> {
        let (between, after) = if after_both {
            (Svgr::empty(), shape)
        } else {
            (shape, Svgr::empty())
        };
        checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <text x="900" y="100" font-size="40" fill="#000">"Under"</text>
                {between}
                <text x="910" y="104" font-size="40" fill="#000">"On top"</text>
                {after}
            </svg>
        ))
    }

    #[test]
    fn a_faint_fill_with_an_opaque_outline_does_not_hide_text() {
        let found = overlapping_texts_around(
            svgr!(<rect x="880" y="40" width="300" height="100" fill="#fff" fill-opacity="0.1" stroke="#000" stroke-width="4" />),
            false,
        );
        assert!(
            matches!(&found[..], [Diagnostic::TextOverText { a, b, .. }] if a == "Under" && b == "On top"),
            "{found:?}"
        );
    }

    #[test]
    fn an_opaque_fill_painted_over_both_texts_hides_their_overlap() {
        let cover = || svgr!(<rect x="880" y="40" width="300" height="100" fill="#fff" />);
        assert_eq!(overlapping_texts_around(cover(), true), vec![]);
        assert_eq!(overlapping_texts_around(cover(), false), vec![]);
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
        assert!(
            matches!(&found[..], [Diagnostic::LabelCovers { label, element, covered, .. }]
                if label == "tags" && element == "under" && (*covered - 1.).abs() < 1e-3),
            "{found:?}"
        );
    }

    #[test]
    fn shorts_zones_cover_the_same_part_of_any_view_box() {
        // Half the units of the 1080x1920 picture: the top bar ends at y 110, the caption
        // starts at y 672.5.
        let found = check_frame(
            svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 540 960" width="1080" height="1920">
                    <text x="20" y="60" font-size="30" fill="#000">"Top"</text>
                    <text x="20" y="180" font-size="30" fill="#000">"Below the bar"</text>
                    <text x="20" y="800" font-size="30" fill="#000">"Caption"</text>
                </svg>
            ),
            &LayoutRules {
                zones: Zone::shorts(),
            },
        );
        let zones: Vec<(&str, &str)> = found
            .iter()
            .filter_map(|d| match d {
                Diagnostic::TextInZone { text, zone, .. } => Some((text.as_str(), zone.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            zones,
            [("Top", "shorts top"), ("Caption", "shorts bottom")],
            "{found:?}"
        );
    }

    #[test]
    fn a_faded_label_is_ignored() {
        let faded =
            room(svgr!(<g opacity="0.19">{label("pstack", pill(730., 170., "pstack"))}</g>));
        assert_eq!(checked(faded), vec![]);
    }

    #[test]
    fn a_label_faded_through_its_parts_takes_no_part() {
        // The Railway rail fading out: the wrapper stays at 1, the box is at 0.088 and the
        // words at 0.
        let rail = svgr!(
            <g>
                <g opacity="0.088">
                    <rect x="700" y="150" width="400" height="120" fill="#111" />
                </g>
                <text x="720" y="200" font-size="30" fill="#fff" opacity="0">"now holds"</text>
            </g>
        );
        let (options, fontdb) = dm_sans();
        let tree = room(svgr!(
            <g>
                {label("rail", rail)}
                {label("pill", pill(1000., 160., "pill"))}
            </g>
        ))
        .into_svg_tree(&options, &mut usvgr::Cache::default(), &fontdb)
        .unwrap();
        let layout = Layout::from_tree(&tree);
        let rules = LayoutRules::default();
        let found = check(&layout, &rules);
        assert_eq!(found, vec![], "{found:?}");
        let drawn: Vec<_> = crate::layout::marks(&layout, &rules, &found)
            .into_iter()
            .filter_map(|mark| mark.tag)
            .collect();
        assert_eq!(
            drawn,
            ["pill"],
            "the overlay draws no box for the faded rail"
        );
    }

    #[test]
    fn lines_cover_nothing_and_are_not_covered() {
        // Railway: the pill stands clear of the gatehouse, its leader runs down past it to
        // the attacker. pstack: a lamp's cord runs diagonally under a pill, its shade does not.
        let found = checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="gatehouse" x="500" y="300" width="120" height="100" fill="#865" />
                <rect id="attacker" x="700" y="600" width="40" height="80" fill="#a33" />
                <g id="pendant">
                    <path d="M1200 0 L1260 100" stroke="#000" stroke-width="3" fill="none" />
                    <rect x="1240" y="100" width="40" height="30" fill="#ee5" />
                </g>
                {label("attacker pill", svgr!(
                    <g>
                        <rect x="300" y="150" width="200" height="40" fill="#111" />
                        <path d="M400 190 L720 600" stroke="#fff" stroke-width="2" fill="none" />
                    </g>
                )).about("attacker")}
                {label("pstack", svgr!(<rect x="1195" y="10" width="120" height="60" fill="#4f46e5" />))}
            </svg>
        ));
        assert_eq!(found, vec![], "{found:?}");
    }

    #[test]
    fn what_nearer_scenery_already_hides_is_not_covered() {
        // Railway: the gatehouse stands behind the hut; a pill over the hut is over the part
        // of the gatehouse no one sees. The tower's top shows above the hut and is covered.
        let found = checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="gatehouse" x="500" y="300" width="120" height="100" fill="#865" />
                <g id="tower">
                    <rect x="800" y="200" width="60" height="60" fill="#865" />
                    <rect x="800" y="300" width="60" height="100" fill="#865" />
                </g>
                <rect id="hut" x="400" y="280" width="800" height="400" fill="#543" />
                {label("each build job", svgr!(
                    <g>
                        <rect x="490" y="200" width="380" height="210" fill="#111" />
                    </g>
                ))}
            </svg>
        ));
        let covered: Vec<&str> = found
            .iter()
            .filter_map(|d| match d {
                Diagnostic::LabelCovers { element, .. } => Some(element.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(covered, ["tower"], "{found:?}");
    }

    #[test]
    fn a_leader_joins_an_about_label_to_its_target() {
        // pstack: pills placed high on purpose, a thin leader down to the cook they name.
        let joined = |x: f32, y: f32, text: &'static str, leader_opacity: f32| {
            svgr!(
                <g>
                    {pill(x, y, text)}
                    <path d={format!("M{} {} L1000 700", x + 45., y + 30.)} stroke="#fff" stroke-width="2" fill="none" opacity={leader_opacity} />
                </g>
            )
        };
        let found = checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="cook" x="1000" y="700" width="100" height="200" fill="#ccc" />
                {label("joined", joined(700., 300., "joined", 1.)).about("cook")}
                {label("faded", joined(400., 100., "faded", 0.1)).about("cook")}
                {label("alone", pill(1300., 300., "alone")).about("cook")}
            </svg>
        ));
        let drifted: Vec<&str> = found
            .iter()
            .filter_map(|d| match d {
                Diagnostic::LabelDrift { label, .. } => Some(label.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(drifted, ["faded", "alone"], "{found:?}");
    }

    #[test]
    fn about_labels_report_drift_and_a_missing_target() {
        let found = checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="rail" x="100" y="900" width="600" height="20" fill="#333" />
                <rect id="moon" x="2000" y="100" width="50" height="50" fill="#fff" />
                {label("near", pill(300., 820., "near")).about("rail")}
                {label("command", pill(300., 400., "command")).about("rail")}
                {label("moonlit", pill(1500., 100., "moon")).about("moon")}
                {label("lost", pill(1500., 300., "lost")).about("ghost")}
            </svg>
        ));
        assert_eq!(found.len(), 3, "{found:?}");
        assert!(found.iter().any(|d| matches!(d, Diagnostic::LabelDrift { label, target, distance, limit }
            if label == "command" && target == "rail" && (*distance - 470.).abs() < 1. && *limit == 96.)), "{found:?}");
        assert!(
            found.contains(&Diagnostic::LabelWithoutTarget {
                label: "moonlit".into(),
                target: "moon".into()
            }),
            "{found:?}"
        );
    }

    #[test]
    fn messages_say_what_is_wrong_in_the_units_of_their_limit() {
        // pstack: "96 units ... (more than 96)". Railway: the webcam corner is an invisible
        // rectangle.
        let found = checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="rail" x="100" y="900" width="600" height="20" fill="#333" />
                {label("just over", pill(100., 773.7, "over")).about("rail")}
                {label("further", pill(400., 773.4, "further")).about("rail")}
                {label("lost", pill(1500., 300., "lost")).about("ghost")}
                {keep_clear("webcam", svgr!(<rect x="1500" y="600" width="420" height="300" fill="#000" opacity="0" />))}
                <text x="1600" y="700" font-size="40" fill="#fff">"Under cam"</text>
            </svg>
        ));
        let messages: Vec<String> = found.iter().map(ToString::to_string).collect();
        assert_eq!(
            messages,
            [
                "label \"further\" is 97 units from its target \"rail\" (more than 96)",
                "label \"lost\" is about \"ghost\", but no element has id \"ghost\" in this frame",
                "text \"Under cam\" is in the keep-clear zone \"webcam\" (x=1603 y=671 w=202 h=29)",
            ],
            "{found:?}"
        );
    }

    #[test]
    fn text_in_keep_clear_zones() {
        let frame = || {
            svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1080 1920" width="1080" height="1920">
                    <text x="100" y="100" font-size="40" fill="#000">"Top"</text>
                    <text x="100" y="800" font-size="40" fill="#000">"Middle"</text>
                    {keep_clear("webcam", svgr!(
                        <g>
                            <rect x="600" y="600" width="300" height="200" fill="#333" />
                            <text x="620" y="780" font-size="24" fill="#fff">"Julio"</text>
                        </g>
                    ))}
                    <text x="640" y="700" font-size="40" fill="#000">"Under cam"</text>
                </svg>
            )
        };
        let found = check_frame(
            frame(),
            &LayoutRules {
                zones: Zone::shorts(),
            },
        );
        let zones: Vec<(&str, &str)> = found
            .iter()
            .filter_map(|d| match d {
                Diagnostic::TextInZone { text, zone, .. } => Some((text.as_str(), zone.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            zones,
            [("Top", "shorts top"), ("Under cam", "webcam")],
            "{found:?}"
        );
    }

    /// The advance of `text` at `size`: where the next letter starts.
    fn advance(text: &str, size: f32) -> f32 {
        if text.is_empty() {
            return 0.;
        }
        let (options, fontdb) = dm_sans();
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="800" height="200"><text id="t" x="0" y="100" font-size="{size}">{text}</text></svg>"#
        );
        let tree = usvgr::Tree::from_str(&svg, &options, &fontdb).unwrap();
        Layout::from_tree(&tree).get("t").unwrap().bounds.width
    }

    /// Railway's hand-painted board: every letter its own `<text>` at its advance, turned 5
    /// degrees one way or the other.
    fn painted_letters(word: &'static str, x: f32, baseline: f32) -> Svgr<'static> {
        let size = 28.;
        let letters: Vec<Svgr> = word
            .char_indices()
            .map(|(at, letter)| {
                let left = advance(&word[..at], size);
                let right = advance(&word[..at + letter.len_utf8()], size);
                let mid = x + f32::midpoint(left, right);
                let turn = if at % 2 == 0 { 5. } else { -5. };
                let transform = format!("rotate({turn} {mid} {})", baseline - 9.);
                svgr!(
                    <text x={mid} y={baseline} text-anchor="middle" font-size={size} fill="#efe3c4" transform={transform}>{letter.to_string()}</text>
                )
            })
            .collect();
        svgr!(<g id="sign">{letters}</g>)
    }

    #[test]
    fn texts_overlap_by_their_glyphs_not_their_line_boxes() {
        let found = checked(svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                // A chapter card: two lines of one title with tight leading.
                <text x="100" y="200" font-size="80" fill="#fff">"CHAPTER"</text>
                <text x="100" y="270" font-size="80" fill="#fff">"FOUR"</text>
                {painted_letters("setup", 800., 200.)}
                // Descenders on the caps of the next line.
                <text x="100" y="500" font-size="80" fill="#fff">"gypsy"</text>
                <text x="100" y="550" font-size="80" fill="#fff">"THAT"</text>
            </svg>
        ));
        let pairs: Vec<(&str, &str)> = found
            .iter()
            .filter_map(|d| match d {
                Diagnostic::TextOverText { a, b, .. } => Some((a.as_str(), b.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(pairs, [("gypsy", "THAT")], "{found:?}");
    }

    #[test]
    fn text_is_in_a_zone_by_its_glyphs_once_per_owner() {
        let found = check_frame(
            svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                    {painted_letters("setup", 1600., 300.)}
                    // Its line box reaches into the zone, its letters stay below.
                    <text x="1600" y="420" font-size="60" fill="#fff">"xo"</text>
                </svg>
            ),
            &LayoutRules {
                zones: vec![Zone::new("webcam", Bounds::new(1500., 0., 420., 380.))],
            },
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
