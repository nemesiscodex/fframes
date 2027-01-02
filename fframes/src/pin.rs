//! Pin any [`Svgr`] element to another element by its SVG `id` so it follows it through
//! transforms and camera moves.
//!
//! ```ignore
//! use fframes::{Edge, pin, svgr};
//!
//! svgr!(<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
//!     <g transform={camera}>
//!         <g id="subject">{subject}</g>
//!     </g>
//!     {pin(callout).to("subject", Edge::Top, 24.)}
//! </svg>)
//! ```
//!
//! Requires the `compile-time-svgtree` feature (like [`crate::Shader`]). Without it, and on
//! `wasm32`, pinned elements render where they were authored.
use crate::Svgr;

/// Which side of the target a pinned element attaches to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
    /// Element center on the target's center.
    Center,
}

/// Builder returned by [`pin`]. Call [`Self::to`] to pick the target element.
#[must_use]
#[derive(Debug, Clone)]
pub struct PinBuilder<'a> {
    id: Option<String>,
    content: Svgr<'a>,
}

/// An [`Svgr`] element pinned to another element's box, see [`pin`].
#[cfg_attr(
    any(not(feature = "compile-time-svgtree"), target_arch = "wasm32"),
    expect(dead_code, reason = "pins resolve only with compile-time-svgtree")
)]
#[must_use]
#[derive(Debug, Clone)]
pub struct Pin<'a> {
    id: Option<String>,
    content: Svgr<'a>,
    target: String,
    edge: Edge,
    gap: f32,
    along: f32,
    offset: (f32, f32),
}

/// Wraps `content` so it can be pinned to another element's bounding box with [`PinBuilder::to`].
pub fn pin<'a>(content: impl Into<Svgr<'a>>) -> PinBuilder<'a> {
    PinBuilder {
        id: None,
        content: content.into(),
    }
}

impl<'a> PinBuilder<'a> {
    /// Sets the SVG `id` of the pinned wrapper `<g>`, e.g. so other pins can target it or
    /// `frame --ids` labels it.
    pub fn id(mut self, id: impl Into<String>) -> Self {
        let id = id.into();
        self.id = (!id.is_empty()).then_some(id);
        self
    }

    /// Places the element `gap` `viewBox` units outside `edge` of the element with `id == target`,
    /// centered along that edge. The element is measured as drawn (text from its font), so it can
    /// be authored at `(0, 0)`.
    pub fn to(self, target: impl Into<String>, edge: Edge, gap: f32) -> Pin<'a> {
        Pin {
            id: self.id,
            content: self.content,
            target: target.into(),
            edge,
            gap,
            along: 0.5,
            offset: (0., 0.),
        }
    }
}

impl<'a> PinBuilder<'a> {
    /// Leaves the element where it was authored, but tells `inspect --overlaps` what it is
    /// about: it reports the element when it is more than [`About::within`] units (96 by
    /// default) from `target`, when it is shown while `target` is not, and when it covers
    /// another named element besides `target`. For callouts placed by hand.
    pub fn about(self, target: impl Into<String>) -> About<'a> {
        About {
            id: self.id,
            content: self.content,
            target: target.into(),
            within: 96.,
        }
    }
}

/// An [`Svgr`] element placed by hand whose target `inspect --overlaps` knows, see
/// [`PinBuilder::about`].
#[cfg_attr(
    any(not(feature = "compile-time-svgtree"), target_arch = "wasm32"),
    expect(dead_code, reason = "relations resolve only with compile-time-svgtree")
)]
#[must_use]
#[derive(Debug, Clone)]
pub struct About<'a> {
    id: Option<String>,
    content: Svgr<'a>,
    target: String,
    within: f32,
}

impl About<'_> {
    /// Sets the SVG `id` of the wrapper `<g>`.
    pub fn id(mut self, id: impl Into<String>) -> Self {
        let id = id.into();
        self.id = (!id.is_empty()).then_some(id);
        self
    }

    /// Largest distance in `viewBox` units between the element's nearest visible part and
    /// its target before `inspect --overlaps` reports it.
    pub fn within(mut self, within: f32) -> Self {
        self.within = within;
        self
    }
}

impl Pin<'_> {
    /// Sets the SVG `id` of the pinned wrapper `<g>`.
    pub fn id(mut self, id: impl Into<String>) -> Self {
        let id = id.into();
        self.id = (!id.is_empty()).then_some(id);
        self
    }

    /// Position along the target's edge: `0.0` at its start (left/top), `0.5` centered (default),
    /// `1.0` at its end (right/bottom).
    pub fn along(mut self, along: f32) -> Self {
        self.along = along;
        self
    }

    /// Extra translation in `viewBox` units applied after placing against the target edge.
    pub fn offset(mut self, dx: f32, dy: f32) -> Self {
        self.offset = (dx, dy);
        self
    }
}

#[cfg(all(feature = "compile-time-svgtree", not(target_arch = "wasm32")))]
impl<'a> From<Pin<'a>> for Svgr<'a> {
    fn from(pin: Pin<'a>) -> Self {
        let id = resolve::encode(&pin);
        let content = pin.content;
        crate::svgr!(<g id={id}>{content}</g>)
    }
}

#[cfg(any(not(feature = "compile-time-svgtree"), target_arch = "wasm32"))]
impl<'a> From<Pin<'a>> for Svgr<'a> {
    fn from(pin: Pin<'a>) -> Self {
        let content = pin.content;
        match pin.id {
            Some(id) => crate::svgr!(<g id={id}>{content}</g>),
            None => content,
        }
    }
}

#[cfg(all(feature = "compile-time-svgtree", not(target_arch = "wasm32")))]
impl<'a> From<About<'a>> for Svgr<'a> {
    fn from(about: About<'a>) -> Self {
        let id = resolve::encode_about(&about);
        let content = about.content;
        crate::svgr!(<g id={id}>{content}</g>)
    }
}

#[cfg(any(not(feature = "compile-time-svgtree"), target_arch = "wasm32"))]
impl<'a> From<About<'a>> for Svgr<'a> {
    fn from(about: About<'a>) -> Self {
        let content = about.content;
        match about.id {
            Some(id) => crate::svgr!(<g id={id}>{content}</g>),
            None => content,
        }
    }
}

#[cfg(all(feature = "compile-time-svgtree", not(target_arch = "wasm32")))]
pub(crate) use resolve::{has_pins, place_pins, prepare_pins};

/// What a pinned or [`About`] element in a converted frame relates to, for
/// `inspect --overlaps`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Relation {
    /// The wrapper's `id` in the converted tree: its own, or `pin:<target>` /
    /// `about:<target>` (`#2`, `#3` for more in a frame) given while relations are collected.
    pub element: String,
    pub target: String,
    /// `Some(limit)` for [`About`] elements.
    pub within: Option<f32>,
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static RELATIONS: std::cell::RefCell<Option<Vec<Relation>>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs `f` (which converts a frame) and returns the relations of the pinned and [`About`]
/// elements it placed. While it runs, wrappers without an `id` get one, so the checks can
/// name them. Empty without the `compile-time-svgtree` feature.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn collect_relations<R>(f: impl FnOnce() -> R) -> (R, Vec<Relation>) {
    let previous = RELATIONS.with(|r| r.borrow_mut().replace(Vec::new()));
    let result = f();
    let collected = RELATIONS.with(|r| std::mem::replace(&mut *r.borrow_mut(), previous));
    (result, collected.unwrap_or_default())
}

#[cfg(all(feature = "compile-time-svgtree", not(target_arch = "wasm32")))]
fn collecting_relations() -> bool {
    RELATIONS.with(|r| r.borrow().is_some())
}

#[cfg(all(feature = "compile-time-svgtree", not(target_arch = "wasm32")))]
fn push_relation(relation: Relation) {
    RELATIONS.with(|r| {
        if let Some(relations) = r.borrow_mut().as_mut() {
            relations.push(relation);
        }
    });
}

#[cfg(all(feature = "compile-time-svgtree", not(target_arch = "wasm32")))]
mod resolve {
    use std::borrow::Cow;
    use std::collections::{HashMap, HashSet};
    use std::fmt::Write as _;
    use std::sync::atomic::{AtomicBool, Ordering};

    use usvgr::svgtree::{
        AId, Attribute, EId, NestedNodeData, NestedNodeKind, SvgAttributeValue, svgrtypes,
    };

    use super::{About, Edge, Pin, Relation, collecting_relations, push_relation};
    use crate::bounds::{Bounds, FrameBounds, LookupError, MIN_OPACITY, MappedId};
    use crate::diagnostics::{self, Diagnostic};

    const PIN_PREFIX: &str = "fframes:pin ";
    const ABOUT_PREFIX: &str = "fframes:about ";

    fn is_wrapper(id: &str) -> bool {
        id.starts_with(PIN_PREFIX) || id.starts_with(ABOUT_PREFIX)
    }

    #[derive(Debug, Clone, PartialEq)]
    struct AboutSpec {
        id: Option<String>,
        target: String,
        within: f32,
    }

    pub(super) fn encode_about(about: &About<'_>) -> String {
        PINS_USED.store(true, Ordering::Relaxed);
        let id = about.id.as_deref().map_or(Cow::Borrowed(""), escape);
        format!(
            "{ABOUT_PREFIX}{id} {} {}",
            escape(&about.target),
            about.within
        )
    }

    fn decode_about(raw: &str) -> Option<AboutSpec> {
        let mut fields = raw.strip_prefix(ABOUT_PREFIX)?.split(' ');
        let id = unescape(fields.next()?)?;
        let spec = AboutSpec {
            id: (!id.is_empty()).then_some(id),
            target: unescape(fields.next()?)?,
            within: fields.next()?.parse().ok()?,
        };
        let _ = fields.next(); // optional sequence number appended by `prepare_pins`
        fields.next().is_none().then_some(spec)
    }

    /// Set once any [`Pin`] is converted to [`Svgr`]; videos without pins pay one atomic load.
    static PINS_USED: AtomicBool = AtomicBool::new(false);

    #[derive(Debug, Clone, PartialEq)]
    struct PinSpec {
        id: Option<String>,
        target: String,
        edge: Edge,
        gap: f32,
        along: f32,
        offset: (f32, f32),
    }

    fn escape(text: &str) -> Cow<'_, str> {
        if text.chars().all(char::is_alphanumeric) {
            return Cow::Borrowed(text);
        }
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            if c.is_alphanumeric() {
                out.push(c);
            } else {
                for b in c.encode_utf8(&mut [0; 4]).bytes() {
                    let _ = write!(out, "%{b:02X}");
                }
            }
        }
        Cow::Owned(out)
    }

    fn unescape(text: &str) -> Option<String> {
        if !text.contains('%') {
            return Some(text.to_owned());
        }
        let mut parts = text.split('%');
        let mut bytes = parts.next()?.as_bytes().to_vec();
        for part in parts {
            bytes.push(u8::from_str_radix(part.get(..2)?, 16).ok()?);
            bytes.extend_from_slice(&part.as_bytes()[2..]);
        }
        String::from_utf8(bytes).ok()
    }

    pub(super) fn encode(pin: &Pin<'_>) -> String {
        PINS_USED.store(true, Ordering::Relaxed);
        let id = pin.id.as_deref().map_or(Cow::Borrowed(""), escape);
        let target = escape(&pin.target);
        let (dx, dy) = pin.offset;
        format!(
            "{PIN_PREFIX}{id} {target} {:?} {} {} {dx} {dy}",
            pin.edge, pin.gap, pin.along
        )
    }

    fn decode(raw: &str) -> Option<PinSpec> {
        let mut fields = raw.strip_prefix(PIN_PREFIX)?.split(' ');
        let id = unescape(fields.next()?)?;
        let target = unescape(fields.next()?)?;
        let edge = match fields.next()? {
            "Top" => Edge::Top,
            "Bottom" => Edge::Bottom,
            "Left" => Edge::Left,
            "Right" => Edge::Right,
            "Center" => Edge::Center,
            _ => return None,
        };
        let num = |it: &mut std::str::Split<'_, char>| it.next()?.parse::<f32>().ok();
        let spec = PinSpec {
            id: (!id.is_empty()).then_some(id),
            target,
            edge,
            gap: num(&mut fields)?,
            along: num(&mut fields)?,
            offset: (num(&mut fields)?, num(&mut fields)?),
        };
        let _ = fields.next(); // optional sequence number appended by `prepare_pins`
        fields.next().is_none().then_some(spec)
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Action {
        Move { x: f32, y: f32 },
        Hide,
    }

    type Plan = HashMap<Box<str>, Action>;

    struct Wrapper {
        raw_id: Box<str>,
        spec: PinSpec,
        transform: usvgr::Transform,
        abs_transform: usvgr::Transform,
    }

    fn wrapper_id(node: &NestedNodeData<'_>) -> Option<usize> {
        if node.kind != (NestedNodeKind::Element { tag_name: EId::G }) {
            return None;
        }
        node.attrs.iter().position(|a| {
            a.name == AId::Id
                && matches!(&a.value, SvgAttributeValue::StringStorage(s) if is_wrapper(s))
        })
    }

    pub(crate) fn has_pins(nodes: &[Option<NestedNodeData<'_>>]) -> bool {
        PINS_USED.load(Ordering::Relaxed)
            && nodes.iter().flatten().any(|node| {
                node.static_hash.is_none()
                    && (wrapper_id(node).is_some() || has_pins(&node.children))
            })
    }

    fn each_pin(
        nodes: &mut [Option<NestedNodeData<'_>>],
        f: &mut impl FnMut(&mut NestedNodeData<'_>, usize),
    ) {
        for node in nodes.iter_mut().flatten() {
            // Static subtrees contain no `{}` interpolation, so no pin wrapper.
            if node.static_hash.is_some() {
                continue;
            }
            if let Some(id_idx) = wrapper_id(node) {
                f(node, id_idx);
            }
            each_pin(&mut node.children, f);
        }
    }

    /// The targets of a frame's pins, and the `id`s of its `about` wrappers that other pins
    /// target. `None` when the frame has `about` wrappers only: nothing moves, so nothing
    /// needs measuring.
    pub(crate) struct PreparedPins(Option<HashSet<String>>);

    pub(crate) struct Stash<'a>(Vec<StashOp<'a>>);

    enum StashOp<'a> {
        Enter(usize),
        Take(usize, NestedNodeData<'a>),
        Leave,
    }

    impl<'a> Stash<'a> {
        pub(crate) fn restore(self, nodes: &mut [Option<NestedNodeData<'a>>]) {
            if !self.0.is_empty() {
                restore_into(nodes, &mut self.0.into_iter());
            }
        }
    }

    fn restore_into<'a>(
        nodes: &mut [Option<NestedNodeData<'a>>],
        ops: &mut std::vec::IntoIter<StashOp<'a>>,
    ) {
        while let Some(op) = ops.next() {
            match op {
                StashOp::Enter(i) => restore_into(&mut nodes[i].as_mut().unwrap().children, ops),
                StashOp::Take(i, node) => nodes[i] = Some(node),
                StashOp::Leave => return,
            }
        }
    }

    /// Numbers pinned and `about` wrappers in document order and records the pins' targets.
    /// Returns `None` when the frame has neither, so conversion runs once.
    pub(crate) fn prepare_pins(nodes: &mut [Option<NestedNodeData<'_>>]) -> Option<PreparedPins> {
        if !PINS_USED.load(Ordering::Relaxed) {
            return None;
        }
        let (mut next, mut targets, mut pins) = (0usize, HashSet::new(), false);
        each_pin(nodes, &mut |node, id_idx| {
            if let SvgAttributeValue::StringStorage(id) = &node.attrs[id_idx].value {
                if let Some(spec) = decode(id.as_str()) {
                    targets.insert(spec.target);
                    pins = true;
                }
                node.attrs[id_idx].value = format!("{} {next}", id.as_str()).into();
                next += 1;
            }
        });
        (next > 0).then_some(PreparedPins(pins.then_some(targets)))
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Prune {
        Drop,
        Keep,
        Abort,
    }

    fn needs_full_tree(node: &NestedNodeData<'_>) -> bool {
        let NestedNodeKind::Element { tag_name } = node.kind else {
            return false;
        };
        let is_pct = |v: &SvgAttributeValue<'_>| match v {
            SvgAttributeValue::Length(l) => l.unit == svgrtypes::LengthUnit::Percent,
            SvgAttributeValue::StringStorage(s) => s.as_str().trim_end().ends_with('%'),
            _ => false,
        };
        match tag_name {
            EId::Use | EId::Style | EId::TextPath => true,
            EId::Svg => {
                let (mut w, mut h) = (false, false);
                for a in &node.attrs {
                    match a.name {
                        AId::ViewBox => return false,
                        AId::Width if !is_pct(&a.value) => w = true,
                        AId::Height if !is_pct(&a.value) => h = true,
                        _ => {}
                    }
                }
                !(w && h)
            }
            EId::ClipPath => node.attrs.iter().any(|a| {
                a.name == AId::ClipPathUnits
                    && !matches!(&a.value, SvgAttributeValue::StringStorage(s) if s.as_str() == "userSpaceOnUse")
            }),
            _ => false,
        }
    }

    fn has_abort_tag(nodes: &[Option<NestedNodeData<'_>>]) -> bool {
        nodes
            .iter()
            .flatten()
            .any(|n| needs_full_tree(n) || has_abort_tag(&n.children))
    }

    fn keep_whole(tag: EId, node: &NestedNodeData<'_>, targets: &HashSet<String>) -> bool {
        use EId::*;
        matches!(
            tag,
            Defs | ClipPath
                | Mask
                | LinearGradient
                | RadialGradient
                | Pattern
                | Marker
                | Filter
                | Symbol
                | Switch
        ) || node.attrs.iter().any(|a| match (a.name, &a.value) {
            (AId::Mask | AId::Filter | AId::Style, _) => true,
            (AId::Id, SvgAttributeValue::StringStorage(id)) => {
                let id = id.as_str();
                (tag == EId::G && id.starts_with(PIN_PREFIX))
                    || targets.contains(id)
                    || decode_about(id)
                        .and_then(|about| about.id)
                        .is_some_and(|id| targets.contains(&id))
            }
            _ => false,
        })
    }

    impl PreparedPins {
        /// Whether the frame has pins, which need a measurement pass before they are placed.
        pub(crate) fn measures(&self) -> bool {
            self.0.is_some()
        }

        /// Temporarily detaches subtrees that cannot affect any pin or target so the
        /// measurement pass converts only pins, targets, ancestors, and definitions.
        pub(crate) fn prune<'a>(&self, nodes: &mut [Option<NestedNodeData<'a>>]) -> Stash<'a> {
            let Some(targets) = &self.0 else {
                return Stash(Vec::new());
            };
            let mut ops = Vec::new();
            if prune_slice(nodes, targets, &mut ops) == Prune::Abort {
                restore_into(nodes, &mut ops.into_iter());
                return Stash(Vec::new());
            }
            Stash(ops)
        }
    }

    fn prune_slice<'a>(
        nodes: &mut [Option<NestedNodeData<'a>>],
        targets: &HashSet<String>,
        ops: &mut Vec<StashOp<'a>>,
    ) -> Prune {
        let (mut any_kept, mut to_drop) = (false, Vec::new());
        for (i, slot) in nodes.iter_mut().enumerate() {
            let Some(node) = slot.as_mut() else { continue };
            let keep = match node.kind {
                NestedNodeKind::Text(_) => Prune::Drop,
                NestedNodeKind::Element { .. } if needs_full_tree(node) => Prune::Abort,
                NestedNodeKind::Element { tag_name } if keep_whole(tag_name, node, targets) => {
                    if has_abort_tag(&node.children) {
                        Prune::Abort
                    } else {
                        Prune::Keep
                    }
                }
                NestedNodeKind::Element { .. } if node.children.is_empty() => Prune::Drop,
                NestedNodeKind::Root | NestedNodeKind::Element { .. } => {
                    let mark = ops.len();
                    ops.push(StashOp::Enter(i));
                    let res = prune_slice(&mut node.children, targets, ops);
                    if ops.len() == mark + 1 {
                        ops.pop();
                    } else {
                        ops.push(StashOp::Leave);
                    }
                    res
                }
            };
            match keep {
                Prune::Abort => return Prune::Abort,
                Prune::Keep => any_kept = true,
                Prune::Drop => to_drop.push(i),
            }
        }
        if !any_kept {
            return Prune::Drop;
        }
        for i in to_drop {
            if let Some(node) = nodes[i].take() {
                ops.push(StashOp::Take(i, node));
            }
        }
        Prune::Keep
    }

    /// Resolves all pinned wrappers against `measured` (the frame converted once, `None` when
    /// it has `about` wrappers only), writes their final `transform`/`display`, and restores
    /// each wrapper's clean user `id` (or removes `id` if none was set).
    pub(crate) fn place_pins(
        measured: Option<&usvgr::Tree>,
        nodes: &mut [Option<NestedNodeData<'_>>],
    ) {
        let plan = measured.map_or_default(plan);
        apply(&plan, nodes);
    }

    fn apply(plan: &Plan, nodes: &mut [Option<NestedNodeData<'_>>]) {
        let collecting = collecting_relations();
        let mut unnamed: HashMap<String, usize> = HashMap::new();
        each_pin(nodes, &mut |node, id_idx| {
            let SvgAttributeValue::StringStorage(raw_id) = &node.attrs[id_idx].value else {
                return;
            };
            let raw_id = raw_id.as_str().to_owned();
            let (user_id, target, within) = match decode(&raw_id) {
                Some(spec) => (spec.id, spec.target, None),
                None => match decode_about(&raw_id) {
                    Some(about) => (about.id, about.target, Some(about.within)),
                    None => return,
                },
            };
            let action = plan.get(raw_id.as_str()).copied();
            let mut user_id = user_id;
            if collecting && action != Some(Action::Hide) {
                let element = user_id.get_or_insert_with(|| {
                    let kind = if within.is_some() { "about" } else { "pin" };
                    let base = format!("{kind}:{target}");
                    let seen = unnamed.entry(base.clone()).or_default();
                    *seen += 1;
                    match *seen {
                        1 => base,
                        n => format!("{base}#{n}"),
                    }
                });
                push_relation(Relation {
                    element: element.clone(),
                    target,
                    within,
                });
            }

            let mut attrs = std::mem::take(&mut node.attrs).into_vec();
            attrs.retain(|a| {
                a.name != AId::Id
                    && (within.is_some() || (a.name != AId::Transform && a.name != AId::Display))
            });
            if let Some(id) = user_id {
                attrs.push(Attribute {
                    name: AId::Id,
                    value: id.into(),
                });
            }
            if let Some(action) = action {
                attrs.push(match action {
                    Action::Move { x, y } => Attribute {
                        name: AId::Transform,
                        value: SvgAttributeValue::Transform(svgrtypes::Transform {
                            a: 1.,
                            b: 0.,
                            c: 0.,
                            d: 1.,
                            e: f64::from(x),
                            f: f64::from(y),
                        }),
                    },
                    Action::Hide => Attribute {
                        name: AId::Display,
                        value: SvgAttributeValue::from("none"),
                    },
                });
            }
            node.attrs = attrs.into_boxed_slice();
        });
    }

    fn place(width: f32, height: f32, target: Bounds, spec: &PinSpec) -> Bounds {
        let along_x = target.x + spec.along * target.width - width / 2.;
        let along_y = target.y + spec.along * target.height - height / 2.;
        let (center_x, center_y) = target.center();
        let (x, y) = match spec.edge {
            Edge::Top => (along_x, target.y - spec.gap - height),
            Edge::Bottom => (along_x, target.bottom() + spec.gap),
            Edge::Left => (target.x - spec.gap - width, along_y),
            Edge::Right => (target.right() + spec.gap, along_y),
            Edge::Center => (center_x - width / 2., center_y - height / 2.),
        };
        Bounds::new(x + spec.offset.0, y + spec.offset.1, width, height)
    }

    type Moved = HashMap<usize, (f32, f32)>;

    fn shift(bounds: &FrameBounds, moved: &Moved, index: usize) -> (f32, f32) {
        moved
            .iter()
            .filter(|&(&pin, _)| bounds.is_within(index, pin))
            .fold((0., 0.), |(x, y), (_, (dx, dy))| (x + dx, y + dy))
    }

    fn is_shown_after(
        bounds: &FrameBounds,
        wrappers: &HashMap<usize, Wrapper>,
        moved: &Moved,
        index: usize,
    ) -> bool {
        let skip = |at: usize| wrappers.contains_key(&at);
        let Some(outermost) = moved
            .keys()
            .copied()
            .filter(|&pin| bounds.is_within(index, pin))
            .min()
        else {
            return bounds.is_shown(index, skip);
        };
        let elements = bounds.elements();
        let canvas = bounds.canvas();
        let area = match elements[outermost].clip {
            Some(clip) => clip.intersect(&canvas),
            None => Some(canvas),
        };
        let Some(area) = area else {
            return false;
        };
        let (dx, dy) = shift(bounds, moved, index);
        bounds.painted_parts(index, skip).any(|part| {
            let part = &elements[part];
            part.opacity() >= MIN_OPACITY
                && part.bounds().translate(dx, dy).intersect(&area).is_some()
        })
    }

    fn round(value: f32) -> f32 {
        let v = (value * 1000.).round() / 1000.;
        if v == 0. { 0. } else { v }
    }

    struct Pending {
        pin: usize,
        target: usize,
        after: Vec<usize>,
    }

    fn plan(tree: &usvgr::Tree) -> Plan {
        let mut wrappers: HashMap<usize, Wrapper> = HashMap::new();
        let mut order: Vec<usize> = Vec::new();
        let bounds = FrameBounds::build_with(
            tree,
            &|raw| match decode(raw) {
                Some(spec) => MappedId {
                    name: spec.id.map(Box::from),
                    exclude_from_parent: true,
                },
                None => match decode_about(raw) {
                    Some(about) => MappedId {
                        name: about.id.map(Box::from),
                        exclude_from_parent: false,
                    },
                    None => MappedId {
                        name: (!raw.is_empty()).then(|| Box::from(raw)),
                        exclude_from_parent: false,
                    },
                },
            },
            &mut |index, node| {
                if let usvgr::Node::Group(group) = node
                    && let Some(spec) = decode(group.id())
                {
                    wrappers.insert(
                        index,
                        Wrapper {
                            raw_id: group.id().into(),
                            spec,
                            transform: group.transform(),
                            abs_transform: group.abs_transform(),
                        },
                    );
                    order.push(index);
                }
            },
        );
        let elements = bounds.elements();
        let mut actions: HashMap<usize, Action> = HashMap::with_capacity(wrappers.len());
        let mut pending: Vec<Pending> = Vec::with_capacity(wrappers.len());

        for &pin in &order {
            let spec = &wrappers[&pin].spec;
            let problem = match bounds.find(&spec.target) {
                Err(LookupError::Missing) => Some(Diagnostic::PinTargetMissing {
                    id: spec.id.clone(),
                    target: spec.target.clone(),
                }),
                Err(LookupError::Ambiguous { count }) => Some(Diagnostic::PinTargetAmbiguous {
                    id: spec.id.clone(),
                    target: spec.target.clone(),
                    count,
                }),
                Ok(target) if bounds.is_within(target, pin) || bounds.is_within(pin, target) => {
                    Some(Diagnostic::PinCycle {
                        id: spec.id.clone(),
                        target: spec.target.clone(),
                    })
                }
                Ok(target) => {
                    let mut after: Vec<usize> = std::iter::once(target)
                        .chain(bounds.ancestors(target))
                        .chain(bounds.ancestors(pin))
                        .filter(|index| wrappers.contains_key(index))
                        .collect();
                    after.dedup();
                    pending.push(Pending { pin, target, after });
                    None
                }
            };
            if let Some(problem) = problem {
                diagnostics::report(problem);
                actions.insert(pin, Action::Hide);
            }
        }

        let mut moved: Moved = HashMap::new();
        loop {
            let ready = pending
                .iter()
                .position(|p| p.after.iter().all(|index| actions.contains_key(index)));
            let Some(ready) = ready else { break };
            let Pending { pin, target, .. } = pending.remove(ready);

            let target_hidden = std::iter::once(target)
                .chain(bounds.ancestors(target))
                .any(|index| actions.get(&index) == Some(&Action::Hide));
            if target_hidden || !is_shown_after(&bounds, &wrappers, &moved, target) {
                actions.insert(pin, Action::Hide);
                continue;
            }

            let body = elements[pin].bounds();
            let wrapper = &wrappers[&pin];
            let (target_dx, target_dy) = shift(&bounds, &moved, target);
            let target_box = elements[target].bounds().translate(target_dx, target_dy);
            let (body_dx, body_dy) = shift(&bounds, &moved, pin);
            let wanted = place(body.width, body.height, target_box, &wrapper.spec);
            let d = (wanted.x - (body.x + body_dx), wanted.y - (body.y + body_dy));

            let parent = wrapper
                .transform
                .invert()
                .map(|own| wrapper.abs_transform.pre_concat(own));
            let local = parent
                .and_then(|parent| {
                    let linear = usvgr::Transform::from_row(
                        parent.sx, parent.ky, parent.kx, parent.sy, 0., 0.,
                    );
                    linear.invert()
                })
                .map(|inverse| {
                    let mut point = usvgr::tiny_skia_path::Point::from_xy(d.0, d.1);
                    inverse.map_point(&mut point);
                    (
                        wrapper.transform.tx + point.x,
                        wrapper.transform.ty + point.y,
                    )
                })
                .filter(|(x, y)| x.is_finite() && y.is_finite());
            if let Some((x, y)) = local {
                moved.insert(pin, d);
                actions.insert(
                    pin,
                    Action::Move {
                        x: round(x),
                        y: round(y),
                    },
                );
            } else {
                actions.insert(pin, Action::Hide);
            }
        }

        for Pending { pin, .. } in pending {
            let spec = &wrappers[&pin].spec;
            diagnostics::report(Diagnostic::PinCycle {
                id: spec.id.clone(),
                target: spec.target.clone(),
            });
            actions.insert(pin, Action::Hide);
        }

        actions
            .into_iter()
            .filter_map(|(index, action)| Some((wrappers.remove(&index)?.raw_id, action)))
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::{Svgr, pin, svgr};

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

        fn resolve_frame(svg: Svgr<'_>) -> (usvgr::Tree, FrameBounds, Vec<Diagnostic>) {
            let (options, fontdb) = dm_sans();
            let mut cache = usvgr::Cache::default();
            let (tree, found) =
                diagnostics::collect(|| svg.into_svg_tree(&options, &mut cache, &fontdb).unwrap());
            let fb = FrameBounds::from_tree(&tree);
            (tree, fb, found)
        }

        fn pill() -> Svgr<'static> {
            svgr!(<rect x="0" y="0" width="80" height="20" fill="#111" />)
        }

        fn assert_box(fb: &FrameBounds, name: &str, expected: Bounds) {
            let actual = fb.get(name).unwrap().bounds();
            for (a, e) in actual.to_array().into_iter().zip(expected.to_array()) {
                assert!(
                    (a - e).abs() < 0.01,
                    "{name}: {actual:?}, expected {expected:?}"
                );
            }
        }

        #[test]
        fn encoding_round_trips_named_and_anonymous() {
            for id in [None, Some("pill"), Some("a \"b\" <c> & % d")] {
                let mut p = pin(pill()).to("kitchen/chef wall", Edge::Left, 34.5);
                if let Some(id) = id {
                    p = p.id(id);
                }
                p = p.along(0.35).offset(-2., 6.25);
                let encoded = encode(&p);
                assert!(!encoded.contains(['"', '<', '>', '&']), "{encoded}");
                let decoded = decode(&format!("{encoded} 7")).unwrap();
                assert_eq!(decoded.id.as_deref(), id);
                assert_eq!(decoded.target, "kitchen/chef wall");
                assert_eq!(decoded.edge, Edge::Left);
                assert_eq!(decoded.gap, 34.5);
                assert_eq!(decoded.along, 0.35);
                assert_eq!(decoded.offset, (-2., 6.25));
            }
        }

        #[test]
        fn pins_follow_scaled_target_and_strip_internal_id() {
            for (edge, expected) in [
                (Edge::Top, Bounds::new(330., 210., 80., 20.)),
                (Edge::Bottom, Bounds::new(330., 330., 80., 20.)),
                (Edge::Left, Bounds::new(230., 270., 80., 20.)),
                (Edge::Right, Bounds::new(430., 270., 80., 20.)),
                (Edge::Center, Bounds::new(330., 270., 80., 20.)),
            ] {
                let (tree, fb, found) = resolve_frame(svgr!(
                    <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                        <g transform="translate(300 200) scale(2)">
                            <rect id="chef" x="10" y="20" width="50" height="40" fill="#000" />
                        </g>
                        {pin(pill()).id("pill").to("chef", edge, 10.)}
                    </svg>
                ));
                assert_box(&fb, "pill", expected);
                assert!(found.is_empty(), "{found:?}");
                let serialized = tree.to_string(&usvgr::WriteOptions::default());
                assert!(
                    !serialized.contains(PIN_PREFIX),
                    "internal pin id leaked: {serialized}"
                );
            }

            let (_, fb, _) = resolve_frame(svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                    <g transform="translate(300 200) scale(2)">
                        <rect id="chef" x="10" y="20" width="50" height="40" fill="#000" />
                    </g>
                    {pin(pill()).id("pill").to("chef", Edge::Top, 10.).along(0.).offset(5., -3.)}
                </svg>
            ));
            assert_box(&fb, "pill", Bounds::new(285., 207., 80., 20.));
        }

        #[test]
        fn anonymous_pin_works_and_leaves_no_id() {
            let (tree, fb, found) = resolve_frame(svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                    <rect id="chef" x="320" y="240" width="100" height="80" fill="#000" />
                    {pin(svgr!(<rect id="inner" x="0" y="0" width="80" height="20" fill="#f00" />))
                        .to("chef", Edge::Top, 10.)}
                </svg>
            ));
            assert!(found.is_empty(), "{found:?}");
            assert_box(&fb, "inner", Bounds::new(330., 210., 80., 20.));
            let serialized = tree.to_string(&usvgr::WriteOptions::default());
            assert!(!serialized.contains(PIN_PREFIX), "{serialized}");
        }

        #[test]
        fn pin_inside_zoomed_camera_keeps_screen_gap() {
            let (_, fb, found) = resolve_frame(svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                    <g id="camera" transform="translate(300 200) scale(2)">
                        <rect id="chef" x="10" y="20" width="50" height="40" fill="#000" />
                        {pin(pill()).id("pill").to("chef", Edge::Top, 10.)}
                    </g>
                </svg>
            ));
            assert!(found.is_empty(), "{found:?}");
            assert_box(&fb, "pill", Bounds::new(290., 190., 160., 40.));
        }

        #[test]
        fn chains_resolve_in_dependency_order() {
            let (_, fb, found) = resolve_frame(svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                    {pin(pill()).id("c").to("b", Edge::Top, 10.)}
                    {pin(pill()).id("b").to("a", Edge::Top, 10.)}
                    {pin(pill()).id("a").to("chef", Edge::Top, 10.)}
                    <rect id="chef" x="320" y="240" width="100" height="80" fill="#000" />
                </svg>
            ));
            assert!(found.is_empty(), "{found:?}");
            assert_box(&fb, "a", Bounds::new(330., 210., 80., 20.));
            assert_box(&fb, "b", Bounds::new(330., 180., 80., 20.));
            assert_box(&fb, "c", Bounds::new(330., 150., 80., 20.));
        }

        #[test]
        fn hidden_or_missing_targets_hide_the_pin_and_report_diagnostics() {
            let (_, fb, found) = resolve_frame(svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                    <rect id="faded" x="100" y="100" width="50" height="50" fill="#000" opacity="0.1" />
                    {pin(pill()).id("on_faded").to("faded", Edge::Top, 10.)}
                    {pin(pill()).id("on_missing").to("ghost", Edge::Top, 10.)}
                </svg>
            ));
            assert_eq!(fb.get("on_faded").unwrap_err(), LookupError::Missing);
            assert_eq!(fb.get("on_missing").unwrap_err(), LookupError::Missing);
            assert_eq!(
                found,
                vec![Diagnostic::PinTargetMissing {
                    id: Some("on_missing".into()),
                    target: "ghost".into(),
                }]
            );
        }

        #[test]
        fn ambiguous_target_and_cycles_report_errors() {
            let (_, _, found) = resolve_frame(svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                    <rect id="dup" x="10" y="10" width="20" height="20" fill="#000" />
                    <rect id="dup" x="50" y="10" width="20" height="20" fill="#000" />
                    {pin(pill()).id("p").to("dup", Edge::Top, 10.)}
                    {pin(pill()).id("a").to("b", Edge::Top, 10.)}
                    {pin(pill()).id("b").to("a", Edge::Top, 10.)}
                </svg>
            ));
            assert!(found.iter().any(|d| matches!(
                d,
                Diagnostic::PinTargetAmbiguous {
                    id: Some(id),
                    target,
                    count: 2
                } if id == "p" && target == "dup"
            )));
            assert_eq!(
                found
                    .iter()
                    .filter(|d| matches!(d, Diagnostic::PinCycle { .. }))
                    .count(),
                2
            );
        }

        #[test]
        fn pruning_restores_unrelated_elements() {
            let (_, fb, found) = resolve_frame(svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                    <rect id="bg" x="0" y="0" width="1000" height="1000" fill="#222" />
                    <rect id="chef" x="320" y="240" width="100" height="80" fill="#fff" />
                    {pin(pill()).id("pill").to("chef", Edge::Top, 10.)}
                </svg>
            ));
            assert!(found.is_empty(), "{found:?}");
            assert_box(&fb, "bg", Bounds::new(0., 0., 1000., 1000.));
            assert_box(&fb, "pill", Bounds::new(330., 210., 80., 20.));
        }

        #[test]
        fn chained_pin_checks_visibility_where_target_lands() {
            let off_canvas =
                || svgr!(<rect x="-500" y="-500" width="80" height="20" fill="#f00" />);
            let (_, fb, found) = resolve_frame(svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                    <rect id="chef" x="320" y="240" width="100" height="80" fill="#000" />
                    {pin(pill()).id("a").to("b", Edge::Top, 10.)}
                    {pin(off_canvas()).id("b").to("chef", Edge::Top, 10.)}
                </svg>
            ));
            assert!(found.is_empty(), "{found:?}");
            assert_box(&fb, "b", Bounds::new(330., 210., 80., 20.));
            assert_box(&fb, "a", Bounds::new(330., 180., 80., 20.));
        }

        #[test]
        fn hidden_copy_does_not_block_visible_pin() {
            let pinned = || pin(pill()).id("pill").to("chef", Edge::Top, 10.);
            let (_, fb, found) = resolve_frame(svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                    <rect id="chef" x="320" y="240" width="100" height="80" fill="#000" />
                    <g display="none">{pinned()}</g>
                    {pinned()}
                </svg>
            ));
            assert!(found.is_empty(), "{found:?}");
            assert_box(&fb, "pill", Bounds::new(330., 210., 80., 20.));
        }

        #[test]
        fn about_stays_where_authored_and_strips_internal_id() {
            let (tree, fb, found) = resolve_frame(svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                    <rect id="chef" x="320" y="240" width="100" height="80" fill="#000" />
                    <g transform="translate(40 50)">{pin(pill()).id("note").about("chef")}</g>
                    {pin(pill()).about("chef")}
                </svg>
            ));
            assert!(found.is_empty(), "{found:?}");
            assert_box(&fb, "note", Bounds::new(40., 50., 80., 20.));
            let serialized = tree.to_string(&usvgr::WriteOptions::default());
            assert!(!serialized.contains("fframes:"), "{serialized}");
        }

        /// Converts like `inspect --overlaps` does and runs the checks.
        fn inspect_frame(svg: Svgr<'_>) -> (FrameBounds, Vec<Relation>, Vec<Diagnostic>) {
            let (options, fontdb) = dm_sans();
            let mut cache = usvgr::Cache::default();
            let ((tree, relations), mut found) = diagnostics::collect(|| {
                super::super::collect_relations(|| {
                    svg.into_svg_tree(&options, &mut cache, &fontdb).unwrap()
                })
            });
            found.extend(crate::overlaps::check_with(
                &tree,
                &crate::overlaps::OverlapOptions::default(),
                &relations,
            ));
            (FrameBounds::from_tree(&tree), relations, found)
        }

        #[test]
        fn relations_name_unnamed_wrappers_while_inspecting() {
            let (fb, relations, _) = inspect_frame(svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                    <rect id="chef" x="320" y="240" width="100" height="80" fill="#000" />
                    {pin(pill()).to("chef", Edge::Top, 10.)}
                    {pin(pill()).to("chef", Edge::Bottom, 10.)}
                    {pin(pill()).id("note").about("chef").within(500.)}
                    {pin(pill()).to("nobody", Edge::Top, 10.)}
                </svg>
            ));
            let relation = |element: &str, within| Relation {
                element: element.into(),
                target: "chef".into(),
                within,
            };
            assert_eq!(
                relations,
                [
                    relation("pin:chef", None),
                    relation("pin:chef#2", None),
                    relation("note", Some(500.)),
                ]
            );
            assert_box(&fb, "pin:chef#2", Bounds::new(330., 330., 80., 20.));
        }

        #[test]
        fn inspect_reports_drift_missing_targets_and_covered_elements() {
            let (_, _, found) = inspect_frame(svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">
                    <rect id="chef" x="320" y="240" width="100" height="80" fill="#000" />
                    <rect id="clock" x="320" y="180" width="100" height="40" fill="#00f" />
                    // Pinned over its own target: allowed. Pinned above it: covers the clock.
                    {pin(pill()).id("on-chef").to("chef", Edge::Center, 0.)}
                    {pin(pill()).id("over-clock").to("chef", Edge::Top, 30.)}
                    // 400 units right of the chef, with the default limit of 96.
                    <g transform="translate(820 260)">{pin(pill()).id("far").about("chef")}</g>
                    {pin(pill()).id("lost").about("gone")}
                </svg>
            ));
            let facts: Vec<String> = found.iter().map(ToString::to_string).collect();
            assert!(
                found.iter().any(|d| matches!(d, Diagnostic::ElementOverlap { element, other, .. } if element == "over-clock" && other == "clock")),
                "{facts:#?}"
            );
            assert!(
                !found.iter().any(|d| matches!(d, Diagnostic::ElementOverlap { element, .. } if element == "on-chef")),
                "{facts:#?}"
            );
            assert!(
                found.contains(&Diagnostic::AboutDrift {
                    element: "far".into(),
                    target: "chef".into(),
                    distance: 400.,
                    limit: 96.,
                }),
                "{facts:#?}"
            );
            assert!(
                found.contains(&Diagnostic::AboutTargetMissing {
                    element: "lost".into(),
                    target: "gone".into(),
                }),
                "{facts:#?}"
            );
        }
    }
}
