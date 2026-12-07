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

/// Named element to check for covering other named elements (`inspect --check-overlap ID[:ALLOW]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElementCheck {
    /// SVG `id` of the element to watch (e.g. a callout pill, tooltip, or badge).
    pub id: String,
    /// Optional SVG `id` of a target element it is allowed to overlap.
    pub allow: Option<String>,
}

/// Configuration for [`check`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OverlapOptions {
    /// Keep-out rectangles checked against visible text glyph boxes.
    pub zones: Vec<Zone>,
    /// Named elements checked for covering other named elements by solid part boxes.
    pub elements: Vec<ElementCheck>,
}

#[cfg(not(target_arch = "wasm32"))]
pub use checker::check;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use checker::check_with;
#[cfg(all(feature = "cli", not(target_arch = "wasm32")))]
pub(crate) use checker::{checked_boxes, is_solid};

#[cfg(not(target_arch = "wasm32"))]
mod checker {
    use std::cell::OnceCell;
    use std::collections::HashMap;

    use super::{ElementCheck, OverlapOptions, Zone};
    use crate::bounds::{
        Bounds, ElementBounds, ElementKind, FrameBounds, MIN_OPACITY, paint_opacity,
    };
    use crate::diagnostics::Diagnostic;
    use crate::pin::Relation;

    /// Below this overlap size (in `viewBox` units on both axes), touching corners are noise.
    const MIN_OVERLAP: f32 = 1.;
    /// Ignore element coverage smaller than this share of the covered element's solid parts...
    const MIN_COVERED: f32 = 0.02;
    /// ...or smaller than this area in square `viewBox` units.
    const MIN_COVERED_AREA: f32 = 16.;

    /// Checks `tree` for overlapping text glyph boxes, text entering `options.zones`, and
    /// watched `options.elements` covering other named elements.
    pub fn check(tree: &usvgr::Tree, options: &OverlapOptions) -> Vec<Diagnostic> {
        check_with(tree, options, &[])
    }

    /// [`check`], plus the pinned and `about` elements of `relations`: each is checked for
    /// covering named elements other than its target, and each `about` element for being
    /// away from its target.
    pub(crate) fn check_with(
        tree: &usvgr::Tree,
        options: &OverlapOptions,
        relations: &[Relation],
    ) -> Vec<Diagnostic> {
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
        let checks: Vec<ElementCheck> = options
            .elements
            .iter()
            .cloned()
            .chain(relations.iter().map(|relation| ElementCheck {
                id: relation.element.clone(),
                allow: Some(relation.target.clone()),
            }))
            .collect();
        if !checks.is_empty() {
            element_covers(&bounds, &checks, &mut found);
        }
        about_targets(&bounds, relations, &mut found);
        found
    }

    /// Reports each shown `about` element that is further than its limit from its target, or
    /// whose target is not visible.
    fn about_targets(bounds: &FrameBounds, relations: &[Relation], found: &mut Vec<Diagnostic>) {
        let elements = bounds.elements();
        let seen = |part: usize| {
            let part = &elements[part];
            (part.opacity() >= MIN_OPACITY && !part.masked)
                .then(|| part.visible_bounds())
                .flatten()
        };
        for relation in relations {
            let Some(limit) = relation.within else {
                continue;
            };
            let Ok(element) = bounds.find(&relation.element) else {
                continue;
            };
            let parts: Vec<Bounds> = bounds
                .painted_parts(element, |_| false)
                .filter_map(seen)
                .collect();
            if parts.is_empty() {
                continue;
            }
            let target = bounds.find(&relation.target).ok().and_then(|target| {
                bounds
                    .painted_parts(target, |_| false)
                    .filter_map(seen)
                    .reduce(|a, b| a.union(&b))
            });
            let Some(target) = target else {
                found.push(Diagnostic::AboutTargetMissing {
                    element: relation.element.clone(),
                    target: relation.target.clone(),
                });
                continue;
            };
            let distance = parts
                .iter()
                .map(|part| part.distance_to(&target))
                .fold(f32::INFINITY, f32::min)
                .round();
            if distance > limit {
                found.push(Diagnostic::AboutDrift {
                    element: relation.element.clone(),
                    target: relation.target.clone(),
                    distance,
                    limit,
                });
            }
        }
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

    pub(crate) fn is_solid(part: &ElementBounds) -> bool {
        part.kind() != ElementKind::Shape || part.fill_opacity >= MIN_OPACITY
    }

    pub(crate) fn checked_boxes(
        bounds: &FrameBounds,
        watched: &HashMap<usize, Option<usize>>,
    ) -> Vec<Option<Bounds>> {
        let elements = bounds.elements();
        let mut visible = vec![None; elements.len()];
        for (index, element) in elements.iter().enumerate().rev() {
            if element.kind() != ElementKind::Group
                && element.painted
                && element.opacity() >= MIN_OPACITY
                && !element.masked
            {
                visible[index] = element.visible_bounds();
            }
            if !watched.contains_key(&index)
                && let Some(parent) = element.parent
            {
                let child = visible[index];
                Bounds::union_into(&mut visible[parent], child);
            }
        }
        visible
    }

    fn collect_solid_parts(
        bounds: &FrameBounds,
        visible: &[Option<Bounds>],
        watched: &HashMap<usize, Option<usize>>,
        root: usize,
        out: &mut Vec<Bounds>,
    ) {
        out.clear();
        let elements = bounds.elements();
        for part in bounds.painted_parts(root, |at| watched.contains_key(&at)) {
            if is_solid(&elements[part])
                && let Some(part_box) = visible[part]
            {
                out.push(part_box);
            }
        }
    }

    /// Area of the union of `rects`, counting overlapping regions once.
    fn union_area(rects: &[Bounds], xs: &mut Vec<f32>, spans: &mut Vec<(f32, f32)>) -> f32 {
        xs.clear();
        xs.extend(rects.iter().flat_map(|r| [r.x, r.right()]));
        xs.sort_by(f32::total_cmp);
        xs.dedup();
        let mut area = 0.;
        for strip in xs.windows(2) {
            let (left, right) = (strip[0], strip[1]);
            spans.clear();
            for r in rects {
                if r.x <= left && r.right() >= right {
                    spans.push((r.y, r.bottom()));
                }
            }
            spans.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut height = 0.;
            let mut reached = f32::NEG_INFINITY;
            for &(top, bottom) in spans.iter() {
                height += (bottom - top.max(reached)).max(0.);
                reached = reached.max(bottom);
            }
            area += height * (right - left);
        }
        area
    }

    fn element_covers(bounds: &FrameBounds, checks: &[ElementCheck], found: &mut Vec<Diagnostic>) {
        let mut watched: HashMap<usize, Option<usize>> = HashMap::new();
        for check in checks {
            if let Ok(index) = bounds.find(&check.id) {
                let allow = check
                    .allow
                    .as_deref()
                    .and_then(|target| bounds.find(target).ok());
                watched.insert(index, allow);
            }
        }
        if watched.is_empty() {
            return;
        }

        let elements = bounds.elements();
        let visible = checked_boxes(bounds, &watched);
        let mut in_watched = vec![false; elements.len()];
        let (mut watch_list, mut named) = (Vec::new(), Vec::new());

        for (i, element) in elements.iter().enumerate() {
            if let Some(p) = element.parent {
                in_watched[i] = in_watched[p] || watched.contains_key(&p);
            }
            let Some(box_) = visible[i] else { continue };
            if watched.contains_key(&i) {
                watch_list.push((i, box_));
                if element.name().is_some() {
                    named.push((i, box_, true));
                }
            } else if element.name().is_some() && !in_watched[i] {
                named.push((i, box_, false));
            }
        }

        let nested = |a: usize, b: usize| bounds.is_within(a, b) || bounds.is_within(b, a);
        let (mut own, mut parts, mut common, mut xs, mut spans) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());

        for (subject, body) in watch_list {
            collect_solid_parts(bounds, &visible, &watched, subject, &mut own);
            if own.is_empty() {
                continue;
            }
            let allow = watched[&subject];
            for &(other, other_bounds, other_is_watched) in &named {
                if other_bounds
                    .intersect(&body)
                    .is_none_or(|b| b.area() < MIN_COVERED_AREA)
                {
                    continue;
                }
                if (other_is_watched && other >= subject)
                    || nested(other, subject)
                    || allow.is_some_and(|t| nested(other, t))
                    || (other_is_watched
                        && watched
                            .get(&other)
                            .copied()
                            .flatten()
                            .is_some_and(|t| nested(subject, t)))
                {
                    continue;
                }
                collect_solid_parts(bounds, &visible, &watched, other, &mut parts);
                common.clear();
                common.extend(
                    parts
                        .iter()
                        .flat_map(|part| own.iter().filter_map(|b| b.intersect(part))),
                );
                let under = union_area(&common, &mut xs, &mut spans);
                if under < MIN_COVERED_AREA {
                    continue;
                }
                let total = union_area(&parts, &mut xs, &mut spans);
                if under < MIN_COVERED * total {
                    continue;
                }
                let Some(overlap) = common.iter().copied().reduce(|a, b| a.union(&b)) else {
                    continue;
                };
                found.push(Diagnostic::ElementOverlap {
                    element: elements[subject].name().unwrap_or_default().to_owned(),
                    other: elements[other].name().unwrap_or_default().to_owned(),
                    covered: under / total,
                    on_top: subject > other,
                    bounds: overlap,
                    other_bounds,
                });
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
                    ..Default::default()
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
                    ..Default::default()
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

        #[test]
        fn element_coverage_reports_share_and_respects_allow_and_lines() {
            let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
                <rect id="wall" x="0" y="0" width="1920" height="600" fill="#cba" />
                <g id="clock"><rect x="700" y="150" width="100" height="50" fill="#fff" /></g>
                <g id="chef"><rect x="730" y="170" width="90" height="30" fill="#0f0" /></g>
                <g id="pstack">
                    <rect x="730" y="170" width="90" height="30" fill="#111" />
                    <line x1="730" y1="170" x2="100" y2="100" stroke="#fff" stroke-width="2" />
                </g>
            </svg>"##;
            let found = check_svg(
                svg,
                &OverlapOptions {
                    elements: vec![ElementCheck {
                        id: "pstack".into(),
                        allow: Some("chef".into()),
                    }],
                    ..Default::default()
                },
            );
            // 70x30 of clock's 100x50 = 42%; wall is 0.2% (below 2% floor); chef is allowed.
            assert_eq!(found.len(), 1, "{found:?}");
            assert_eq!(
                found[0].to_string(),
                "element \"pstack\" covers 42% of \"clock\" by part boxes (x=730 y=170 w=70 h=30)"
            );
        }

        #[test]
        fn overlapping_parts_of_an_element_count_once() {
            let found = check_svg(
                r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 800 400" width="800" height="400">
                    <g id="pair">
                        <rect x="100" y="100" width="100" height="100" fill="#fff" />
                        <rect x="150" y="100" width="100" height="100" fill="#fff" />
                    </g>
                    <rect id="note" x="100" y="100" width="50" height="100" fill="#111" />
                </svg>"##,
                &OverlapOptions {
                    elements: vec![ElementCheck {
                        id: "note".into(),
                        allow: None,
                    }],
                    ..Default::default()
                },
            );
            assert_eq!(found.len(), 1, "{found:?}");
            let Diagnostic::ElementOverlap {
                covered, on_top, ..
            } = &found[0]
            else {
                panic!("expected ElementOverlap: {found:?}");
            };
            assert!((*covered - 1. / 3.).abs() < 1e-4, "{found:?}");
            assert!(*on_top);
        }

        #[test]
        fn element_drawn_under_other_reports_paint_order() {
            let found = check_svg(
                r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 800 400" width="800" height="400">
                    <rect id="note" x="100" y="100" width="90" height="30" fill="#111" />
                    <rect id="lamp" x="100" y="100" width="45" height="30" fill="#ff0" />
                </svg>"##,
                &OverlapOptions {
                    elements: vec![ElementCheck {
                        id: "note".into(),
                        allow: None,
                    }],
                    ..Default::default()
                },
            );
            assert_eq!(found.len(), 1, "{found:?}");
            assert_eq!(
                found[0].to_string(),
                "element \"note\" overlaps 100% of \"lamp\" by part boxes; \"lamp\" is drawn over it (x=100 y=100 w=45 h=30)"
            );
        }
    }
}
