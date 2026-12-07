//! Draws the marks of `frame --overlaps` over a rendered frame, see [`super::overlap_marks`].
use std::fmt::Write as _;

use super::element_labels::{Pen, draw_over, escape_xml};
use super::overlap_marks::{Mark, MarkKind, Marks};
use super::{FFramesRendererResult, RgbaFrame};
use crate::bounds::Bounds;

#[derive(Clone, Copy)]
struct Colour(&'static str, &'static str); // (paint, ink on paint)

const GREEN: Colour = Colour("#22c55e", "#052e16");
const RED: Colour = Colour("#ef4444", "#ffffff");
const BLUE: Colour = Colour("#3b82f6", "#ffffff");
const AMBER: Colour = Colour("#f59e0b", "#1c1917");

const LEGEND: [(Colour, &str); 4] = [
    (GREEN, "checked, no fact"),
    (RED, "named in a fact"),
    (BLUE, "target"),
    (AMBER, "zone"),
];

#[derive(Clone, Copy)]
enum Paint {
    Outline,
    Dashed,
    /// Filled at this opacity.
    Fill(f32),
}

fn style(kind: MarkKind) -> (Colour, Paint) {
    match kind {
        MarkKind::Zone => (AMBER, Paint::Fill(0.3)),
        MarkKind::Overlap => (RED, Paint::Fill(0.45)),
        MarkKind::Target => (BLUE, Paint::Dashed),
        MarkKind::Link { .. } => (BLUE, Paint::Outline),
        MarkKind::Clear => (GREEN, Paint::Outline),
        MarkKind::Named => (RED, Paint::Outline),
    }
}

/// Which tags get a place first: facts, then what they point at. The name of a checked
/// element no fact names is left out when it finds no clear place.
fn priority(kind: MarkKind) -> u8 {
    match kind {
        MarkKind::Named => 0,
        MarkKind::Overlap => 1,
        MarkKind::Target => 2,
        MarkKind::Zone => 3,
        MarkKind::Link { .. } | MarkKind::Clear => 4,
    }
}

/// Sizes in pixels of the output.
const FONT: f32 = 14.;
const SMALL_FONT: f32 = 11.;
const LINE: f32 = 2.5;
const GAP: f32 = 4.;
/// The average advance of a character as a share of the font size, to size tags.
const CHAR_WIDTH: f32 = 0.55;
/// How many tag sizes away from its box a tag may move to find a clear place.
const RINGS: u8 = 4;

/// Draws `marks` over `frame`, a render of a frame whose `viewBox` is `canvas`, and a legend
/// strip at the bottom.
pub(crate) fn draw_marks(
    frame: &RgbaFrame,
    canvas: Bounds,
    marks: &Marks,
    fontdb: &usvgr::fontdb::Database,
    font_family: &str,
) -> FFramesRendererResult<RgbaFrame> {
    draw_over(frame, canvas, fontdb, font_family, |pen| {
        let mut svg = String::with_capacity(marks.marks.len() * 192 + 1024);
        for mark in &marks.marks {
            shape(&mut svg, mark, pen);
        }
        let legend = legend(&mut svg, canvas, pen);
        for tag in tags(marks, canvas, legend, pen.unit) {
            let b = tag.bounds;
            let _ = write!(
                svg,
                r#"<rect x="{}" y="{}" width="{}" height="{}" rx="{}" fill="{}" /><text x="{}" y="{}" font-size="{}" font-family="{}" fill="{}" textLength="{}" lengthAdjust="spacingAndGlyphs">{}</text>"#,
                b.x,
                b.y,
                b.width,
                b.height,
                3. * pen.unit,
                tag.colour.0,
                b.x + tag.padding,
                b.y + tag.font * 1.08,
                tag.font,
                pen.family,
                tag.colour.1,
                b.width - 2. * tag.padding,
                escape_xml(tag.text)
            );
        }
        svg
    })
}

fn shape(svg: &mut String, mark: &Mark, pen: &Pen) {
    let (Colour(colour, _), paint) = style(mark.kind);
    let (unit, b, line) = (pen.unit, mark.bounds, LINE * pen.unit);
    let _ = match (mark.kind, paint) {
        (MarkKind::Link { from, to }, _) => write!(
            svg,
            r#"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="{colour}" stroke-width="{line}" /><circle cx="{}" cy="{}" r="{}" fill="{colour}" />"#,
            from.0,
            from.1,
            to.0,
            to.1,
            to.0,
            to.1,
            2. * line
        ),
        (_, Paint::Fill(opacity)) => write!(
            svg,
            r#"<rect x="{}" y="{}" width="{}" height="{}" fill="{colour}" fill-opacity="{opacity}" />"#,
            b.x, b.y, b.width, b.height
        ),
        (_, Paint::Outline | Paint::Dashed) => {
            let _ = write!(
                svg,
                r#"<rect x="{}" y="{}" width="{}" height="{}" fill="none" stroke="{colour}" stroke-width="{line}""#,
                b.x, b.y, b.width, b.height
            );
            if matches!(paint, Paint::Dashed) {
                let _ = write!(svg, r#" stroke-dasharray="{} {}""#, 9. * unit, 6. * unit);
            }
            svg.push_str(" />");
            Ok(())
        }
    };
}

/// A tag placed next to its mark.
struct Tag<'m> {
    bounds: Bounds,
    text: &'m str,
    colour: Colour,
    font: f32,
    padding: f32,
}

/// The tags of `marks`, each outside its own box, inside the frame above the `legend`, clear
/// of every checked element, text and other tag. A tag with no clear place takes the one
/// that covers least, the name of a checked element with no clear place is left out. `unit`
/// is one pixel of the output.
fn tags(marks: &Marks, canvas: Bounds, legend: Bounds, unit: f32) -> Vec<Tag<'_>> {
    let free = Bounds::new(canvas.x, canvas.y, canvas.width, legend.y - canvas.y);
    let mut order: Vec<(&Mark, &str)> = marks
        .marks
        .iter()
        .filter_map(|mark| Some((mark, mark.tag.as_deref()?)))
        .collect();
    order.sort_by_key(|(mark, _)| priority(mark.kind));

    let mut placed: Vec<Tag> = Vec::with_capacity(order.len());
    let mut taken: Vec<Bounds> = Vec::with_capacity(order.len());
    for (mark, text) in order {
        let optional = mark.kind == MarkKind::Clear;
        let font = if optional { SMALL_FONT } else { FONT } * unit;
        let padding = 5. * unit;
        let size = (
            text.chars().count() as f32 * font * CHAR_WIDTH + 2. * padding,
            font * 1.45,
        );
        let rings = if optional { 1 } else { RINGS };
        let Some(at) = pick_spot(
            mark.bounds,
            size,
            free,
            &marks.keep_clear,
            &taken,
            rings,
            GAP * unit,
            optional,
        ) else {
            continue;
        };
        taken.push(at);
        placed.push(Tag {
            bounds: at,
            text,
            colour: style(mark.kind).0,
            font,
            padding,
        });
    }
    placed
}

#[derive(Clone, Copy)]
enum Side {
    Top,
    Bottom,
    Right,
    Left,
}

/// Picks the best spot around `own` for a tag of `size`: sides with the most free room in tag
/// sizes, nearest first, then further out by whole tags up to `rings` deep. Returns the first
/// completely clear spot immediately, otherwise the least-covering spot (or `None` when
/// `optional`).
#[allow(clippy::too_many_arguments)]
fn pick_spot(
    own: Bounds,
    (width, height): (f32, f32),
    free: Bounds,
    keep_clear: &[Bounds],
    taken: &[Bounds],
    rings: u8,
    gap: f32,
    optional: bool,
) -> Option<Bounds> {
    let mut sides = [Side::Top, Side::Bottom, Side::Right, Side::Left].map(|side| {
        let extent = match side {
            Side::Top | Side::Bottom => height,
            Side::Left | Side::Right => width,
        };
        (side, room(&own, side, &free, keep_clear, taken) / extent)
    });
    sides.sort_by(|a, b| b.1.total_cmp(&a.1));

    let mut best: Option<((bool, bool, f32), Bounds)> = None;
    let along_x = [own.x, own.center().0 - width / 2., own.right() - width];
    let along_y = [own.center().1 - height / 2., own.y, own.bottom() - height];
    for (side, _) in sides {
        for ring in 0..rings {
            let ring = f32::from(ring);
            let out_y = gap + ring * (height + gap);
            let out_x = gap + ring * (width + gap);
            let candidates = match side {
                Side::Top => along_x.map(|x| (x, own.y - out_y - height)),
                Side::Bottom => along_x.map(|x| (x, own.bottom() + out_y)),
                Side::Left => along_y.map(|y| (own.x - out_x - width, y)),
                Side::Right => along_y.map(|y| (own.right() + out_x, y)),
            };
            for (x, y) in candidates {
                let at = Bounds::new(
                    x.min(free.right() - width).max(free.x),
                    y.min(free.bottom() - height).max(free.y),
                    width,
                    height,
                );
                let hits_tag = taken.iter().any(|tag| tag.intersect(&at).is_some());
                let hits_own = own.intersect(&at).is_some();
                if optional && (hits_tag || hits_own) {
                    continue;
                }
                let covered: f32 = keep_clear
                    .iter()
                    .filter_map(|keep| keep.intersect(&at))
                    .map(|common| common.area())
                    .sum();
                let cost = (hits_tag, hits_own, covered);
                if cost == (false, false, 0.) {
                    return Some(at);
                }
                if !optional
                    && best.is_none_or(|(b, _)| {
                        (cost.0, cost.1)
                            .cmp(&(b.0, b.1))
                            .then_with(|| cost.2.total_cmp(&b.2))
                            .is_lt()
                    })
                {
                    best = Some((cost, at));
                }
            }
        }
    }
    best.map(|(_, at)| at)
}

/// The free distance from `own` towards `side`: to the nearest blocked box across from it,
/// or to the edge of `free`.
fn room(own: &Bounds, side: Side, free: &Bounds, keep_clear: &[Bounds], taken: &[Bounds]) -> f32 {
    let edge = match side {
        Side::Top => own.y - free.y,
        Side::Bottom => free.bottom() - own.bottom(),
        Side::Left => own.x - free.x,
        Side::Right => free.right() - own.right(),
    };
    let across = |b: &Bounds| match side {
        Side::Top | Side::Bottom => b.x < own.right() && b.right() > own.x,
        Side::Left | Side::Right => b.y < own.bottom() && b.bottom() > own.y,
    };
    let distance = |b: &Bounds| match side {
        Side::Top => own.y - b.bottom(),
        Side::Bottom => b.y - own.bottom(),
        Side::Left => own.x - b.right(),
        Side::Right => b.x - own.right(),
    };
    keep_clear
        .iter()
        .chain(taken)
        .filter(|b| across(b))
        .map(distance)
        .filter(|&d| d >= 0.)
        .fold(edge, f32::min)
}

/// Writes the legend strip and returns its box.
fn legend(svg: &mut String, canvas: Bounds, pen: &Pen) -> Bounds {
    let unit = pen.unit;
    let font = FONT * unit;
    let strip = Bounds::new(
        canvas.x,
        canvas.bottom() - font * 2.2,
        canvas.width,
        font * 2.2,
    );
    let _ = write!(
        svg,
        r##"<rect x="{}" y="{}" width="{}" height="{}" fill="#000000" fill-opacity="0.78" />"##,
        strip.x, strip.y, strip.width, strip.height
    );
    let mut x = strip.x + 12. * unit;
    let baseline = strip.y + strip.height / 2. + font * 0.36;
    for (colour, meaning) in &LEGEND {
        let _ = write!(
            svg,
            r##"<rect x="{x}" y="{}" width="{font}" height="{font}" rx="{}" fill="{}" /><text x="{}" y="{baseline}" font-size="{font}" font-family="{}" fill="#ffffff">{meaning}</text>"##,
            strip.y + (strip.height - font) / 2.,
            2. * unit,
            colour.0,
            x + font * 1.4,
            pen.family,
        );
        x += font * 1.4 + meaning.len() as f32 * font * CHAR_WIDTH + 22. * unit;
    }
    strip
}

#[cfg(all(test, feature = "compile-time-svgtree"))]
mod tests {
    use super::*;
    use crate::overlaps::{ElementCheck, OverlapOptions};
    use crate::renderer::overlap_marks::tests::checked_frame;
    use crate::{Edge, Svgr, pin, svgr};

    fn card(x: f32, y: f32, text: &str) -> Svgr<'_> {
        svgr!(
            <g>
                <rect x={x} y={y} width="260" height="44" rx="10" fill="#111" />
                <text x={x + 14.} y={y + 30.} font-size="24" fill="#fff">{text}</text>
            </g>
        )
    }

    #[test]
    fn tags_stay_off_checked_elements_texts_and_each_other() {
        // "rules" lies over the rail and the gatehouse's caption, "note" is far from its
        // target, "cord" is a line.
        let frame = svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="rail" x="500" y="300" width="700" height="30" fill="#888" />
                <rect id="gatehouse" x="700" y="500" width="200" height="150" fill="#a50" />
                <text id="caption" x="560" y="340" font-size="28" fill="#000">"the gatehouse holds the keys"</text>
                <g id="rules">{card(540., 290., "cloud logins off")}</g>
                {pin(card(0., 0., "gatehouse")).id("pill").to("gatehouse", Edge::Top, 10.)}
                {pin(card(1500., 900., "far away")).id("note").about("gatehouse")}
                {pin(svgr!(<path d="M1000 700 L1300 880" fill="none" stroke="#fff" stroke-width="3" />)).id("cord").about("gatehouse")}
            </svg>
        );
        let options = OverlapOptions {
            elements: vec![ElementCheck {
                id: "rules".into(),
                allow: None,
            }],
            ..Default::default()
        };
        let (bounds, marks, _) = checked_frame(frame, &options);
        let canvas = bounds.canvas();
        let pen = Pen {
            unit: 1.,
            family: String::new(),
        };
        let legend = legend(&mut String::new(), canvas, &pen);
        let tags = tags(&marks, canvas, legend, pen.unit);

        let texts: Vec<&str> = tags.iter().map(|tag| tag.text).collect();
        for fact in ["rail", "caption", "note"] {
            assert!(
                texts.iter().any(|text| text.starts_with(fact)),
                "no tag for {fact}: {texts:?}"
            );
        }
        assert!(!texts.contains(&"cord"), "a leader has no tag: {texts:?}");
        for (at, tag) in tags.iter().enumerate() {
            let b = tag.bounds;
            assert!(
                b.x >= canvas.x && b.right() <= canvas.right() && b.y >= canvas.y,
                "{} leaves the frame",
                tag.text
            );
            assert!(b.bottom() <= legend.y, "{} is on the legend", tag.text);
            for keep in &marks.keep_clear {
                assert!(
                    keep.intersect(&b).is_none(),
                    "{} at {b:?} covers {keep:?}",
                    tag.text
                );
            }
            for other in &tags[at + 1..] {
                assert!(
                    other.bounds.intersect(&b).is_none(),
                    "{} covers {}",
                    tag.text,
                    other.text
                );
            }
        }
        for mark in marks.marks.iter().filter(|mark| mark.tag.is_some()) {
            let tag = tags
                .iter()
                .find(|tag| Some(tag.text) == mark.tag.as_deref());
            if let Some(tag) = tag {
                assert!(
                    mark.bounds.intersect(&tag.bounds).is_none(),
                    "{} is inside its own box",
                    tag.text
                );
            }
        }
    }
}
