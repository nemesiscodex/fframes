//! Outlines and labels the elements of a frame that have an `id`, to tell which shape is which
//! in a rendered PNG (`frame --ids`).
use std::collections::HashMap;
use std::fmt::Write as _;

use serde::Serialize;
use usvgr::tiny_skia_path::PathSegment;

use super::{FFramesRendererError, FFramesRendererResult, RgbaFrame, sheet};
use crate::layout::{Bounds, ElementKind, Layout};
use crate::usvgr;

/// More labels than this make the picture unreadable; the rest are listed, not drawn.
const MAX_LABELS: usize = 400;

/// An element with an `id` and its bounding box in the video's coordinates.
#[derive(Debug, Clone, Serialize)]
pub struct LabelledElement {
    pub id: String,
    /// `path`, `group`, `image`, `text`, `label` (its name) or `zone` (a keep-clear zone).
    pub kind: &'static str,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// The outline as SVG path data in the video's coordinates (paths only).
    #[serde(skip)]
    outline: Option<String>,
}

fn path_data(path: &usvgr::tiny_skia_path::Path, transform: usvgr::Transform) -> Option<String> {
    let path = path.clone().transform(transform)?;
    let mut data = String::new();
    for segment in path.segments() {
        let _ = match segment {
            PathSegment::MoveTo(p) => write!(data, "M{} {} ", p.x, p.y),
            PathSegment::LineTo(p) => write!(data, "L{} {} ", p.x, p.y),
            PathSegment::QuadTo(a, p) => write!(data, "Q{} {} {} {} ", a.x, a.y, p.x, p.y),
            PathSegment::CubicTo(a, b, p) => {
                write!(data, "C{} {} {} {} {} {} ", a.x, a.y, b.x, b.y, p.x, p.y)
            }
            PathSegment::Close => write!(data, "Z "),
        };
    }
    Some(data)
}

/// Every element of `tree` with a non-empty `id`, in drawing order, except inside groups at
/// opacity 0.
pub fn labelled_elements(tree: &usvgr::Tree) -> Vec<LabelledElement> {
    let mut outlines = HashMap::new();
    let layout = Layout::build(tree, &mut |index, node| {
        let path = match node {
            usvgr::Node::Path(path) if !path.id().is_empty() => Some(path.as_ref().clone()),
            usvgr::Node::FastShape(shape) if !shape.path().id().is_empty() => shape.to_path(),
            _ => None,
        };
        if let Some(outline) = path.and_then(|path| path_data(path.data(), path.abs_transform())) {
            outlines.insert(index, outline);
        }
    });
    let elements = layout.elements();
    elements
        .iter()
        .enumerate()
        .filter(|(_, element)| {
            let groups_opacity = match element.kind {
                ElementKind::Group => element.opacity,
                _ => element.parent.map_or(1., |parent| elements[parent].opacity),
            };
            groups_opacity > 0. && element.bounds.to_array().iter().all(|v| v.is_finite())
        })
        .filter_map(|(index, element)| {
            let id = element.name.as_deref()?;
            let kind = match element.kind {
                ElementKind::Shape { .. } => "path",
                ElementKind::Group => "group",
                ElementKind::Image => "image",
                ElementKind::Text { .. } => "text",
                ElementKind::Label { .. } => "label",
                ElementKind::Zone => "zone",
            };
            let bounds = element.bounds;
            Some(LabelledElement {
                id: id.to_owned(),
                kind,
                x: bounds.x,
                y: bounds.y,
                width: bounds.width,
                height: bounds.height,
                outline: outlines.remove(&index),
            })
        })
        .collect()
}

pub(super) fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// How an overlay over a frame writes its SVG.
pub(super) struct Pen {
    /// One pixel of the frame in the overlay's units: lines and type keep the same size in
    /// pixels however large the frame is rendered.
    pub unit: f32,
    /// Escaped for an attribute.
    pub family: String,
}

/// Renders the SVG elements `body` writes, in the units of `view_box`, over `frame`.
pub(super) fn draw_over(
    frame: &RgbaFrame,
    view_box: Bounds,
    fontdb: &usvgr::fontdb::Database,
    font_family: &str,
    body: impl FnOnce(&Pen) -> String,
) -> FFramesRendererResult<RgbaFrame> {
    // Labels need a font even when the video brings none.
    let system;
    let fontdb = if fontdb.faces().next().is_some() {
        fontdb
    } else {
        let mut db = usvgr::fontdb::Database::new();
        db.load_system_fonts();
        system = db;
        &system
    };
    let pen = Pen {
        unit: view_box.width / frame.width as f32,
        family: escape_xml(&sheet::label_font_family(fontdb, font_family)),
    };
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="{} {} {} {}">{}</svg>"#,
        frame.width,
        frame.height,
        view_box.x,
        view_box.y,
        view_box.width,
        view_box.height,
        body(&pen)
    );
    let overlay = usvgr::Tree::from_str(&svg, &usvgr::Options::default(), fontdb)
        .map_err(|err| FFramesRendererError::Internal(format!("frame overlay: {err}")))?;
    let mut pixmap = sheet::to_pixmap(frame)?;
    let ctx = svgr::Context::new_from_pixmap_unsafe(&pixmap);
    svgr::render(
        &overlay,
        super::fit_transform(&overlay, frame.width, frame.height),
        &mut pixmap.as_mut(),
        &mut svgr::SvgrCache::none(),
        &svgr::PixmapPool::new(),
        &ctx,
    );
    Ok(RgbaFrame::from_premultiplied(
        frame.width,
        frame.height,
        pixmap.take(),
    ))
}

/// Draws `elements` of `tree` over `frame` (a render of the same tree): path outlines, boxes
/// around groups, images and text, and the `id` of each.
pub fn draw_labels(
    frame: &RgbaFrame,
    tree: &usvgr::Tree,
    elements: &[LabelledElement],
    fontdb: &usvgr::fontdb::Database,
    font_family: &str,
) -> FFramesRendererResult<RgbaFrame> {
    let rect = tree.view_box().rect;
    let view_box = Bounds::new(rect.x(), rect.y(), rect.width(), rect.height());
    draw_over(frame, view_box, fontdb, font_family, |pen| {
        label_elements(elements, pen)
    })
}

fn label_elements(elements: &[LabelledElement], pen: &Pen) -> String {
    let (unit, family) = (pen.unit, &pen.family);
    let font_size = 12. * unit;
    let mut shapes = String::new();
    let mut labels = String::new();
    for element in elements.iter().take(MAX_LABELS) {
        let colour = if element.kind == "path" {
            "#ff2bd6"
        } else {
            "#ffd400"
        };
        match &element.outline {
            Some(outline) => {
                let _ = write!(
                    shapes,
                    r#"<path d="{outline}" fill="none" stroke="{colour}" stroke-width="{}" />"#,
                    1.2 * unit
                );
            }
            None => {
                let _ = write!(
                    shapes,
                    r#"<rect x="{}" y="{}" width="{}" height="{}" fill="none" stroke="{colour}" stroke-width="{}" stroke-dasharray="{} {}" />"#,
                    element.x,
                    element.y,
                    element.width,
                    element.height,
                    1.2 * unit,
                    6. * unit,
                    4. * unit
                );
            }
        }
        // Paths are labelled at their centre, containers at their top left corner.
        let (x, y) = if element.kind == "path" {
            (
                element.x + element.width / 2.,
                element.y + element.height / 2.,
            )
        } else {
            (element.x + 2. * unit, element.y + font_size)
        };
        let text = escape_xml(&element.id);
        let width = text.chars().count() as f32 * font_size * 0.6 + 6. * unit;
        let anchor_x = if element.kind == "path" {
            x - width / 2.
        } else {
            x
        };
        let _ = write!(
            labels,
            r##"<rect x="{}" y="{}" width="{width}" height="{}" rx="{}" fill="#000000" fill-opacity="0.7" /><text x="{}" y="{}" font-size="{font_size}" font-family="{family}" fill="#ffffff">{text}</text>"##,
            anchor_x,
            y - font_size * 0.95,
            font_size * 1.3,
            2. * unit,
            anchor_x + 3. * unit,
            y,
        );
    }
    shapes + &labels
}
