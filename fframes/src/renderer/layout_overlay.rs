//! Draws the marks of `frame --layout` over a rendered frame, see [`crate::layout::marks`].
use std::fmt::Write as _;

use super::element_labels::{Pen, draw_over, escape_xml};
use super::{FFramesRendererResult, RgbaFrame};
use crate::layout::{Bounds, Mark, MarkKind};

struct Colour {
    paint: &'static str,
    /// Text on `paint`.
    ink: &'static str,
}

const GREEN: Colour = Colour {
    paint: "#22c55e",
    ink: "#052e16",
};
const RED: Colour = Colour {
    paint: "#ef4444",
    ink: "#ffffff",
};
const BLUE: Colour = Colour {
    paint: "#3b82f6",
    ink: "#ffffff",
};
const AMBER: Colour = Colour {
    paint: "#f59e0b",
    ink: "#1c1917",
};

const LEGEND: [(Colour, &str); 4] = [
    (GREEN, "label, no fact"),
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

#[derive(Clone, Copy)]
enum TagAt {
    Above,
    Below,
    Inside,
}

struct Style {
    colour: Colour,
    paint: Paint,
    tag_at: TagAt,
}

fn style(kind: MarkKind) -> Style {
    let (colour, paint, tag_at) = match kind {
        MarkKind::Zone => (AMBER, Paint::Fill(0.3), TagAt::Inside),
        MarkKind::Overlap => (RED, Paint::Fill(0.45), TagAt::Below),
        MarkKind::Target => (BLUE, Paint::Dashed, TagAt::Below),
        MarkKind::Link { .. } => (BLUE, Paint::Outline, TagAt::Below),
        MarkKind::Clear => (GREEN, Paint::Outline, TagAt::Above),
        MarkKind::Named => (RED, Paint::Outline, TagAt::Above),
    };
    Style {
        colour,
        paint,
        tag_at,
    }
}

/// Sizes in pixels of the output.
const FONT: f32 = 14.;
const LINE: f32 = 2.5;
/// The average advance of a character as a share of the font size, to size tags.
const CHAR_WIDTH: f32 = 0.52;

/// Draws `marks` over `frame`, a render of a frame whose `viewBox` is `canvas`, and a legend
/// strip at the bottom.
pub fn draw_marks(
    frame: &RgbaFrame,
    canvas: Bounds,
    marks: &[Mark],
    fontdb: &usvgr::fontdb::Database,
    font_family: &str,
) -> FFramesRendererResult<RgbaFrame> {
    draw_over(frame, canvas, fontdb, font_family, |pen| {
        let mut svg = String::new();
        for mark in marks {
            shape(&mut svg, mark, pen);
        }
        let legend = legend(&mut svg, canvas, pen);
        let free = Bounds::new(
            canvas.x,
            canvas.y,
            canvas.width,
            canvas.height - legend.height,
        );
        let mut placed = vec![legend];
        // Labels come last in `marks`: their tags get their place first.
        for mark in marks.iter().rev() {
            if let Some(text) = &mark.tag {
                tag(&mut svg, mark, text, free, &mut placed, pen);
            }
        }
        svg
    })
}

fn shape(svg: &mut String, mark: &Mark, pen: &Pen) {
    let Style { colour, paint, .. } = style(mark.kind);
    let unit = pen.unit;
    let colour = colour.paint;
    let b = mark.bounds;
    let line = LINE * unit;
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
            let dash = match paint {
                Paint::Dashed => format!(r#" stroke-dasharray="{} {}""#, 9. * unit, 6. * unit),
                _ => String::new(),
            };
            write!(
                svg,
                r#"<rect x="{}" y="{}" width="{}" height="{}" fill="none" stroke="{colour}" stroke-width="{line}"{dash} />"#,
                b.x, b.y, b.width, b.height
            )
        }
    };
}

/// The box of a tag of `text` with its top left corner at `x, y`.
fn tag_box(text: &str, x: f32, y: f32, pen: &Pen) -> Bounds {
    let font = FONT * pen.unit;
    let width = text.chars().count() as f32 * font * CHAR_WIDTH + 10. * pen.unit;
    Bounds::new(x, y, width, font * 1.45)
}

fn write_tag(svg: &mut String, text: &str, at: Bounds, colour: &Colour, pen: &Pen) {
    let font = FONT * pen.unit;
    let _ = write!(
        svg,
        r#"<rect x="{}" y="{}" width="{}" height="{}" rx="{}" fill="{}" /><text x="{}" y="{}" font-size="{font}" font-family="{}" fill="{}">{}</text>"#,
        at.x,
        at.y,
        at.width,
        at.height,
        3. * pen.unit,
        colour.paint,
        at.x + 5. * pen.unit,
        at.y + font * 1.08,
        pen.family,
        colour.ink,
        escape_xml(text)
    );
}

/// Writes the tag of `mark` next to it, inside `free` and clear of the tags in `placed`.
fn tag(
    svg: &mut String,
    mark: &Mark,
    text: &str,
    free: Bounds,
    placed: &mut Vec<Bounds>,
    pen: &Pen,
) {
    let Style { colour, tag_at, .. } = style(mark.kind);
    let b = mark.bounds;
    let height = tag_box(text, 0., 0., pen).height;
    let above = |ring: f32| b.y - height * (1. + ring);
    let below = |ring: f32| b.bottom() + height * ring;
    // Taken places push a tag to the other side of its box first, then further away.
    let candidates: Vec<Bounds> = (0..12u8)
        .map(|k| {
            let (ring, other_side) = (f32::from(k / 2), k % 2 == 1);
            let y = match (tag_at, other_side) {
                (TagAt::Above, false) | (TagAt::Below, true) => above(ring),
                (TagAt::Below, false) | (TagAt::Above, true) => below(ring),
                (TagAt::Inside, _) => b.y + 4. * pen.unit + height * f32::from(k),
            };
            let at = tag_box(text, b.x, y, pen);
            Bounds::new(
                at.x.min(free.right() - at.width).max(free.x),
                at.y.min(free.bottom() - at.height).max(free.y),
                at.width,
                at.height,
            )
        })
        .collect();
    let at = *candidates
        .iter()
        .find(|at| !placed.iter().any(|other| other.intersect(at).is_some()))
        .unwrap_or(&candidates[0]);
    write_tag(svg, text, at, &colour, pen);
    placed.push(at);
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
            colour.paint,
            x + font * 1.4,
            pen.family,
        );
        x += font * 1.4 + meaning.len() as f32 * font * CHAR_WIDTH + 22. * unit;
    }
    strip
}
