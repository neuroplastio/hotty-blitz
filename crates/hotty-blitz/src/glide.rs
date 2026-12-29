//! A scroll that moves by itself (SPEC §5.3): the coast after a touchpad's
//! scroll or a finger's pan that ended with a speed, and the band, the
//! content shown past an edge where such a scroll stops, with a resistance
//! that grows, until it springs back; as browsers on touch devices have
//! them. And the smooth scroll of CSS `scroll-behavior`: the program's
//! scroll or a key's that goes to its target over a short time, as
//! Chromium times it; and a wheel's notch that does, where the document
//! asks for it.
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
/// How hard the content resists past an edge: iOS's rubber band.
pub(crate) const RESIST: f64 = 0.55;
/// The spring that takes a band back, its angular frequency per ms. It is
/// critically damped: it comes back once and does not wobble.
pub(crate) const SPRING: f64 = 0.012;
/// A band this near its edge (CSS px), and slow, is at rest.
const BAND_REST: f64 = 0.3;
/// No coast throws a band further than this much of the port's length.
const THROW: f64 = 0.5;
/// An ease to a snap position lasts the square root of its distance in
/// frames, and this many at most.
const EASE_FRAMES: f64 = 20.0;
/// The frame the eases are counted in, in ms: Chromium counts its scroll
/// animations in sixtieths of a second, whatever the display's rate.
const FRAME: f64 = 1000.0 / 60.0;
/// CSS `ease-in-out`: an ease to a snap position, and a key's smooth
/// scroll (Chromium's for the user's scrolls).
const EASE: [f64; 4] = [0.42, 0.0, 0.58, 1.0];
/// The program's smooth scroll: Chromium's curve for it on the desktop.
const PROGRAM: [f64; 4] = [0.4, 0.0, 0.0, 1.0];
/// The program's smooth scroll lasts the square root of its distance in
/// frames, and this many at most: a second and a half, Chromium's.
const PROGRAM_FRAMES: f64 = 90.0;
/// A key's smooth scroll lasts this many frames, whatever its distance:
/// Chromium's, 150 ms.
const KEY_FRAMES: f64 = 9.0;
/// A notch's smooth scroll lasts fewer frames the further it goes, one
/// less for every `WHEEL_PER` CSS pixels from `WHEEL_FRAMES`, between
/// `WHEEL_LEAST` and `WHEEL_MOST`: Chromium's, 200 ms up to 120 px and
/// 100 ms from 480 px.
const WHEEL_FRAMES: f64 = 14.0;
const WHEEL_PER: f64 = 60.0;
const WHEEL_LEAST: f64 = 6.0;
const WHEEL_MOST: f64 = 12.0;
/// A smooth scroll that takes a moving one over lasts no longer than this
/// many times what its distance takes at the speed it has, so that a near
/// target does not slow it to a crawl first: Chromium's.
const CARRIED: f64 = 2.5;

/// Who asks for a smooth scroll: each is timed as Chromium times it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pace {
    /// The program's `reveal` or `scroll`, or the focus brought into view.
    Program,
    /// A key that scrolls.
    Key,
    /// A wheel's notch, where the document asks for it
    /// (`--hotty-wheel-behavior`).
    Wheel,
}

impl Pace {
    /// How long a scroll by `by` CSS pixels lasts, in ms.
    fn ms(self, by: f64) -> f64 {
        match self {
            Pace::Program => by.abs().sqrt().min(PROGRAM_FRAMES) * FRAME,
            Pace::Key => KEY_FRAMES * FRAME,
            Pace::Wheel => {
                (WHEEL_FRAMES - by.abs() / WHEEL_PER).clamp(WHEEL_LEAST, WHEEL_MOST) * FRAME
            }
        }
    }

    fn curve(self) -> [f64; 4] {
        match self {
            Pace::Program => PROGRAM,
            Pace::Key | Pace::Wheel => EASE,
        }
    }
}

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

    /// Its speed after `ms`, CSS px per ms: none once it is over.
    pub fn speed(&self, ms: f64) -> f64 {
        if ms >= self.duration() {
            return 0.0;
        }
        (self.speed + DRAG) * KEPT.powf(ms.max(0.0)) - DRAG
    }
}

/// What moves one scroller along one axis.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Drive {
    /// A coast: `per` CSS pixels of the axis for each one of the curve's,
    /// its share of the direction, scaled where it ends on a snap position.
    Coast { per: f64, curve: Curve },
    /// An ease to `to` over `ms`, along the cubic Bézier `curve` (x1, y1,
    /// x2, y2, as CSS writes one).
    Ease { to: f64, ms: f64, curve: [f64; 4] },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Mover {
    pub scroller: Scroller,
    pub axis: Axis,
    from: f64,
    start: Instant,
    drive: Drive,
    /// Who asked for it, if it is a smooth scroll; none for a coast.
    pace: Option<Pace>,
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
                        curve: EASE,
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
            pace: None,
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
            Drive::Ease { to, ms: all, curve } => {
                if ms >= all {
                    (to, true)
                } else {
                    (
                        self.from + (to - self.from) * ease(curve, ms / all).0,
                        false,
                    )
                }
            }
        }
    }

    /// A smooth scroll of `scroller` along `axis` from offset `from` to
    /// `to`, timed as `pace` says. `speed` (CSS px per ms) is how fast the
    /// offset moves already, by a smooth scroll or a coast this one takes
    /// over: it goes on from that speed, as Chromium's does. None if it is
    /// there already.
    pub fn smooth(
        scroller: Scroller,
        axis: Axis,
        (from, to): (f64, f64),
        speed: f64,
        pace: Pace,
        now: Instant,
    ) -> Option<Mover> {
        let by = to - from;
        if by.abs() < 0.01 {
            return None;
        }
        let (mut ms, mut curve) = (pace.ms(by), pace.curve());
        if speed.abs() > 1e-6 {
            // Towards the target already: no longer than its speed takes.
            let bound = by / speed * CARRIED;
            if bound > 0.0 {
                ms = ms.min(bound);
            }
            // The curve leaves its start at the speed it has.
            let slope = (speed * ms / by).clamp(-1000.0, 1000.0);
            curve[1] = curve[0] * slope;
        }
        Some(Mover {
            scroller,
            axis,
            from,
            start: now,
            drive: Drive::Ease { to, ms, curve },
            pace: Some(pace),
        })
    }

    /// Whether it is a coast: what a gesture left, which an edge stops,
    /// also where it eases to a snap position.
    pub fn coasts(&self) -> bool {
        self.pace.is_none()
    }

    /// Whether it is a wheel's notches': the next notch adds to its
    /// target, where any other scroll of the user's stops it.
    pub fn wheels(&self) -> bool {
        self.pace == Some(Pace::Wheel)
    }
}

impl Mover {
    /// How fast it moves at `now`, CSS px per ms: for the band a coast
    /// throws at an edge, and for the smooth scroll that takes it over.
    pub fn speed(&self, now: Instant) -> f64 {
        let ms = now.saturating_duration_since(self.start).as_secs_f64() * 1000.0;
        match self.drive {
            Drive::Coast { per, curve } => per * curve.speed(ms),
            Drive::Ease { ms: all, .. } if ms >= all => 0.0,
            Drive::Ease { to, ms: all, curve } => (to - self.from) / all * ease(curve, ms / all).1,
        }
    }
}

/// How far the content shows past its edge for `raw` CSS pixels of the
/// hand's travel there, in a port `port` long: less the further it is, and
/// never as far as the port is long.
pub(crate) fn resisted(raw: f64, port: f64) -> f64 {
    if port <= 0.0 || raw == 0.0 {
        return 0.0;
    }
    raw.signum() * (1.0 - 1.0 / (raw.abs() * RESIST / port + 1.0)) * port
}

/// The hand's travel that shows the content `shown` past its edge:
/// [`resisted`] the other way, for a hand that takes a band over.
pub(crate) fn unresisted(shown: f64, port: f64) -> f64 {
    if port <= 0.0 || shown == 0.0 {
        return 0.0;
    }
    let part = (shown.abs() / port).min(0.999);
    shown.signum() * (1.0 / (1.0 - part) - 1.0) * port / RESIST
}

/// A scroller's content shown past an edge along one axis: positive past
/// its end, negative before its start. It is only shown: the offset stays
/// in its range.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Band {
    pub scroller: Scroller,
    pub axis: Axis,
    /// The port's length along the axis, which the hand's travel is
    /// resisted against.
    port: f64,
    state: Stretch,
}

#[derive(Clone, Copy, Debug)]
enum Stretch {
    /// Under the hand: its travel past the edge.
    Held { raw: f64 },
    /// Let go, or thrown by a coast: from `from` at `speed` (CSS px per
    /// ms) at `start`.
    Sprung {
        from: f64,
        speed: f64,
        start: Instant,
    },
}

impl Band {
    /// A band under the hand, with no travel yet.
    pub fn held(scroller: Scroller, axis: Axis, port: f64) -> Band {
        Band {
            scroller,
            axis,
            port,
            state: Stretch::Held { raw: 0.0 },
        }
    }

    /// The band a coast throws as it reaches the edge at `speed`.
    pub fn thrown(scroller: Scroller, axis: Axis, port: f64, speed: f64, now: Instant) -> Band {
        // A critically damped spring goes speed / (e ω) far from its rest.
        let most = THROW * port * SPRING * std::f64::consts::E;
        Band {
            scroller,
            axis,
            port,
            state: Stretch::Sprung {
                from: 0.0,
                speed: speed.clamp(-most, most),
                start: now,
            },
        }
    }

    pub fn is_held(&self) -> bool {
        matches!(self.state, Stretch::Held { .. })
    }

    /// How far past the edge it shows at `now`.
    pub fn at(&self, now: Instant) -> f64 {
        match self.state {
            Stretch::Held { raw } => resisted(raw, self.port),
            Stretch::Sprung { from, speed, start } => {
                let t = now.saturating_duration_since(start).as_secs_f64() * 1000.0;
                (from + (speed + SPRING * from) * t) * (-SPRING * t).exp()
            }
        }
    }

    fn speed(&self, now: Instant) -> f64 {
        match self.state {
            Stretch::Held { .. } => 0.0,
            Stretch::Sprung { from, speed, start } => {
                let t = now.saturating_duration_since(start).as_secs_f64() * 1000.0;
                let b = speed + SPRING * from;
                (b - SPRING * (from + b * t)) * (-SPRING * t).exp()
            }
        }
    }

    /// Whether it is back at its edge at `now`: let go, near and slow.
    pub fn rests(&self, now: Instant) -> bool {
        !self.is_held()
            && self.at(now).abs() < BAND_REST
            && self.speed(now).abs() < BAND_REST * SPRING
    }

    /// The hand moves it by `by` CSS pixels at `now`, taking it over where
    /// it is. Returns what is left of `by` once the hand has brought it
    /// back to its edge, which scrolls: the band is then at no travel.
    pub fn pull(&mut self, by: f64, now: Instant) -> f64 {
        let raw = match self.state {
            Stretch::Held { raw } => raw,
            Stretch::Sprung { .. } => unresisted(self.at(now), self.port),
        };
        let next = raw + by;
        if raw != 0.0 && next * raw <= 0.0 {
            self.state = Stretch::Held { raw: 0.0 };
            return next;
        }
        self.state = Stretch::Held { raw: next };
        0.0
    }

    /// Whether the hand holds it at no travel: there is nothing of it.
    pub fn slack(&self) -> bool {
        matches!(self.state, Stretch::Held { raw } if raw == 0.0)
    }

    /// The hand lands on it at `now`, and holds it where it is.
    pub fn hold(&mut self, now: Instant) {
        if !self.is_held() {
            self.state = Stretch::Held {
                raw: unresisted(self.at(now), self.port),
            };
        }
    }

    /// The hand lets it go at `now`: it springs back.
    pub fn release(&mut self, now: Instant) {
        if let Stretch::Held { raw } = self.state {
            self.state = Stretch::Sprung {
                from: resisted(raw, self.port),
                speed: 0.0,
                start: now,
            };
        }
    }
}

/// How long an ease over `by` CSS pixels lasts, in milliseconds.
fn ease_ms(by: f64) -> f64 {
    by.abs().sqrt().min(EASE_FRAMES) * FRAME
}

/// The cubic Bézier `curve` (x1, y1, x2, y2) at `x` of its time: how much
/// of the way is done, and how steep it is there (1 is the whole way in
/// the whole time).
fn ease([x1, y1, x2, y2]: [f64; 4], x: f64) -> (f64, f64) {
    if x <= 0.0 {
        return (0.0, if x1 > 0.0 { y1 / x1 } else { 0.0 });
    }
    if x >= 1.0 {
        return (1.0, 0.0);
    }
    let bezier = |a: f64, b: f64, t: f64| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    let slope = |a: f64, b: f64, t: f64| {
        let u = 1.0 - t;
        3.0 * u * u * a + 6.0 * u * t * (b - a) + 3.0 * t * t * (1.0 - b)
    };
    // The curve's x rises with t: halve the interval down to its t.
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..40 {
        let mid = (lo + hi) / 2.0;
        if bezier(x1, x2, mid) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let t = (lo + hi) / 2.0;
    let dx = slope(x1, x2, t);
    let steep = if dx > 1e-9 {
        slope(y1, y2, t) / dx
    } else {
        0.0
    };
    (bezier(y1, y2, t), steep)
}

/// The scrolls of a surface that move by themselves.
#[derive(Debug, Default)]
pub(crate) struct Glide {
    pub movers: Vec<Mover>,
    /// What is shown past an edge: one band at most for a scroller's axis.
    pub bands: Vec<Band>,
}

impl Glide {
    /// Whether an offset moves by itself.
    pub fn moving(&self) -> bool {
        !self.movers.is_empty()
    }

    /// Whether anything wants a frame by itself: an offset that moves, or
    /// a band springing back. A band under the hand moves with the hand.
    pub fn playing(&self) -> bool {
        self.moving() || self.bands.iter().any(|b| !b.is_held())
    }

    pub fn band(&mut self, scroller: Scroller, axis: Axis) -> Option<&mut Band> {
        self.bands
            .iter_mut()
            .find(|b| b.scroller == scroller && b.axis == axis)
    }

    /// How far `scroller`'s content shows past its edges at `now`, across
    /// and down.
    pub fn shown(&self, scroller: Scroller, now: Instant) -> (f64, f64) {
        let along = |axis| {
            self.bands
                .iter()
                .find(|b| b.scroller == scroller && b.axis == axis)
                .map_or(0.0, |b| b.at(now))
        };
        (along(Axis::X), along(Axis::Y))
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
    fn a_band_resists_more_the_further_it_is_and_never_a_ports_length() {
        let port = 400.0;
        // iOS's: (1 - 1 / (x 0.55 / d + 1)) d.
        assert!(
            (resisted(100.0, port) - (1.0 - 1.0 / (100.0 * 0.55 / port + 1.0)) * port).abs() < 1e-9
        );
        let shown: Vec<f64> = [50.0, 100.0, 200.0, 400.0, 4000.0, 4e6]
            .iter()
            .map(|raw| resisted(*raw, port))
            .collect();
        assert!(shown.windows(2).all(|w| w[1] > w[0]), "{shown:?}");
        assert!(shown.iter().all(|s| *s < port));
        // The first pixels go nearly with the hand, then less and less.
        assert!(resisted(1.0, port) > 0.5 && resisted(1.0, port) < 0.56);
        assert!((shown[1] - shown[0]) / 50.0 > (shown[2] - shown[1]) / 100.0);
        assert_eq!(resisted(-100.0, port), -resisted(100.0, port));
        assert_eq!(resisted(0.0, port), 0.0);
        for raw in [-300.0, -2.0, 7.0, 150.0, 900.0] {
            assert!(
                (unresisted(resisted(raw, port), port) - raw).abs() < 1e-6,
                "{raw}"
            );
        }
    }

    #[test]
    fn a_band_let_go_springs_back_once_and_rests() {
        let t0 = Instant::now();
        let mut b = Band::held(Scroller::Viewport, Axis::Y, 400.0);
        assert_eq!(b.pull(200.0, t0), 0.0);
        let far = b.at(t0);
        assert_eq!(far, resisted(200.0, 400.0));
        assert!(!b.rests(t0 + ms(5000.0)), "held, it stays");
        b.release(t0);
        let at: Vec<f64> = (0..=80)
            .map(|i| b.at(t0 + ms(f64::from(i) * 10.0)))
            .collect();
        assert_eq!(at[0], far);
        // Back all the way, never past the edge to the other side.
        assert!(at.windows(2).all(|w| w[1] < w[0]), "{at:?}");
        assert!(at.iter().all(|x| *x >= 0.0));
        assert!(!b.rests(t0 + ms(100.0)));
        assert!(b.rests(t0 + ms(800.0)), "{}", at[80]);
    }

    #[test]
    fn a_coast_throws_a_band_by_the_speed_it_has_left() {
        let t0 = Instant::now();
        let peak = |speed: f64| {
            let b = Band::thrown(Scroller::Viewport, Axis::Y, 600.0, speed, t0);
            assert_eq!(b.at(t0), 0.0);
            assert!(!b.rests(t0));
            let at: Vec<f64> = (0..=200)
                .map(|i| b.at(t0 + ms(f64::from(i) * 5.0)))
                .collect();
            // Out and back: one turn, and none past the edge.
            let top = at.iter().cloned().fold(0.0, f64::max);
            let turn = at.iter().position(|x| *x == top).unwrap();
            assert!(at[..=turn].windows(2).all(|w| w[1] >= w[0]));
            assert!(at[turn..].windows(2).all(|w| w[1] <= w[0]));
            assert!(at.iter().all(|x| *x >= 0.0));
            assert!(b.rests(t0 + ms(1500.0)));
            top
        };
        // speed / (e ω) at 1 / ω.
        assert!((peak(1.0) - 1.0 / (std::f64::consts::E * SPRING)).abs() < 0.5);
        assert!(peak(2.0) > peak(1.0) * 1.9);
        // Never more than half the port.
        assert!((peak(50.0) - 300.0).abs() < 1.0, "{}", peak(50.0));
        let back = Band::thrown(Scroller::Viewport, Axis::Y, 600.0, -1.0, t0);
        assert!((back.at(t0 + ms(83.0)) + peak(1.0)).abs() < 0.5);
    }

    #[test]
    fn a_hand_takes_a_band_over_where_it_is_and_brings_it_back() {
        let t0 = Instant::now();
        let mut b = Band::held(Scroller::Viewport, Axis::Y, 400.0);
        b.pull(120.0, t0);
        b.release(t0);
        let t1 = t0 + ms(60.0);
        let shown = b.at(t1);
        assert!(shown > 0.0 && shown < resisted(120.0, 400.0));
        // The hand lands: it stays where it is shown.
        b.hold(t1);
        assert!((b.at(t1 + ms(500.0)) - shown).abs() < 1e-6);
        // Back towards the content: the band first, then the scroll.
        let raw = unresisted(shown, 400.0);
        assert_eq!(b.pull(-raw / 2.0, t1), 0.0);
        assert!(b.at(t1) > 0.0 && b.at(t1) < shown);
        let left = b.pull(-raw, t1);
        assert!((left + raw / 2.0).abs() < 1e-6, "{left}");
        assert!(b.slack());
        assert_eq!(b.at(t1), 0.0);
    }

    #[test]
    fn a_coasts_speed_is_its_curves() {
        let c = Curve::new(2.0).unwrap();
        assert!((c.speed(0.0) - 2.0).abs() < 1e-9);
        assert!((c.speed(100.0) - ((2.0 + DRAG) * KEPT.powf(100.0) - DRAG)).abs() < 1e-9);
        assert_eq!(c.speed(c.duration() + 1.0), 0.0);
        let t0 = Instant::now();
        let m = Mover::coast(Scroller::Viewport, Axis::Y, 0.0, -1.0, c, None, t0).unwrap();
        assert!((m.speed(t0) + 2.0).abs() < 1e-9);
    }

    #[test]
    fn an_ease_is_css_ease_in_out() {
        let e = |x| ease(EASE, x).0;
        assert_eq!(e(0.0), 0.0);
        assert_eq!(e(1.0), 1.0);
        assert!((e(0.5) - 0.5).abs() < 1e-6);
        // Chromium's cubic-bezier(0.42, 0, 0.58, 1) at a quarter.
        assert!((e(0.25) - 0.1291).abs() < 0.001, "{}", e(0.25));
        assert!((e(0.25) + e(0.75) - 1.0).abs() < 1e-6);
        // It starts and ends with no speed, and is fastest half-way.
        assert_eq!(ease(EASE, 0.0).1, 0.0);
        assert!(ease(EASE, 0.999).1 < 0.01);
        assert!((ease(EASE, 0.5).1 - 1.5 / 0.87).abs() < 1e-6);
        // 100 px: ten frames of a sixtieth; never more than twenty.
        assert!((ease_ms(100.0) - 1000.0 / 6.0).abs() < 1e-9);
        assert!((ease_ms(-90000.0) - 1000.0 / 3.0).abs() < 1e-9);
    }

    fn smooth(from: f64, to: f64, speed: f64, pace: Pace, now: Instant) -> Mover {
        Mover::smooth(Scroller::Viewport, Axis::Y, (from, to), speed, pace, now).unwrap()
    }

    #[test]
    fn a_smooth_scroll_is_timed_as_chromium_times_it() {
        let t0 = Instant::now();
        // The program's: 900 px in thirty frames of a sixtieth, along
        // cubic-bezier(0.4, 0, 0, 1), which is most of the way at half time.
        let m = smooth(100.0, 1000.0, 0.0, Pace::Program, t0);
        assert_eq!(m.at(t0), (100.0, false));
        assert!(!m.at(t0 + ms(499.0)).1);
        assert_eq!(m.at(t0 + ms(501.0)), (1000.0, true));
        let half = m.at(t0 + ms(250.0)).0;
        assert!((half - (100.0 + 900.0 * 0.861)).abs() < 5.0, "{half}");
        let mut last = 100.0;
        for t in 1..=500 {
            let at = m.at(t0 + ms(f64::from(t))).0;
            assert!(at >= last && at <= 1000.0, "{t} ms: {at} after {last}");
            last = at;
        }
        // However far: a second and a half.
        let far = smooth(0.0, -20000.0, 0.0, Pace::Program, t0);
        assert!(!far.at(t0 + ms(1499.0)).1);
        assert_eq!(far.at(t0 + ms(1501.0)), (-20000.0, true));
        // A key's: 150 ms whatever the distance, ease-in-out.
        for by in [40.0, 700.0] {
            let k = smooth(0.0, by, 0.0, Pace::Key, t0);
            assert!((k.at(t0 + ms(75.0)).0 - by / 2.0).abs() < 1e-6);
            assert!(!k.at(t0 + ms(149.0)).1);
            assert_eq!(k.at(t0 + ms(151.0)), (by, true));
        }
        // Nowhere to go: none.
        let none = Mover::smooth(
            Scroller::Viewport,
            Axis::Y,
            (5.0, 5.004),
            0.0,
            Pace::Key,
            t0,
        );
        assert!(none.is_none());
    }

    #[test]
    fn a_smooth_scroll_that_takes_a_moving_one_over_goes_on_at_its_speed() {
        let t0 = Instant::now();
        let a = smooth(0.0, 700.0, 0.0, Pace::Key, t0);
        let t1 = t0 + ms(75.0);
        let (at, v) = (a.at(t1).0, a.speed(t1));
        // Half-way it is at its fastest: 1.72 times its mean speed.
        assert!((v - 700.0 / 150.0 * 1.5 / 0.87).abs() < 1e-6, "{v}");
        // A target further on: from where it is, at the speed it has.
        let b = smooth(at, 1400.0, v, Pace::Key, t1);
        assert!((b.speed(t1) - v).abs() < 1e-6);
        assert!((b.at(t1 + ms(1.0)).0 - at - v).abs() < v * 0.05);
        assert_eq!(b.rest(), 1400.0);
        assert_eq!(b.at(t1 + ms(151.0)), (1400.0, true));
        let mut last = at;
        for t in 1..=150 {
            let x = b.at(t1 + ms(f64::from(t))).0;
            assert!(x > last, "{t} ms: no stall, {x} after {last}");
            last = x;
        }
        // A target near by: no longer than two and a half times what the
        // distance takes at that speed.
        let c = smooth(at, at + 10.0, v, Pace::Key, t1);
        let bound = 10.0 / v * 2.5;
        assert!(!c.at(t1 + ms(bound - 0.5)).1);
        assert_eq!(c.at(t1 + ms(bound + 0.01)), (at + 10.0, true));
        // A target behind it: it goes on a little, turns and comes back,
        // in a key's time.
        let d = smooth(at, 0.0, v, Pace::Key, t1);
        assert!((d.speed(t1) - v).abs() < 1e-6);
        assert!(d.at(t1 + ms(2.0)).0 > at);
        assert!(d.at(t1 + ms(100.0)).0 < at);
        assert_eq!(d.at(t1 + ms(151.0)), (0.0, true));
        // A coast taken over gives its speed the same way.
        let coast = Mover::coast(
            Scroller::Viewport,
            Axis::Y,
            0.0,
            1.0,
            Curve::new(2.0).unwrap(),
            None,
            t0,
        )
        .unwrap();
        let v = coast.speed(t1);
        let e = smooth(coast.at(t1).0, 5000.0, v, Pace::Program, t1);
        assert!((e.speed(t1) - v).abs() < 1e-6);
    }
}
