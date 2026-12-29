//! A scroll that moves by itself (SPEC §5.3): the coast after a touchpad's
//! scroll or a finger's pan that ended with a speed, as browsers on touch
//! devices have it.
//!
//! Every position here is a closed form of the time since the motion
//! began, so where it rests does not depend on when its frames fall. The
//! surface asks for a frame while one moves (surface/glide.rs), and for
//! none once all rest.

use crate::scroll::{Axis, Scroller};
use std::time::Instant;

/// Of a coast's speed, what each millisecond keeps: xterm-addon-hotty's
/// finger, and within a hundredth of Chromium's fling (e^-3.7 a second).
pub(crate) const KEPT: f64 = 0.996;
/// What a coast loses besides, CSS px per ms: it ends a coast in a finite
/// time, where the decay alone crawls. Chromium's fling curve has it (172
/// px a second).
pub(crate) const DRAG: f64 = 0.172;
/// A lift slower than this, CSS px per ms, coasts nowhere.
pub(crate) const LEAST: f64 = 0.05;
/// No coast begins faster than this, CSS px per ms: Chromium's cap.
pub(crate) const MOST: f64 = 20.9;
/// A coast that would end this many times further on, or nearer, to rest
/// on a snap position eases there instead: its first frames would not
/// have the fingers' speed.
const AIMED: f64 = 2.0;
/// An ease lasts the square root of its distance in frames of a sixtieth
/// of a second, and this many at most, as Chromium's programmatic scroll.
const EASE_FRAMES: f64 = 20.0;

/// A coast along its own direction: how far it has gone after a time,
/// from the speed it began with.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Curve {
    speed: f64,
}

impl Curve {
    /// A coast from `speed` (CSS px per ms, not negative): none from one
    /// too slow.
    pub fn new(speed: f64) -> Option<Curve> {
        (speed.is_finite() && speed >= LEAST).then(|| Curve {
            speed: speed.min(MOST),
        })
    }

    fn k() -> f64 {
        -KEPT.ln()
    }

    /// How long it moves, in milliseconds.
    pub fn duration(&self) -> f64 {
        ((self.speed + DRAG) / DRAG).ln() / Self::k()
    }

    /// How far it has gone after `ms`.
    pub fn travel(&self, ms: f64) -> f64 {
        let t = ms.clamp(0.0, self.duration());
        (self.speed + DRAG) * (1.0 - KEPT.powf(t)) / Self::k() - DRAG * t
    }

    /// How far it goes in all.
    pub fn length(&self) -> f64 {
        self.travel(self.duration())
    }
}

/// What moves one scroller along one axis.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Drive {
    /// A coast: `per` CSS pixels of the axis for each one of the curve's,
    /// its share of the direction, scaled where it ends on a snap position.
    Coast { per: f64, curve: Curve },
    /// An ease to `to` over `ms`.
    Ease { to: f64, ms: f64 },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Mover {
    pub scroller: Scroller,
    pub axis: Axis,
    from: f64,
    start: Instant,
    drive: Drive,
}

impl Mover {
    /// A coast of `scroller` along `axis` from offset `from`: `share` of
    /// `curve`'s direction is this axis's. It rests where it comes to, or
    /// on `aim`, a snap position; None if it moves nowhere.
    pub fn coast(
        scroller: Scroller,
        axis: Axis,
        from: f64,
        share: f64,
        curve: Curve,
        aim: Option<f64>,
        now: Instant,
    ) -> Option<Mover> {
        let free = share * curve.length();
        let drive = match aim {
            None if free.abs() < 0.01 => return None,
            None => Drive::Coast { per: share, curve },
            Some(aim) if (aim - from).abs() < 0.01 => return None,
            Some(aim) => {
                let by = aim - from;
                let ratio = if free.abs() < 0.01 { 0.0 } else { by / free };
                if (1.0 / AIMED..=AIMED).contains(&ratio) {
                    Drive::Coast {
                        per: by / curve.length(),
                        curve,
                    }
                } else {
                    Drive::Ease {
                        to: aim,
                        ms: ease_ms(by),
                    }
                }
            }
        };
        Some(Mover {
            scroller,
            axis,
            from,
            start: now,
            drive,
        })
    }

    /// Where it rests, however its frames fall.
    pub fn rest(&self) -> f64 {
        match self.drive {
            Drive::Coast { per, curve } => self.from + per * curve.length(),
            Drive::Ease { to, .. } => to,
        }
    }

    /// Where it is at `now`, and whether that is its rest.
    pub fn at(&self, now: Instant) -> (f64, bool) {
        let ms = now.saturating_duration_since(self.start).as_secs_f64() * 1000.0;
        match self.drive {
            Drive::Coast { per, curve } => {
                if ms >= curve.duration() {
                    (self.rest(), true)
                } else {
                    (self.from + per * curve.travel(ms), false)
                }
            }
            Drive::Ease { to, ms: all } => {
                if ms >= all {
                    (to, true)
                } else {
                    (self.from + (to - self.from) * ease(ms / all), false)
                }
            }
        }
    }
}

/// How long an ease over `by` CSS pixels lasts, in milliseconds.
fn ease_ms(by: f64) -> f64 {
    by.abs().sqrt().min(EASE_FRAMES) * 1000.0 / 60.0
}

/// CSS `ease-in-out`, cubic-bezier(0.42, 0, 0.58, 1), at `x` of its time.
fn ease(x: f64) -> f64 {
    const X1: f64 = 0.42;
    const X2: f64 = 0.58;
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let bezier = |a: f64, b: f64, t: f64| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    // The curve's x rises with t: halve the interval down to its t.
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..40 {
        let mid = (lo + hi) / 2.0;
        if bezier(X1, X2, mid) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    bezier(0.0, 1.0, (lo + hi) / 2.0)
}

/// The scrolls of a surface that move by themselves.
#[derive(Debug, Default)]
pub(crate) struct Glide {
    pub movers: Vec<Mover>,
}

impl Glide {
    pub fn moving(&self) -> bool {
        !self.movers.is_empty()
    }

    /// `scroller` is moved anew: what moved it before is over.
    pub fn replace(&mut self, scroller: Scroller, movers: impl IntoIterator<Item = Mover>) {
        self.movers.retain(|m| m.scroller != scroller);
        self.movers.extend(movers);
    }

    /// The scrollers that move, each once.
    pub fn scrollers(&self) -> Vec<Scroller> {
        let mut out: Vec<Scroller> = Vec::new();
        for m in &self.movers {
            if !out.contains(&m.scroller) {
                out.push(m.scroller);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn ms(n: f64) -> Duration {
        Duration::from_secs_f64(n / 1000.0)
    }

    #[test]
    fn a_coast_goes_as_far_as_its_speed_says_and_no_further() {
        let c = Curve::new(1.0).unwrap();
        // (v + D) / k (1 - D / (v + D)) - D T, with k = -ln 0.996.
        let k = -KEPT.ln();
        let t = ((1.0 + DRAG) / DRAG).ln() / k;
        assert!((c.duration() - t).abs() < 1e-9);
        assert!((c.length() - (1.0 / k - DRAG * t)).abs() < 1e-9);
        // About 167 px in under half a second, where Chromium's goes 181.
        assert!((c.length() - 167.0).abs() < 1.0, "{}", c.length());
        assert!((c.duration() - 479.0).abs() < 1.0, "{}", c.duration());
        assert_eq!(c.travel(c.duration() + 500.0), c.length());
        assert_eq!(c.travel(-3.0), 0.0);
    }

    #[test]
    fn a_coast_slows_all_the_way_and_ends_with_no_speed() {
        let c = Curve::new(2.5).unwrap();
        let steps: Vec<f64> = (0..=40)
            .map(|i| c.travel(c.duration() * f64::from(i) / 40.0))
            .collect();
        let by: Vec<f64> = steps.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(by.windows(2).all(|w| w[1] < w[0]), "{by:?}");
        assert!(by.iter().all(|d| *d > 0.0));
        // The first millisecond goes at the fingers' speed.
        assert!((c.travel(1.0) - 2.5).abs() < 0.02, "{}", c.travel(1.0));
        let end = c.duration();
        assert!(c.travel(end) - c.travel(end - 1.0) < 0.001);
    }

    #[test]
    fn a_lift_too_slow_coasts_nowhere_and_none_is_faster_than_the_cap() {
        assert!(Curve::new(LEAST / 2.0).is_none());
        assert!(Curve::new(f64::NAN).is_none());
        let most = Curve::new(MOST).unwrap().length();
        assert_eq!(Curve::new(MOST * 4.0).unwrap().length(), most);
    }

    #[test]
    fn where_a_coast_rests_does_not_depend_on_its_frames() {
        let t0 = Instant::now();
        let curve = Curve::new(1.8).unwrap();
        let m = Mover::coast(Scroller::Viewport, Axis::Y, 40.0, 1.0, curve, None, t0).unwrap();
        for frame in [4.0, 16.7, 33.3, 250.0] {
            let mut t = 0.0;
            let at = loop {
                t += frame;
                let (at, rest) = m.at(t0 + ms(t));
                if rest {
                    break at;
                }
            };
            assert_eq!(at, m.rest(), "frames of {frame} ms");
        }
        assert!((m.rest() - (40.0 + curve.length())).abs() < 1e-9);
    }

    #[test]
    fn a_coast_shares_its_direction_between_the_axes() {
        let t0 = Instant::now();
        let curve = Curve::new(1.0).unwrap();
        let x = Mover::coast(Scroller::Viewport, Axis::X, 0.0, 0.6, curve, None, t0).unwrap();
        let y = Mover::coast(Scroller::Viewport, Axis::Y, 0.0, -0.8, curve, None, t0).unwrap();
        for t in [10.0, 100.0, 300.0] {
            let (ax, ay) = (x.at(t0 + ms(t)).0, y.at(t0 + ms(t)).0);
            assert!((ax / ay + 0.75).abs() < 1e-9, "{ax} {ay}");
        }
        // An axis with no share does not move.
        assert!(Mover::coast(Scroller::Viewport, Axis::X, 0.0, 0.0, curve, None, t0).is_none());
    }

    #[test]
    fn a_coast_aimed_at_a_snap_position_ends_on_it() {
        let t0 = Instant::now();
        let curve = Curve::new(1.0).unwrap();
        let free = curve.length();
        // A little further than it would go: the same curve, scaled.
        let aim = 100.0 + free * 1.25;
        let m = Mover::coast(
            Scroller::Viewport,
            Axis::Y,
            100.0,
            1.0,
            curve,
            Some(aim),
            t0,
        )
        .unwrap();
        assert!(matches!(m.drive, Drive::Coast { .. }));
        assert_eq!(m.at(t0 + ms(curve.duration() + 1.0)), (m.rest(), true));
        assert!((m.rest() - aim).abs() < 1e-9);
        let half = m.at(t0 + ms(curve.duration() / 2.0)).0;
        assert!(half > 100.0 && half < aim);
        // Behind it, or far beyond: it eases there.
        for aim in [60.0, 100.0 + free * 5.0] {
            let m = Mover::coast(
                Scroller::Viewport,
                Axis::Y,
                100.0,
                1.0,
                curve,
                Some(aim),
                t0,
            )
            .unwrap();
            assert!(matches!(m.drive, Drive::Ease { .. }));
            assert_eq!(m.rest(), aim);
            let (at, rest) = m.at(t0 + ms(400.0));
            assert_eq!((at, rest), (aim, true));
        }
        // On it already: nothing moves.
        assert!(
            Mover::coast(
                Scroller::Viewport,
                Axis::Y,
                100.0,
                1.0,
                curve,
                Some(100.0),
                t0
            )
            .is_none()
        );
    }

    #[test]
    fn an_ease_is_css_ease_in_out() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert!((ease(0.5) - 0.5).abs() < 1e-6);
        // Chromium's cubic-bezier(0.42, 0, 0.58, 1) at a quarter.
        assert!((ease(0.25) - 0.1291).abs() < 0.001, "{}", ease(0.25));
        assert!((ease(0.25) + ease(0.75) - 1.0).abs() < 1e-6);
        // 100 px: ten frames of a sixtieth; never more than twenty.
        assert!((ease_ms(100.0) - 1000.0 / 6.0).abs() < 1e-9);
        assert!((ease_ms(-90000.0) - 1000.0 / 3.0).abs() < 1e-9);
    }
}
