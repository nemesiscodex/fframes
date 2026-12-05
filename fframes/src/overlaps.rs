//! Overlap detection for converted frames (`inspect --overlaps`).
//!
//! Compares exact glyph-contour boxes (not loose line boxes or painted pixels) to report
//! overlapping text and text entering keep-out [`Zone`] rectangles. Facts are reported as
//! warnings so reviewers and agents can distinguish intentional overlaps from bugs.
use crate::bounds::Bounds;

/// A keep-out rectangle in root `viewBox` units (`inspect --zone x,y,w,h[:name]`).
#[derive(Debug, Clone, PartialEq)]
pub struct Zone {
    pub name: String,
    pub bounds: Bounds,
}

/// Configuration for [`check`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OverlapOptions {
    /// Keep-out rectangles checked against visible text glyph boxes.
    pub zones: Vec<Zone>,
}

#[cfg(not(target_arch = "wasm32"))]
pub use checker::check;

#[cfg(not(target_arch = "wasm32"))]
mod checker {
    use std::cell::OnceCell;

    use super::{OverlapOptions, Zone};
    use crate::bounds::{Bounds, FrameBounds, MIN_OPACITY, paint_opacity};
    use crate::diagnostics::Diagnostic;

    /// Below this overlap size (in `viewBox` units on both axes), touching corners are noise.
    const MIN_OVERLAP: f32 = 1.;

    /// Checks `tree` for overlapping text glyph boxes and text entering `options.zones`.
    pub fn check(tree: &usvgr::Tree, options: &OverlapOptions) -> Vec<Diagnostic> {
        let mut raw_texts = Vec::new();
        let bounds = FrameBounds::build(tree, &mut |index, node| {
            if let usvgr::Node::Text(text) = node {
                raw_texts.push((index, text.as_ref()));
            }
        });

        let texts = collect_texts(&bounds, &raw_texts);
        let mut found = Vec::new();
        text_over_text(&bounds, &texts, &mut found);
        if !options.zones.is_empty() {
            text_in_zones(&bounds, &texts, &options.zones, &mut found);
        }
        found
    }

    struct TextEntry<'t> {
        index: usize,
        text: &'t usvgr::Text,
        area: Bounds,
        /// Coarse contour bounds clipped to `area`; non-overlapping texts skip glyph-box work.
        coarse: Bounds,
        ink: OnceCell<Option<(Bounds, Vec<Bounds>)>>,
    }

    impl TextEntry<'_> {
        fn ink(&self, bounds: &FrameBounds) -> Option<&(Bounds, Vec<Bounds>)> {
            self.ink
                .get_or_init(|| {
                    let elements = bounds.elements();
                    let inherited_opacity = elements[self.index]
                        .parent
                        .map_or(1., |p| elements[p].opacity());
                    let mut boxes = Vec::new();
                    glyph_boxes(
                        self.text.flattened(),
                        inherited_opacity,
                        self.area,
                        &mut boxes,
                    );
                    let reach = boxes.iter().copied().reduce(|a, b| a.union(&b))?;
                    Some((reach, boxes))
                })
                .as_ref()
        }
    }

    fn collect_texts<'t>(
        bounds: &FrameBounds,
        raw: &[(usize, &'t usvgr::Text)],
    ) -> Vec<TextEntry<'t>> {
        let canvas = bounds.canvas();
        let elements = bounds.elements();
        raw.iter()
            .filter_map(|&(index, text)| {
                let element = &elements[index];
                if !element.painted || element.opacity() < MIN_OPACITY || element.masked {
                    return None;
                }
                element.visible_bounds()?;
                let area = match element.clip {
                    Some(clip) => clip.intersect(&canvas)?,
                    None => canvas,
                };
                let coarse = contour_reach(text.flattened())?.intersect(&area)?;
                Some(TextEntry {
                    index,
                    text,
                    area,
                    coarse,
                    ink: OnceCell::new(),
                })
            })
            .collect()
    }

    fn owner_name(bounds: &FrameBounds, index: usize) -> Option<String> {
        let elements = bounds.elements();
        elements[index]
            .owner
            .and_then(|owner| elements[owner].name())
            .map(str::to_owned)
    }

    fn text_content(text: &usvgr::Text) -> String {
        text.chunks()
            .iter()
            .map(usvgr::TextChunk::text)
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn contour_reach(group: &usvgr::Group) -> Option<Bounds> {
        group
            .children()
            .iter()
            .filter_map(|node| match node {
                usvgr::Node::Path(path) => path
                    .data()
                    .bounds()
                    .transform(path.abs_transform())
                    .map(Bounds::from),
                usvgr::Node::Image(image) => Some(image.abs_bounding_box().into()),
                usvgr::Node::Group(group) => contour_reach(group),
                _ => None,
            })
            .reduce(|a, b| a.union(&b))
    }

    fn glyph_boxes(group: &usvgr::Group, opacity: f32, area: Bounds, ink: &mut Vec<Bounds>) {
        use usvgr::tiny_skia_path::PathSegment;

        let opacity = opacity * group.opacity().get();
        for node in group.children() {
            match node {
                usvgr::Node::Path(path)
                    if path.visibility() == usvgr::Visibility::Visible
                        && opacity * paint_opacity(path.fill(), path.stroke()) >= MIN_OPACITY =>
                {
                    let transform = path.abs_transform();
                    let mut push = |points: &[usvgr::tiny_skia_path::Point]| {
                        let rect = usvgr::tiny_skia_path::Rect::from_points(points)
                            .and_then(|rect| rect.transform(transform));
                        ink.extend(rect.and_then(|rect| Bounds::from(rect).intersect(&area)));
                    };
                    let mut contour = Vec::new();
                    for segment in path.data().segments() {
                        match segment {
                            PathSegment::MoveTo(point) => {
                                if contour.len() > 1 {
                                    push(&contour);
                                }
                                contour.clear();
                                contour.push(point);
                            }
                            PathSegment::LineTo(point) => contour.push(point),
                            PathSegment::QuadTo(control, point) => {
                                contour.extend([control, point]);
                            }
                            PathSegment::CubicTo(first, second, point) => {
                                contour.extend([first, second, point]);
                            }
                            PathSegment::Close => {}
                        }
                    }
                    if contour.len() > 1 {
                        push(&contour);
                    }
                }
                usvgr::Node::Image(image) => {
                    ink.extend(Bounds::from(image.abs_bounding_box()).intersect(&area));
                }
                usvgr::Node::Group(group) => glyph_boxes(group, opacity, area, ink),
                _ => {}
            }
        }
    }

    fn ink_overlap(a: &[Bounds], b: &[Bounds]) -> Option<Bounds> {
        let mut overlap = None;
        for a in a {
            for b in b {
                if let Some(touch) = a.intersect(b)
                    && touch.width > MIN_OVERLAP
                    && touch.height > MIN_OVERLAP
                {
                    Bounds::union_into(&mut overlap, Some(touch));
                }
            }
        }
        overlap
    }

    fn text_over_text(bounds: &FrameBounds, texts: &[TextEntry<'_>], found: &mut Vec<Diagnostic>) {
        for (at, first) in texts.iter().enumerate() {
            for second in &texts[at + 1..] {
                if first.coarse.intersect(&second.coarse).is_none() {
                    continue;
                }
                if let (Some((a_reach, a_ink)), Some((b_reach, b_ink))) =
                    (first.ink(bounds), second.ink(bounds))
                    && a_reach.intersect(b_reach).is_some()
                    && let Some(overlap) = ink_overlap(a_ink, b_ink)
                {
                    found.push(Diagnostic::TextOverText {
                        a: text_content(first.text),
                        a_owner: owner_name(bounds, first.index),
                        b: text_content(second.text),
                        b_owner: owner_name(bounds, second.index),
                        bounds: overlap,
                    });
                }
            }
        }
    }

    fn text_in_zones(
        bounds: &FrameBounds,
        texts: &[TextEntry<'_>],
        zones: &[Zone],
        found: &mut Vec<Diagnostic>,
    ) {
        for entry in texts {
            for zone in zones {
                if entry.coarse.intersect(&zone.bounds).is_none() {
                    continue;
                }
                let Some((reach, ink)) = entry.ink(bounds) else {
                    continue;
                };
                if reach.intersect(&zone.bounds).is_none() {
                    continue;
                }
                if let Some(overlap) = ink_overlap(ink, &[zone.bounds]) {
                    found.push(Diagnostic::TextInZone {
                        text: text_content(entry.text),
                        owner: owner_name(bounds, entry.index),
                        zone: zone.name.clone(),
                        bounds: overlap,
                    });
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn dm_sans() -> (usvgr::Options<'static>, usvgr::fontdb::Database) {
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

        fn check_svg(svg: &str, options: &OverlapOptions) -> Vec<Diagnostic> {
            let (usvg_opts, fontdb) = dm_sans();
            let tree = usvgr::Tree::from_str(svg, &usvg_opts, &fontdb).unwrap();
            check(&tree, options)
        }

        #[test]
        fn overlapping_text_is_reported_with_owners() {
            let found = check_svg(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 800 400" width="800" height="400">
                    <g id="header"><text x="100" y="100" font-size="40">Title</text></g>
                    <text x="120" y="105" font-size="40">Date</text>
                </svg>"#,
                &OverlapOptions::default(),
            );
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(matches!(
                &found[0],
                Diagnostic::TextOverText {
                    a,
                    a_owner: Some(owner),
                    b,
                    b_owner: None,
                    ..
                } if a == "Title" && owner == "header" && b == "Date"
            ));
        }

        #[test]
        fn tight_leading_without_glyph_collision_is_clean() {
            let found = check_svg(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 800 400" width="800" height="400">
                    <text x="100" y="100" font-size="40">TITLE</text>
                    <text x="100" y="142" font-size="40">SUBTITLE</text>
                </svg>"#,
                &OverlapOptions::default(),
            );
            assert!(found.is_empty(), "{found:?}");
        }

        #[test]
        fn faded_and_invisible_spans_are_ignored() {
            let found = check_svg(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 800 400" width="800" height="400">
                    <text x="100" y="100" font-size="40">A<tspan fill-opacity="0">BCDEFGH</tspan></text>
                    <text x="190" y="100" font-size="40">Other</text>
                    <text x="100" y="100" font-size="40" opacity="0.1">Ghost</text>
                </svg>"#,
                &OverlapOptions {
                    zones: vec![Zone {
                        name: "webcam".into(),
                        bounds: Bounds::new(145., 0., 40., 400.),
                    }],
                },
            );
            assert!(found.is_empty(), "{found:?}");
        }

        #[test]
        fn text_entering_zone_is_reported() {
            let found = check_svg(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 800 400" width="800" height="400">
                    <text x="620" y="340" font-size="40">Subscribe</text>
                </svg>"#,
                &OverlapOptions {
                    zones: vec![Zone {
                        name: "webcam".into(),
                        bounds: Bounds::new(600., 280., 200., 120.),
                    }],
                },
            );
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(matches!(
                &found[0],
                Diagnostic::TextInZone { text, zone, .. } if text == "Subscribe" && zone == "webcam"
            ));
        }

        #[test]
        fn clipped_text_outside_clip_does_not_collide() {
            let found = check_svg(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 800 400" width="800" height="400">
                    <clipPath id="c"><rect x="0" y="0" width="120" height="400"/></clipPath>
                    <g clip-path="url(#c)">
                        <text x="10" y="100" font-size="40">Long clipped line</text>
                    </g>
                    <text x="160" y="100" font-size="40">Neighbour</text>
                </svg>"#,
                &OverlapOptions::default(),
            );
            assert!(found.is_empty(), "{found:?}");
        }
    }
}
