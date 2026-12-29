//! A scroll that moves by itself (SPEC §5.3): the coast after a touchpad's
//! scroll or a finger's pan that ended with a speed, and the band, the
//! content shown past an edge where such a scroll stops, with a resistance
//! that grows, until it springs back; as browsers on touch devices have
//! them.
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

impl Mover {
    /// How fast it moves at `now`, CSS px per ms: a coast's, for the band
    /// it throws at an edge. An ease throws none.
    pub fn speed(&self, now: Instant) -> f64 {
        let ms = now.saturating_duration_since(self.start).as_secs_f64() * 1000.0;
        match self.drive {
            Drive::Coast { per, curve } => per * curve.speed(ms),
            Drive::Ease { .. } => 0.0,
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
