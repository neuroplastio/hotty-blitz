//! How the parts of the hold move an element (SPEC §9.11): each one a
//! transform of what is on screen, composed in the order they began, and
//! the coast after a release.

use std::time::{Duration, Instant};

use kurbo::{Affine, Point, Vec2};

/// How much of a pinch past a limit with `bounce` shows: its ratio to the
/// limit to this power.
pub(crate) const RESISTANCE: f64 = 0.3;

/// How long the ease back to a limit takes.
const EASE: Duration = Duration::from_millis(250);

/// What is left at `now` of a factor `from` easing out to 1 since `start`,
/// none once it is there.
pub(crate) fn eased(from: f64, start: Instant, now: Instant) -> Option<f64> {
    let t = now.saturating_duration_since(start).as_secs_f64() / EASE.as_secs_f64();
    (t < 1.0).then(|| from.powf((1.0 - t).powi(3)))
}

/// A release carried on (`coast`): from the translation at the
/// release, at `velocity` (CSS px per ms), keeping `rate` of it each ms.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Coast {
    pub from: [f64; 2],
    pub velocity: [f64; 2],
    pub rate: f64,
    pub start: Instant,
}

impl Coast {
    /// Where it rests, however its frames fall.
    pub fn rest(&self) -> [f64; 2] {
        let k = -self.rate.ln();
        [0, 1].map(|i| self.from[i] + self.velocity[i] / k)
    }

    /// Where it is at `now`, and whether that is its rest: less than half a
    /// pixel was left along both axes.
    pub fn at(&self, now: Instant) -> ([f64; 2], bool) {
        let ms = now.saturating_duration_since(self.start).as_secs_f64() * 1000.0;
        let kept = self.rate.powf(ms);
        let k = -self.rate.ln();
        if self.velocity.iter().all(|v| (v * kept / k).abs() < 0.5) {
            return (self.rest(), true);
        }
        (
            [0, 1].map(|i| self.from[i] + self.velocity[i] * (1.0 - kept) / k),
            false,
        )
    }
}

/// One wheel over an element with `data-wheel="move"`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum WheelOp {
    /// A scroll: the content goes the other way.
    Pan([f64; 2]),
    /// Ctrl with the wheel: scaled by `by` about `at`, from the top left
    /// of the element's box before the host moved it.
    Zoom { at: Point, by: f64 },
}

/// The parts' transforms composed, in CSS pixels from the top left of the
/// element's box as it is without them.
pub(crate) struct Composed {
    pub transform: Affine,
    pub scale: f64,
    pub rotation: f64,
    /// The point the last gesture or zoom turned about:
    /// `--hotty-origin-x` and `-y`.
    pub origin: Option<Point>,
}

impl Default for Composed {
    fn default() -> Self {
        Composed {
            transform: Affine::IDENTITY,
            scale: 1.0,
            rotation: 0.0,
            origin: None,
        }
    }
}

impl Composed {
    pub fn pan(&mut self, by: [f64; 2]) {
        self.transform = Affine::translate(Vec2::new(by[0], by[1])) * self.transform;
    }

    /// Scaled and turned (degrees) about `pivot`, a point on screen.
    pub fn turn(&mut self, pivot: Point, scale: f64, rotation: f64) {
        self.origin = Some(pivot);
        self.scale *= scale;
        self.rotation += rotation;
        let about = Affine::translate(pivot.to_vec2())
            * Affine::rotate(rotation.to_radians())
            * Affine::scale(scale)
            * Affine::translate(-pivot.to_vec2());
        self.transform = about * self.transform;
    }

    /// Scaled by `by` about `at`, a point on screen, which is not written
    /// as the origin: where a snap settles a zoom.
    pub fn settle(&mut self, at: Point, by: f64) {
        let origin = self.origin;
        self.turn(at, by, 0.0);
        self.origin = origin.or(self.origin);
    }

    /// The translation that goes with the scale and rotation about
    /// [`Composed::origin`].
    pub fn translate(&self) -> [f64; 2] {
        let at = self.origin.unwrap_or(Point::ZERO);
        let t = self.transform * at - at;
        [t.x, t.y]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_coast_rests_where_its_velocity_says() {
        let c = Coast {
            from: [10.0, 0.0],
            velocity: [1.0, 0.0],
            rate: 0.99,
            start: Instant::now(),
        };
        let rest = c.rest();
        assert!((rest[0] - (10.0 + 99.4992)).abs() < 1e-3, "{rest:?}");
        let (at, done) = c.at(c.start + Duration::from_millis(100));
        assert!(!done && at[0] > 70.0 && at[0] < rest[0], "{at:?}");
        assert_eq!(c.at(c.start + Duration::from_secs(1)), (rest, true));
    }

    #[test]
    fn a_zoom_keeps_its_pivot_where_it_is() {
        let mut m = Composed::default();
        m.pan([30.0, 0.0]);
        m.turn(Point::new(50.0, 20.0), 2.0, 0.0);
        assert_eq!(m.origin, Some(Point::new(50.0, 20.0)));
        // What is at the pivot stays there, and the pan is scaled about it.
        assert_eq!(m.translate(), [60.0, 0.0]);
        // A second about another point: nothing already shown moves.
        let before = m.transform * Point::new(0.0, 0.0);
        m.turn(before, 3.0, 0.0);
        assert_eq!(m.transform * Point::ZERO, before);
    }
}
