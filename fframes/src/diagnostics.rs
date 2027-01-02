//! Frame diagnostics: problems that do not fail a render but produce a wrong picture, such as
//! a missing image, an unknown font family or text pushed off the canvas. The collector reports
//! them without rasterizing anything, from:
//!
//! - media lookups through `FFramesContext::get_*` that return `None`,
//! - video streams for which `FFmpeg` has no decoder,
//! - warnings of the SVG converter (missing fonts, glyphs, font fallbacks),
//! - a walk over the converted tree (text outside the canvas, non-finite transforms, empty frames).
//!
//! Collection is scoped to the current thread, so it costs nothing unless a caller opted in:
//!
//! ```ignore
//! let (pixels, diagnostics) = fframes::diagnostics::collect(|| previewer.render(frame));
//! ```
use crate::bounds::Bounds;
use serde::Serialize;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Image,
    Audio,
    Video,
    Subtitles,
    Lottie,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Diagnostic {
    /// A caption cannot be laid out or rendered with the requested settings.
    CaptionError { message: String },
    /// `ctx.get_image/get_audio/get_video/get_subtitles` did not find the file.
    MissingMedia { media: MediaKind, name: String },
    /// No font in the database matches the requested family, the text is drawn with a fallback.
    MissingFont { message: String },
    /// None of the loaded fonts has a glyph for a character, it is not drawn.
    MissingGlyph { message: String },
    /// Any other warning, of the SVG converter or about a video without a decoder.
    RendererWarning { message: String },
    /// Text is partially outside the canvas, it is cut off in the video. `owner` is the `id` of
    /// the nearest named group it is in.
    TextClipped {
        text: String,
        bbox: [f32; 4],
        #[serde(skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
    },
    /// Text is entirely outside the canvas (fine while it animates in or out).
    TextOffCanvas {
        text: String,
        bbox: [f32; 4],
        #[serde(skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
    },
    /// A node's transform contains NaN or infinity, the node is not drawn.
    InvalidTransform { id: String },
    /// The frame has no visible content besides the background color.
    EmptyFrame,
    /// `render_frame` panicked.
    Panic { message: String },
    /// A pinned element's target is not in the frame, so the element is hidden.
    PinTargetMissing {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        target: String,
    },
    /// Multiple elements share the `id` a pin targets, so the element is hidden.
    PinTargetAmbiguous {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        target: String,
        count: usize,
    },
    /// A pin targets itself, an ancestor/descendant, or forms a cycle with other pins.
    PinCycle {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        target: String,
    },
    /// Two texts overlap by their glyph-contour boxes (`inspect --overlaps`).
    TextOverText {
        a: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        a_owner: Option<String>,
        b: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        b_owner: Option<String>,
        bounds: Bounds,
    },
    /// A text's glyph-contour boxes enter a keep-out zone (`inspect --zone`).
    TextInZone {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
        zone: String,
        bounds: Bounds,
    },
    /// A watched element overlaps another named element by solid part boxes
    /// (`inspect --check-overlap`).
    ElementOverlap {
        element: String,
        other: String,
        covered: f32,
        on_top: bool,
        bounds: Bounds,
        other_bounds: Bounds,
    },
    /// An element placed with `pin(..).about(target)` is further than `limit` from its target,
    /// measured between the nearest edges of their visible boxes (`inspect --overlaps`).
    AboutDrift {
        element: String,
        target: String,
        distance: f32,
        limit: f32,
    },
    /// An element placed with `pin(..).about(target)` is shown while no single element with the
    /// `id` of its target is visible (`inspect --overlaps`).
    AboutTargetMissing { element: String, target: String },
}

impl Diagnostic {
    /// Identity of a finding across frames: the same text moving around is one finding.
    pub fn group_key(&self) -> String {
        let owned = |text: &str, owner: &Option<String>| match owner {
            Some(owner) => format!("{owner}/{text}"),
            None => text.to_owned(),
        };
        match self {
            Diagnostic::TextClipped { text, owner, .. } => {
                format!("text_clipped:{}", owned(text, owner))
            }
            Diagnostic::TextOffCanvas { text, owner, .. } => {
                format!("text_off_canvas:{}", owned(text, owner))
            }
            Diagnostic::TextOverText {
                a,
                a_owner,
                b,
                b_owner,
                ..
            } => {
                let (left, right) = (owned(a, a_owner), owned(b, b_owner));
                if left <= right {
                    format!("text_over_text:{left}\0{right}")
                } else {
                    format!("text_over_text:{right}\0{left}")
                }
            }
            Diagnostic::TextInZone {
                text, owner, zone, ..
            } => format!("text_in_zone:{zone}:{}", owned(text, owner)),
            Diagnostic::ElementOverlap { element, other, .. } => {
                format!("element_overlap:{element}\0{other}")
            }
            Diagnostic::AboutDrift {
                element, target, ..
            } => format!("about_drift:{element}\0{target}"),
            other => other.to_string(),
        }
    }

    /// How large an overlap fact is in its frame, larger is worse: the covered share, the
    /// drift distance, the area of the overlap. `inspect` reports each finding at the frame
    /// where this peaks. `None` for the rest.
    pub fn amount(&self) -> Option<f32> {
        match self {
            Diagnostic::ElementOverlap { covered, .. } => Some(*covered),
            Diagnostic::AboutDrift { distance, .. } => Some(*distance),
            Diagnostic::TextOverText { bounds, .. } | Diagnostic::TextInZone { bounds, .. } => {
                Some(bounds.area())
            }
            _ => None,
        }
    }

    pub fn severity(&self) -> Severity {
        match self {
            Diagnostic::Panic { .. }
            | Diagnostic::CaptionError { .. }
            | Diagnostic::MissingMedia { .. }
            | Diagnostic::MissingGlyph { .. }
            | Diagnostic::InvalidTransform { .. }
            | Diagnostic::PinTargetAmbiguous { .. }
            | Diagnostic::PinCycle { .. } => Severity::Error,
            Diagnostic::MissingFont { .. }
            | Diagnostic::TextClipped { .. }
            | Diagnostic::EmptyFrame
            | Diagnostic::RendererWarning { .. }
            | Diagnostic::PinTargetMissing { .. }
            | Diagnostic::TextOverText { .. }
            | Diagnostic::TextInZone { .. }
            | Diagnostic::ElementOverlap { .. }
            | Diagnostic::AboutDrift { .. }
            | Diagnostic::AboutTargetMissing { .. } => Severity::Warning,
            Diagnostic::TextOffCanvas { .. } => Severity::Info,
        }
    }
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [x, y, w, h] = match self {
            Diagnostic::TextClipped { bbox, .. } | Diagnostic::TextOffCanvas { bbox, .. } => *bbox,
            _ => [0.; 4],
        };

        match self {
            Diagnostic::MissingMedia { media, name } => {
                write!(f, "{media:?} \"{name}\" is not in the media provider")
            }
            Diagnostic::MissingFont { message }
            | Diagnostic::CaptionError { message }
            | Diagnostic::MissingGlyph { message }
            | Diagnostic::RendererWarning { message } => write!(f, "{message}"),
            Diagnostic::TextClipped { text, owner, .. } => write!(
                f,
                "{} is cut off by the canvas edge (x={x:.0} y={y:.0} w={w:.0} h={h:.0})",
                owned_text(text, owner)
            ),
            Diagnostic::TextOffCanvas { text, owner, .. } => write!(
                f,
                "{} is outside the canvas (x={x:.0} y={y:.0} w={w:.0} h={h:.0})",
                owned_text(text, owner)
            ),
            Diagnostic::AboutDrift {
                element,
                target,
                distance,
                limit,
            } => write!(
                f,
                "\"{element}\" is {distance:.0} units from its target \"{target}\" (more than {limit:.0})"
            ),
            Diagnostic::AboutTargetMissing { element, target } => write!(
                f,
                "\"{element}\" is shown while its target \"{target}\" is not"
            ),
            Diagnostic::InvalidTransform { id } => {
                write!(f, "node \"{id}\" has a NaN or infinite transform")
            }
            Diagnostic::EmptyFrame => write!(f, "frame is empty"),
            Diagnostic::Panic { message } => write!(f, "render_frame panicked: {message}"),
            Diagnostic::PinTargetMissing { id, target } => match id {
                Some(id) => write!(f, "pinned element \"{id}\" target \"{target}\" is missing"),
                None => write!(f, "pinned element target \"{target}\" is missing"),
            },
            Diagnostic::PinTargetAmbiguous { id, target, count } => match id {
                Some(id) => write!(
                    f,
                    "pinned element \"{id}\" target \"{target}\" matches {count} elements"
                ),
                None => write!(
                    f,
                    "pinned element target \"{target}\" matches {count} elements"
                ),
            },
            Diagnostic::PinCycle { id, target } => match id {
                Some(id) => write!(
                    f,
                    "pinned element \"{id}\" forms a pin cycle with \"{target}\""
                ),
                None => write!(f, "pinned element forms a pin cycle with \"{target}\""),
            },
            Diagnostic::TextOverText {
                a,
                a_owner,
                b,
                b_owner,
                bounds,
            } => {
                write!(
                    f,
                    "{} and {} overlap by glyph boxes (x={:.0} y={:.0} w={:.0} h={:.0})",
                    owned_text(a, a_owner),
                    owned_text(b, b_owner),
                    bounds.x,
                    bounds.y,
                    bounds.width,
                    bounds.height
                )
            }
            Diagnostic::TextInZone {
                text,
                owner,
                zone,
                bounds,
            } => {
                let label = owned_text(text, owner);
                write!(
                    f,
                    "{label} is in zone \"{zone}\" by glyph boxes (x={:.0} y={:.0} w={:.0} h={:.0})",
                    bounds.x, bounds.y, bounds.width, bounds.height
                )
            }
            Diagnostic::ElementOverlap {
                element,
                other,
                covered,
                on_top,
                bounds,
                ..
            } => {
                let pct = (covered * 100.).round();
                if *on_top {
                    write!(
                        f,
                        "element \"{element}\" covers {pct:.0}% of \"{other}\" by part boxes (x={:.0} y={:.0} w={:.0} h={:.0})",
                        bounds.x, bounds.y, bounds.width, bounds.height
                    )
                } else {
                    write!(
                        f,
                        "element \"{element}\" overlaps {pct:.0}% of \"{other}\" by part boxes; \"{other}\" is drawn over it (x={:.0} y={:.0} w={:.0} h={:.0})",
                        bounds.x, bounds.y, bounds.width, bounds.height
                    )
                }
            }
        }
    }
}

/// `text "Hello" (in "card")`: a text and the nearest named group it is in.
fn owned_text(text: &str, owner: &Option<String>) -> String {
    match owner {
        Some(owner) => format!("text \"{text}\" (in \"{owner}\")"),
        None => format!("text \"{text}\""),
    }
}

thread_local! {
    static COLLECTOR: RefCell<Option<Vec<Diagnostic>>> = const { RefCell::new(None) };
}

/// Media that was requested but missing during any render in this process. Unlike the scoped
/// collector this is always on (it only records on a miss) so full renders can report it.
static MISSING_MEDIA: Mutex<BTreeSet<(MediaKind, String)>> = Mutex::new(BTreeSet::new());

/// Runs `f` and returns everything reported on this thread while it ran. Nested calls report
/// to the innermost collector.
pub fn collect<R>(f: impl FnOnce() -> R) -> (R, Vec<Diagnostic>) {
    /// Puts the previous collector back, also when `f` panics.
    struct Restore(Option<Vec<Diagnostic>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            COLLECTOR.with(|c| *c.borrow_mut() = previous);
        }
    }

    install_log_capture();
    let _restore = Restore(COLLECTOR.with(|c| c.borrow_mut().replace(Vec::new())));
    let result = f();
    let collected = COLLECTOR.with(|c| c.borrow_mut().take());

    (result, dedup(collected.unwrap_or_default()))
}

/// Reports a diagnostic to the collector of the current thread, if there is one.
pub fn report(diagnostic: Diagnostic) {
    COLLECTOR.with(|c| {
        if let Some(collected) = c.borrow_mut().as_mut() {
            collected.push(diagnostic);
        }
    });
}

pub(crate) fn report_missing_media(media: MediaKind, name: &str) {
    if let Ok(mut missing) = MISSING_MEDIA.lock()
        && !missing.iter().any(|(k, n)| *k == media && n == name)
    {
        missing.insert((media, name.to_owned()));
    }

    report(Diagnostic::MissingMedia {
        media,
        name: name.to_owned(),
    });
}

/// Drains the media files that were requested but missing since the last call.
pub fn take_missing_media() -> Vec<(MediaKind, String)> {
    MISSING_MEDIA
        .lock()
        .map_or_default(|mut missing| std::mem::take(&mut *missing).into_iter().collect())
}

fn dedup(diagnostics: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let mut unique: Vec<Diagnostic> = Vec::with_capacity(diagnostics.len());
    for diagnostic in diagnostics {
        if !unique.contains(&diagnostic) {
            unique.push(diagnostic);
        }
    }
    unique
}

/// Classifies a warning of the SVG converter.
fn from_renderer_warning(message: String) -> Diagnostic {
    if message.starts_with("No match for") {
        Diagnostic::MissingFont { message }
    } else if message.starts_with("No fonts with a") {
        Diagnostic::MissingGlyph { message }
    } else {
        Diagnostic::RendererWarning { message }
    }
}

/// A warning of another crate goes to the collector of the thread. Without one it is logged.
#[cfg(not(target_arch = "wasm32"))]
fn capture_warning(message: &str) -> bool {
    COLLECTOR.with(|c| match c.borrow_mut().as_mut() {
        Some(collected) => {
            collected.push(from_renderer_warning(message.to_owned()));
            true
        }
        None => false,
    })
}

/// Routes `log` warnings of other crates (the SVG converter reports missing fonts through
/// it) into the diagnostics collector, with the logger of [`crate::log::init`]. Does nothing
/// if the application installed its own logger.
#[cfg(not(target_arch = "wasm32"))]
pub fn install_log_capture() {
    crate::log::set_warning_capture(capture_warning);
    crate::log::ensure_init();
}

/// Routes `log` warnings (the SVG converter reports missing fonts through it) into the
/// diagnostics collector. Does nothing if the application installed its own logger.
#[cfg(target_arch = "wasm32")]
pub fn install_log_capture() {
    struct CaptureLogger;

    impl log::Log for CaptureLogger {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            metadata.level() <= log::Level::Warn
        }

        fn log(&self, record: &log::Record) {
            if self.enabled(record.metadata()) {
                report(from_renderer_warning(record.args().to_string()));
            }
        }

        fn flush(&self) {}
    }

    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        if log::set_logger(&CaptureLogger).is_ok() {
            log::set_max_level(log::LevelFilter::Warn);
        }
    });
}

/// Walks a converted frame and reports layout problems. `width`/`height` is the canvas size.
pub fn inspect_tree(tree: &usvgr::Tree, width: f32, height: f32) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let root = tree.root();

    if !root.has_children() {
        diagnostics.push(Diagnostic::EmptyFrame);
    }

    inspect_group(root, None, width, height, &mut diagnostics);
    diagnostics
}

/// `owner` is the `id` of the nearest named group above `group`'s children.
fn inspect_group(
    group: &usvgr::Group,
    owner: Option<&str>,
    width: f32,
    height: f32,
    out: &mut Vec<Diagnostic>,
) {
    let owner = Some(group.id()).filter(|id| !id.is_empty()).or(owner);
    if !group.abs_transform().is_finite() {
        out.push(Diagnostic::InvalidTransform {
            id: group.id().to_owned(),
        });
        return;
    }

    for node in group.children() {
        match node {
            usvgr::Node::Group(group) => {
                // Content under a clip path or mask is cut on purpose (scrolling lists,
                // reveals) and invisible groups do not matter.
                if group.clip_path().is_some()
                    || group.mask().is_some()
                    || group.opacity().get() == 0.
                {
                    check_transforms(group, out);
                } else {
                    inspect_group(group, owner, width, height, out);
                }
            }
            usvgr::Node::Text(text) => {
                if !text.abs_transform().is_finite() {
                    out.push(Diagnostic::InvalidTransform {
                        id: text.id().to_owned(),
                    });
                    continue;
                }

                let bbox = text.abs_bounding_box();
                let rect = [bbox.x(), bbox.y(), bbox.width(), bbox.height()];
                let content = text
                    .chunks()
                    .iter()
                    .map(usvgr::TextChunk::text)
                    .collect::<Vec<_>>()
                    .join(" ");
                // A pixel of tolerance for anti-aliasing and rounding at the edges.
                let inside = bbox.left() >= -1.
                    && bbox.top() >= -1.
                    && bbox.right() <= width + 1.
                    && bbox.bottom() <= height + 1.;
                let disjoint = bbox.right() <= 0.
                    || bbox.bottom() <= 0.
                    || bbox.left() >= width
                    || bbox.top() >= height;

                if disjoint {
                    out.push(Diagnostic::TextOffCanvas {
                        text: content,
                        bbox: rect,
                        owner: owner.map(str::to_owned),
                    });
                } else if !inside {
                    out.push(Diagnostic::TextClipped {
                        text: content,
                        bbox: rect,
                        owner: owner.map(str::to_owned),
                    });
                }
            }
            usvgr::Node::Path(_) | usvgr::Node::FastShape(_) => {
                if !node.abs_transform().is_finite() {
                    out.push(Diagnostic::InvalidTransform {
                        id: node.id().to_owned(),
                    });
                }
            }
            usvgr::Node::Image(image) => {
                if !image.abs_transform().is_finite() {
                    out.push(Diagnostic::InvalidTransform {
                        id: image.id().to_owned(),
                    });
                }
            }
        }
    }
}

/// Only the transform check, for subtrees whose layout is intentionally cut.
fn check_transforms(group: &usvgr::Group, out: &mut Vec<Diagnostic>) {
    if !group.abs_transform().is_finite() {
        out.push(Diagnostic::InvalidTransform {
            id: group.id().to_owned(),
        });
        return;
    }
    for node in group.children() {
        if let usvgr::Node::Group(group) = node {
            check_transforms(group, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_only_inside_the_scope() {
        report(Diagnostic::EmptyFrame);
        let ((), collected) = collect(|| {
            report(Diagnostic::EmptyFrame);
            report(Diagnostic::EmptyFrame);
        });
        assert_eq!(collected, vec![Diagnostic::EmptyFrame]);

        let ((), nothing) = collect(|| ());
        assert_eq!(nothing, Vec::<Diagnostic>::new());
    }

    #[test]
    fn classifies_converter_warnings() {
        assert!(matches!(
            from_renderer_warning("No match for '\"Foo\"' font-family.".into()),
            Diagnostic::MissingFont { .. }
        ));
        assert!(matches!(
            from_renderer_warning("No fonts with a x/U+78 character were found.".into()),
            Diagnostic::MissingGlyph { .. }
        ));
    }

    #[test]
    fn finds_clipped_and_off_canvas_text() {
        // A font from the repository instead of the system fonts: usvgr lays the text out with
        // its default family, "Times New Roman", which the CI runner does not have, and text
        // without a font has no box to be clipped.
        let mut fontdb = usvgr::fontdb::Database::new();
        fontdb
            .load_font_file(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../cargo-fframes/templates/DMSans-Medium.ttf"
            ))
            .expect("the scaffolder's font is part of the repository");
        let options = usvgr::Options {
            font_family: "DM Sans".to_owned(),
            ..Default::default()
        };
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100">
            <text x="150" y="50" font-size="40">clipped</text>
            <g id="card"><g><text x="150" y="90" font-size="40">in card</text></g></g>
            <text x="500" y="50" font-size="40">gone</text>
            <text x="10" y="50" font-size="10">ok</text>
            <clipPath id="c"><rect width="200" height="100"/></clipPath>
            <g clip-path="url(#c)"><text x="150" y="50" font-size="40">scrolling</text></g>
        </svg>"#;
        let tree = usvgr::Tree::from_str(svg, &options, &fontdb).unwrap();
        let diagnostics = inspect_tree(&tree, 200., 100.);

        assert!(diagnostics.iter().any(
            |d| matches!(d, Diagnostic::TextClipped { text, owner: None, .. } if text == "clipped")
        ));
        // The nearest named group names the text, so two cards with the same words are two
        // findings.
        let in_card = diagnostics
            .iter()
            .find(|d| matches!(d, Diagnostic::TextClipped { text, .. } if text == "in card"))
            .expect("text in the card is clipped");
        assert_eq!(in_card.group_key(), "text_clipped:card/in card");
        assert!(
            in_card
                .to_string()
                .starts_with("text \"in card\" (in \"card\") is cut off")
        );
        assert!(
            diagnostics
                .iter()
                .any(|d| matches!(d, Diagnostic::TextOffCanvas { text, .. } if text == "gone"))
        );
        assert!(
            !diagnostics
                .iter()
                .any(|d| matches!(d, Diagnostic::TextClipped { text, .. } | Diagnostic::TextOffCanvas { text, .. } if text == "ok" || text == "scrolling"))
        );
    }
}
