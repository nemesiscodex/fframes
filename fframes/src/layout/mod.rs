//! The final on-screen boxes of a frame's elements.
//!
//! [`Layout::from_tree`] reads a converted frame once: every element with its exact box after
//! all transforms (text measured from the shaped font), its effective opacity, the part of it
//! left on the canvas, and the nearest named element it belongs to.
//!
//! Boxes are in the user units of the root `viewBox`, the units the `svgr!` markup is written
//! in. The renderer scales the `viewBox` to the output size separately, so a 1920x1080 `viewBox`
//! rendered at `--scale 0.5` still has a 1920 wide canvas here.
mod index;

pub use index::*;

use serde::Serialize;

/// Below this opacity a painted part is not seen: it does not widen the box of its group (a
/// fading ghost, a shadow layer, an outline drawn at 0).
pub(crate) const MIN_OPACITY: f32 = 0.2;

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

    pub fn translate(&self, dx: f32, dy: f32) -> Bounds {
        Bounds::new(self.x + dx, self.y + dy, self.width, self.height)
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
