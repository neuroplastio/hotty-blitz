//! The scrolls of a surface that move by themselves (SPEC §5.3, glide.rs):
//! where one begins, its step at each frame, and what ends it.

use super::Surface;
use crate::glide::{Curve, Mover};
use crate::scroll::{self, Axis, Scroller};
use blitz_dom::ScrollSnapIntent;
use std::time::Instant;

impl Surface {
    /// Whether a scroll of the document moves by itself: a `view` waits
    /// for its rest (SPEC §9.5), and so does what it scrolls, where that
    /// snaps.
    pub fn gliding(&self) -> bool {
        self.glide.moving()
    }

    /// When the scrolls that move by themselves want their next frame: the
    /// display's next after the last drawn.
    pub(super) fn glide_due(&self) -> Option<Instant> {
        self.gliding().then(|| self.framed + self.frame_interval)
    }

    /// The gesture that scrolled `s` ended at `speed` (CSS px per ms, the
    /// way the offset went): `s` coasts on from `now`, slowing, along the
    /// axes the document scrolls. It keeps to `s`, and stops at its edge.
    /// Where `s` snaps (CSS Scroll Snap), it ends on the snap position its
    /// rest would have come to, past where the gesture began.
    pub fn fling(&mut self, s: Scroller, speed: (f64, f64), now: Instant) {
        // The surface's time, where a frame was drawn ahead of the clock.
        let now = now.max(self.tick);
        let axes = self.scroll_axes;
        let along = |a: Axis, v: f64| if axes & a.bit() != 0 { v } else { 0.0 };
        let v = (along(Axis::X, speed.0), along(Axis::Y, speed.1));
        let Some(curve) = Curve::new(v.0.hypot(v.1)) else {
            return;
        };
        self.resolve_for_input();
        let whole = v.0.hypot(v.1);
        let share = (v.0 / whole, v.1 / whole);
        let (at, max) = scroll::state(&self.doc, s, axes);
        let len = curve.length();
        let rest = (
            (at.0 + share.0 * len).clamp(0.0, max.0),
            (at.1 + share.1 * len).clamp(0.0, max.1),
        );
        let from = self
            .wheel_from
            .iter()
            .find(|(w, _)| *w == s)
            .map_or(at, |(_, from)| *from);
        let Some(snap) = scroll::snap_target(&self.doc, s, from, rest, ScrollSnapIntent::Direction)
        else {
            return;
        };
        // An axis that snaps is aimed; one that does not runs free, and
        // its edge stops it.
        let aim = |snap: f64, rest: f64| ((snap - rest).abs() >= 0.01).then_some(snap);
        let movers = [
            Mover::coast(s, Axis::X, at.0, share.0, curve, aim(snap.0, rest.0), now),
            Mover::coast(s, Axis::Y, at.1, share.1, curve, aim(snap.1, rest.1), now),
        ];
        self.glide.replace(s, movers.into_iter().flatten());
        if !self.wheel_from.iter().any(|(w, _)| *w == s) {
            self.wheel_from.push((s, at));
        }
    }

    /// Moves what scrolls by itself to where it is at `now`. A scroller
    /// that came to rest, or to its edge, moves no more, and what it
    /// scrolled has snapped. True if anything moved.
    pub(super) fn glide(&mut self, now: Instant) -> bool {
        if !self.gliding() {
            return false;
        }
        // Forward only, as the document's time (`tick`).
        let now = now.max(self.tick);
        self.resolve_for_input();
        let mut moved = false;
        for s in self.glide.scrollers() {
            let at = scroll::state(&self.doc, s, 3).0;
            let mut to = at;
            let mut resting = true;
            for m in self.glide.movers.iter().filter(|m| m.scroller == s) {
                let (x, rest) = m.at(now);
                resting &= rest;
                match m.axis {
                    Axis::X => to.0 = x,
                    Axis::Y => to.1 = x,
                }
            }
            if scroll::scroll_to(&mut self.doc, s, to.0, to.1, None) {
                self.scrolled(s);
                moved = true;
            }
            // Short of where the curve is: its edge, or the scroller is
            // no more.
            let got = scroll::state(&self.doc, s, 3).0;
            let short = |m: &Mover| match m.axis {
                Axis::X => (got.0 - to.0).abs() > 0.5,
                Axis::Y => (got.1 - to.1).abs() > 0.5,
            };
            self.glide
                .movers
                .retain(|m| m.scroller != s || !(resting || short(m)));
            if !self.glide.movers.iter().any(|m| m.scroller == s) {
                self.wheel_from.retain(|(w, _)| *w != s);
                // Its `view` (SPEC §9.5) comes with the frame of its rest.
                self.set_dirty();
            }
        }
        moved
    }

    /// The program's scroll moved `s`: its coast is over, taken over
    /// where it was. A coast of a scroller the program did not move goes
    /// on.
    pub(super) fn end_coast(&mut self, s: Scroller) {
        if self.glide.movers.iter().any(|m| m.scroller == s) {
            self.glide.replace(s, []);
            self.set_dirty();
        }
    }

    /// What scrolls by itself stops where it is: the user's next scroll,
    /// press or touch, a key that scrolls, another size. What a gesture
    /// scrolled snaps then as after a gesture with no coast. True if
    /// anything moved by itself.
    pub fn settle_scroll(&mut self) -> bool {
        let moving = self.gliding();
        if moving {
            self.glide.movers.clear();
            self.set_dirty();
        }
        moving
    }
}
