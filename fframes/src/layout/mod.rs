//! The final on-screen boxes of a frame's elements.
//!
//! [`Layout::from_tree`] reads a converted frame once: every element with its exact box after
//! all transforms (text measured from the shaped font), its effective opacity, the part of it
//! left on the canvas, and the nearest named element it belongs to.
//!
//! Boxes are in the user units of the root `viewBox`, the units the `svgr!` markup is written
//! in. The renderer scales the `viewBox` to the output size separately, so a 1920x1080 `viewBox`
//! rendered at `--scale 0.5` still has a 1920 wide canvas here.
//!
//! # Labels
//!
//! A label pinned to an element follows it through transforms and camera moves:
//!
//! ```ignore
//! use fframes::{Edge, label};
//!
//! svgr!(<g transform={camera}>
//!     <g id="chef">{chef}</g>
//! </g>
//! // Authored anywhere: fframes moves the label so that its box sits 24 units above the
//! // chef's box, centred on it, in every frame.
//! {label("pstack", pill).pin_to("chef", Edge::Top, 24.0)})
//! ```
//!
//! Every backend converts a frame through `Svgr::into_svg_tree`. When the frame holds a pinned
//! label, it converts, measures the exact boxes, moves each label with a `translate` on its
//! wrapper and converts again, so such frames take about two conversions. If the target is not
//! in the frame or not visible, the label is not drawn. The web editor draws labels where they
//! were authored.
mod check;
mod index;
mod marks;
mod resolve;
mod role;

pub use check::*;
pub use index::*;
pub use marks::*;
#[cfg(all(feature = "compile-time-svgtree", not(target_arch = "wasm32")))]
pub(crate) use resolve::number_pins;
#[cfg(any(not(feature = "compile-time-svgtree"), target_arch = "wasm32"))]
pub(crate) use resolve::number_pins_str;
pub(crate) use resolve::{Plan, place_pins};

use serde::Serialize;

use crate::Svgr;

/// Below this opacity a painted part is not seen: it does not show a pin target, widen its
/// box or take part in the checks (a fading ghost, a shadow layer, an outline drawn at 0).
pub(crate) const MIN_OPACITY: f32 = 0.2;

/// Which side of the target a pinned label goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
    /// The label's centre on the target's centre.
    Center,
}

/// Where a pinned label goes, relative to its target's box.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Pinned {
    pub target: String,
    pub edge: Edge,
    /// Distance between the target's edge and the label, in `viewBox` units.
    pub gap: f32,
    /// Position along the edge, 0 at its start (left or top) and 1 at its end.
    pub along: f32,
    /// Added after placing, in `viewBox` units.
    pub offset: (f32, f32),
}

/// What a label is about.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "relation", rename_all = "snake_case")]
pub enum Relation {
    /// A label that belongs to nothing: still checked for covering named elements.
    Free,
    /// Moved next to its target in every frame.
    Pinned(Pinned),
    /// Stays where it was authored; `inspect --layout` reports it when it is more than
    /// `within` units from its target or the target is not on screen.
    About { target: String, within: f32 },
}

/// A label: content that names or explains another element. Becomes an [`Svgr`] with
/// `.into()` or `{label}` in `svgr!`.
#[must_use]
#[derive(Debug, Clone)]
pub struct Label<'a> {
    name: String,
    content: Svgr<'a>,
}

/// A label that follows its target, see [`Label::pin_to`].
#[must_use]
#[derive(Debug, Clone)]
pub struct Pin<'a> {
    name: String,
    content: Svgr<'a>,
    pinned: Pinned,
}

/// A label placed by hand that the checks know the target of, see [`Label::about`].
#[must_use]
#[derive(Debug, Clone)]
pub struct About<'a> {
    name: String,
    content: Svgr<'a>,
    target: String,
    within: f32,
}

/// A label named `name`: an element other labels can pin to, and that `inspect --layout`
/// checks for covering other named elements.
pub fn label<'a>(name: impl Into<String>, content: impl Into<Svgr<'a>>) -> Label<'a> {
    Label {
        name: name.into(),
        content: content.into(),
    }
}

/// A keep-clear zone: text that overlaps the box of `content` is reported by
/// `inspect --layout`, except the zone's own text (a webcam picture and its caption).
pub fn keep_clear<'a>(name: impl Into<String>, content: impl Into<Svgr<'a>>) -> Svgr<'a> {
    role::wrap(&role::Role::Zone { name: name.into() }, content.into())
}

/// How far an [`About`] label may be from its target before `inspect --layout` reports it.
const ABOUT_WITHIN: f32 = 96.;

impl<'a> Label<'a> {
    /// Moves the label so that its box is `gap` units outside `edge` of the box of the element
    /// with the `id` `target`, centred on that edge. The content is measured as drawn, text
    /// from its font, so it can be authored at `0, 0`. The pin replaces any `transform` of
    /// the wrapper; animate the label's position with [`Pin::offset`].
    pub fn pin_to(self, target: impl Into<String>, edge: Edge, gap: f32) -> Pin<'a> {
        Pin {
            name: self.name,
            content: self.content,
            pinned: Pinned {
                target: target.into(),
                edge,
                gap,
                along: 0.5,
                offset: (0., 0.),
            },
        }
    }

    /// Leaves the label where it is but tells the checks what it labels.
    pub fn about(self, target: impl Into<String>) -> About<'a> {
        About {
            name: self.name,
            content: self.content,
            target: target.into(),
            within: ABOUT_WITHIN,
        }
    }
}

impl Pin<'_> {
    /// Slides the label along the edge: 0 at its start (left or top), 1 at its end.
    pub fn along(mut self, t: f32) -> Self {
        self.pinned.along = t.clamp(0., 1.);
        self
    }

    /// Moves the label after placing it, for an entrance rise or a nudge.
    pub fn offset(mut self, dx: f32, dy: f32) -> Self {
        self.pinned.offset = (dx, dy);
        self
    }
}

impl About<'_> {
    /// The distance from the target beyond which `inspect --layout` reports the label
    /// (default 96).
    pub fn within(mut self, distance: f32) -> Self {
        self.within = distance;
        self
    }
}

impl<'a> From<Label<'a>> for Svgr<'a> {
    fn from(label: Label<'a>) -> Self {
        let role = role::Role::Label {
            name: label.name,
            relation: Relation::Free,
        };
        role::wrap(&role, label.content)
    }
}

impl<'a> From<Pin<'a>> for Svgr<'a> {
    fn from(pin: Pin<'a>) -> Self {
        let role = role::Role::Label {
            name: pin.name,
            relation: Relation::Pinned(pin.pinned),
        };
        role::wrap(&role, pin.content)
    }
}

impl<'a> From<About<'a>> for Svgr<'a> {
    fn from(about: About<'a>) -> Self {
        let role = role::Role::Label {
            name: about.name,
            relation: Relation::About {
                target: about.target,
                within: about.within,
            },
        };
        role::wrap(&role, about.content)
    }
}

/// A rectangle in the user units of the root `viewBox`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Bounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Bounds {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn left(&self) -> f32 {
        self.x
    }

    pub fn top(&self) -> f32 {
        self.y
    }

    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.width / 2., self.y + self.height / 2.)
    }

    pub fn area(&self) -> f32 {
        self.width * self.height
    }

    /// The common part, `None` when the rectangles only touch or are apart.
    pub fn intersect(&self, other: &Bounds) -> Option<Bounds> {
        let left = self.left().max(other.left());
        let top = self.top().max(other.top());
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        (right > left && bottom > top).then(|| Bounds::new(left, top, right - left, bottom - top))
    }

    /// The smallest rectangle holding both.
    pub fn union(&self, other: &Bounds) -> Bounds {
        let left = self.left().min(other.left());
        let top = self.top().min(other.top());
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        Bounds::new(left, top, right - left, bottom - top)
    }

    pub fn contains(&self, other: &Bounds) -> bool {
        self.left() <= other.left()
            && self.top() <= other.top()
            && self.right() >= other.right()
            && self.bottom() >= other.bottom()
    }

    pub fn translate(&self, dx: f32, dy: f32) -> Bounds {
        Bounds::new(self.x + dx, self.y + dy, self.width, self.height)
    }

    /// Smaller by `by` on every side, `None` when nothing is left.
    pub fn shrink(&self, by: f32) -> Option<Bounds> {
        let width = self.width - 2. * by;
        let height = self.height - 2. * by;
        (width > 0. && height > 0.).then(|| Bounds::new(self.x + by, self.y + by, width, height))
    }

    /// The shortest distance between the two rectangles, 0 when they touch or overlap.
    pub fn distance_to(&self, other: &Bounds) -> f32 {
        let dx = (other.left() - self.right())
            .max(self.left() - other.right())
            .max(0.);
        let dy = (other.top() - self.bottom())
            .max(self.top() - other.bottom())
            .max(0.);
        dx.hypot(dy)
    }

    pub(crate) fn from_rect(rect: usvgr::Rect) -> Option<Bounds> {
        let bounds = Bounds::new(rect.x(), rect.y(), rect.width(), rect.height());
        [bounds.x, bounds.y, bounds.width, bounds.height]
            .iter()
            .all(|v| v.is_finite())
            .then_some(bounds)
    }

    pub(crate) fn to_array(self) -> [f32; 4] {
        [self.x, self.y, self.width, self.height]
    }
}

#[cfg(test)]
pub(crate) mod tests {
    /// DM Sans from the repository: usvgr's default family is not on every CI runner, and
    /// text without a font has no box.
    pub(crate) fn dm_sans() -> (usvgr::Options<'static>, usvgr::fontdb::Database) {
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
        (options, fontdb)
    }
}
