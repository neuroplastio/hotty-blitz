//! The scrolls of a surface that move by themselves (SPEC §5.3, glide.rs):
//! where one begins, its step at each frame, and what ends it; and the
//! band, what a scroller shows past an edge.
//!
//! The band is only shown. A scroller's offset stays in its range, so what
//! the program hears (`view`, §9.5), hit tests and deltas know nothing of
//! it: the painter is given the offset with the band added for the time
//! of the paint ([`Surface::lift_bands`]), as it is given the root's
//! scroll snapped to device pixels. Text a delta appends while a box is
//! past its end leaves the offset where a delta leaves it, and the band
//! goes on from the distance it shows.
//!
//! A smooth scroll (CSS `scroll-behavior`) is found after the fact: the
//! program's scroll or a key's is done as ever, snapping and all, and a
//! scroller it moved whose style says `smooth` is put back and goes there
//! over a short time ([`Surface::before_scroll`],
//! [`Surface::scrolled_to`]).

use super::Surface;
use crate::glide::{Band, Curve, Mover, Pace};
use crate::scroll::{self, Axis, Scroller};
use blitz_dom::{NodeId, Point, ScrollSnapIntent};
use std::time::Instant;

/// The scrollers the program's scroll or a key's may move, as they stood
/// before it ([`Surface::before_scroll`]).
#[derive(Default)]
pub(super) struct Before {
    /// Something moved by itself, and no longer does.
    pub moved: bool,
    /// Where each stood, as it was shown.
    was: Vec<(Scroller, (f64, f64))>,
    /// How fast the ones that moved did, CSS px per ms.
    speed: Vec<(Scroller, Axis, f64)>,
    /// The smooth scrolls under way, now standing at their targets.
    kept: Vec<Mover>,
    /// The coasts under way, which go on where the scroll moves another
    /// scroller.
    coasts: Vec<Mover>,
}

impl Surface {
    /// Whether a scroll of the document moves by itself: a `view` waits
    /// for its rest (SPEC §9.5), and so does what it scrolls, where that
    /// snaps.
    pub fn gliding(&self) -> bool {
        self.glide.moving()
    }

    /// When the scrolls that move by themselves, and the bands springing
    /// back, want their next frame: the display's next after the last
    /// drawn.
    pub(super) fn glide_due(&self) -> Option<Instant> {
        self.glide
            .playing()
            .then(|| self.framed + self.frame_interval)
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
        // Past an edge already, the band springs back: nothing coasts on
        // from there.
        let banded: Vec<Axis> = self
            .glide
            .bands
            .iter()
            .filter(|b| b.scroller == s)
            .map(|b| b.axis)
            .collect();
        let movers = movers
            .into_iter()
            .flatten()
            .filter(|m| !banded.contains(&m.axis));
        self.glide.replace(s, movers);
        if !self.glide.movers.iter().any(|m| m.scroller == s) {
            return;
        }
        if !self.wheel_from.iter().any(|(w, _)| *w == s) {
            self.wheel_from.push((s, at));
        }
    }

    /// Moves what scrolls by itself to where it is at `now`, and the bands
    /// let go to where they have sprung back to. A scroller that came to
    /// rest, or to its edge, moves no more, and what it scrolled has
    /// snapped; a coast that reaches an edge throws the band there by the
    /// speed it has left. True if anything moved.
    pub(super) fn glide(&mut self, now: Instant) -> bool {
        if !self.glide.playing() {
            return false;
        }
        // Forward only, as the document's time (`tick`).
        let now = now.max(self.tick);
        self.resolve_for_input();
        let mut moved = self.spring_bands(now);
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
            // An edge ends a coast. A smooth scroll goes for its target
            // through whatever keeps it back for a while.
            let short = |m: &Mover| m.coasts() && short(m);
            let thrown: Vec<(Axis, f64)> = self
                .glide
                .movers
                .iter()
                .filter(|m| m.scroller == s && short(m))
                .map(|m| (m.axis, m.speed(now)))
                .collect();
            for (axis, speed) in thrown {
                self.throw_band(s, axis, speed, now);
                moved = true;
            }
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

    /// The pictures of `s` change with its band: what it shows is painted
    /// again. The root's pixels move at the next render, as for a scroll.
    fn band_moved(&mut self, s: Scroller) {
        if let Scroller::Node(id) = s {
            let scale = self.viewport.2 as f64;
            self.damage.touch(&self.doc, id, scale);
        }
        self.set_dirty();
    }

    /// A precise scroll's step went `by` CSS pixels past where `s` stops
    /// along `axis`: `s` shows its content that far past the edge, less
    /// the resistance (SPEC §5.3), if its `overscroll-behavior` lets it,
    /// as its computed style says now.
    fn stretch(&mut self, s: Scroller, axis: Axis, by: f64, now: Instant) {
        if by.abs() < 0.01 {
            return;
        }
        if !scroll::bounces(&self.doc, s, self.scroll_axes, axis) {
            if self.glide.band(s, axis).is_some() {
                self.glide
                    .bands
                    .retain(|b| !(b.scroller == s && b.axis == axis));
                self.band_moved(s);
            }
            return;
        }
        if self.glide.band(s, axis).is_none() {
            let port = scroll::port_along(&self.doc, s, axis);
            self.glide.bands.push(Band::held(s, axis, port));
        }
        if let Some(b) = self.glide.band(s, axis) {
            b.pull(by, now);
        }
        self.band_moved(s);
    }

    /// A coast of `s` reached its edge along `axis` at `speed`: the band
    /// it throws, where `s` bounces and shows none already.
    fn throw_band(&mut self, s: Scroller, axis: Axis, speed: f64, now: Instant) {
        if speed == 0.0
            || self.glide.band(s, axis).is_some()
            || !scroll::bounces(&self.doc, s, self.scroll_axes, axis)
        {
            return;
        }
        let port = scroll::port_along(&self.doc, s, axis);
        self.glide
            .bands
            .push(Band::thrown(s, axis, port, speed, now));
        self.band_moved(s);
    }

    /// The hand's step by (`dx`, `dy`) on `s` takes first what `s` shows
    /// past an edge, where it is by now: back towards the content the band
    /// shortens, and what is left of the step once it is gone scrolls.
    /// Returns that.
    pub(super) fn pull_bands(&mut self, s: Scroller, dx: f64, dy: f64) -> (f64, f64) {
        let now = Instant::now().max(self.tick);
        let mut left = (dx, dy);
        let mut pulled = false;
        for (axis, d) in [(Axis::X, &mut left.0), (Axis::Y, &mut left.1)] {
            if *d == 0.0 || self.glide.band(s, axis).is_none() {
                continue;
            }
            pulled = true;
            // Its `overscroll-behavior` as it is by now: one that no
            // longer bounces shows nothing past its edge from this step.
            if !scroll::bounces(&self.doc, s, self.scroll_axes, axis) {
                self.glide
                    .bands
                    .retain(|b| !(b.scroller == s && b.axis == axis));
            } else if let Some(b) = self.glide.band(s, axis) {
                *d = b.pull(*d, now);
            }
        }
        if pulled {
            self.glide.bands.retain(|b| !b.slack());
            self.band_moved(s);
        }
        left
    }

    /// What `s` could not take of the hand's step, (`dx`, `dy`) past its
    /// edges: the band there.
    pub(super) fn stretch_by(&mut self, s: Scroller, dx: f64, dy: f64) {
        let now = Instant::now().max(self.tick);
        self.stretch(s, Axis::X, dx, now);
        self.stretch(s, Axis::Y, dy, now);
    }

    /// A precise scroll by (`dx`, `dy`) at CSS pixel (`x`, `y`) that
    /// nothing took: where its way outward ended (`overscroll-behavior`,
    /// or the root on a screen that hands nothing on), the box there shows
    /// the band, along the axis the scroll mostly moves.
    pub fn wheel_stopped(&mut self, x: f32, y: f32, dx: f64, dy: f64) {
        if self.scroll_axes == 0 {
            return;
        }
        self.resolve_for_input();
        let (px, py) = self.page(x, y);
        let from = self.doc.hit(px, py).map(|h| h.node_id);
        let (axis, _) = scroll::main_axis(dx, dy);
        let Some(s) = scroll::stopped_at(&self.doc, from, self.scroll_axes, axis) else {
            return;
        };
        // Its rest lets the band go, as a gesture's that scrolled.
        if !self.wheel_from.iter().any(|(w, _)| *w == s) {
            self.wheel_from.push((s, scroll::state(&self.doc, s, 3).0));
        }
        let (dx, dy) = match axis {
            Axis::X => (dx, 0.0),
            Axis::Y => (0.0, dy),
        };
        let (dx, dy) = self.pull_bands(s, dx, dy);
        self.stretch_by(s, dx, dy);
    }

    /// The hand lifted: every band it held springs back.
    pub fn release_bands(&mut self) {
        let now = Instant::now().max(self.tick);
        let mut any = false;
        for b in self.glide.bands.iter_mut().filter(|b| b.is_held()) {
            b.release(now);
            any = true;
        }
        if any {
            self.set_dirty();
        }
    }

    /// A hand landed: every band springing back stays where it is, under
    /// it.
    pub fn hold_bands(&mut self) {
        let now = Instant::now().max(self.tick);
        for b in self.glide.bands.iter_mut() {
            b.hold(now);
        }
    }

    /// Every band is gone at once: a press, so that what is under the
    /// pointer is what it hits; another size, a hide.
    pub fn drop_bands(&mut self) {
        for s in std::mem::take(&mut self.glide.bands)
            .into_iter()
            .map(|b| b.scroller)
        {
            self.band_moved(s);
        }
    }

    /// The bands let go, at `now`: painted where they have sprung back
    /// to, and gone once they rest. True if any moved.
    fn spring_bands(&mut self, now: Instant) -> bool {
        let sprung: Vec<Scroller> = self
            .glide
            .bands
            .iter()
            .filter(|b| !b.is_held())
            .map(|b| b.scroller)
            .collect();
        self.glide.bands.retain(|b| !b.rests(now));
        for s in &sprung {
            self.band_moved(*s);
        }
        !sprung.is_empty()
    }

    /// Whether a scroller of the surface shows its content past an edge.
    /// The band is added for an ordinary paint alone, so the surface is
    /// painted that way, and by no layers of its own, for as long.
    pub(super) fn banded(&self) -> bool {
        !self.glide.bands.is_empty()
    }

    /// For the time of a paint, every box that shows a band has its scroll
    /// offset with the band added, past its range. Returns what
    /// [`Surface::lower_bands`] puts back, before anything else reads an
    /// offset. The root's band goes with the scroll the render paints at.
    pub(super) fn lift_bands(&mut self) -> Vec<(NodeId, Point<f64>)> {
        let now = self.tick;
        let mut lifted: Vec<(NodeId, Point<f64>)> = Vec::new();
        for b in &self.glide.bands {
            let Scroller::Node(id) = b.scroller else {
                continue;
            };
            if lifted.iter().any(|(l, _)| *l == id) {
                continue;
            }
            let (bx, by) = self.glide.shown(b.scroller, now);
            if let Some(node) = self.doc.get_node_mut(id) {
                let real = *node.scroll_offset();
                *node.scroll_offset_mut() = Point {
                    x: real.x + bx,
                    y: real.y + by,
                };
                lifted.push((id, real));
            }
        }
        lifted
    }

    pub(super) fn lower_bands(&mut self, lifted: Vec<(NodeId, Point<f64>)>) {
        for (id, real) in lifted {
            if let Some(node) = self.doc.get_node_mut(id) {
                *node.scroll_offset_mut() = real;
            }
        }
    }

    /// The program's scroll or a key's (`pace`) is about to move the
    /// scrollers that hold `from` (the root alone without it). A key is
    /// the user's, and stops every coast where it is; the program's
    /// scroll ends a coast only where it moves that scroller
    /// ([`Surface::scrolled_to`]). A smooth scroll under way stands at
    /// its target for the new scroll to start from, as Chromium adds a
    /// key's step to the target it has; [`Surface::scrolls_done`] puts
    /// back what the new scroll left alone. Returns where each stood and
    /// how fast it moved, for [`Surface::scrolled_to`].
    pub(super) fn before_scroll(&mut self, from: Option<NodeId>, pace: Pace) -> Before {
        let now = Instant::now().max(self.tick);
        let movers = std::mem::take(&mut self.glide.movers);
        let mut before = Before {
            moved: !movers.is_empty(),
            ..Before::default()
        };
        if before.moved {
            self.set_dirty();
        }
        for m in &movers {
            before.speed.push((m.scroller, m.axis, m.speed(now)));
            if !before.was.iter().any(|(s, _)| *s == m.scroller) {
                let at = scroll::state(&self.doc, m.scroller, 3).0;
                before.was.push((m.scroller, at));
            }
        }
        let (coasts, smooth): (Vec<Mover>, Vec<Mover>) =
            movers.into_iter().partition(|m| m.coasts());
        if pace != Pace::Key {
            before.coasts = coasts;
        }
        for m in smooth {
            let mut to = scroll::state(&self.doc, m.scroller, 3).0;
            match m.axis {
                Axis::X => to.0 = m.rest(),
                Axis::Y => to.1 = m.rest(),
            }
            scroll::scroll_to(&mut self.doc, m.scroller, to.0, to.1, None);
            before.kept.push(m);
        }
        let mut chain = vec![Scroller::Viewport];
        let mut node = from;
        while let Some(n) = node.and_then(|id| self.doc.get_node(id)) {
            if n.is_element() {
                chain.push(Scroller::Node(n.id));
            }
            node = n.parent;
        }
        for s in chain {
            if !before.was.iter().any(|(w, _)| *w == s) {
                before.was.push((s, scroll::state(&self.doc, s, 3).0));
            }
        }
        before
    }

    /// The program's scroll or a key's has put `s` where it goes. Where
    /// `s`'s computed `scroll-behavior` is `smooth` it is put back where
    /// it stood and moves there over a short time, timed as `pace` says,
    /// from the speed it had; otherwise it is there at once.
    pub(super) fn scrolled_to(&mut self, before: &mut Before, s: Scroller, pace: Pace) {
        let now = Instant::now().max(self.tick);
        let (kept, others): (Vec<Mover>, Vec<Mover>) = std::mem::take(&mut before.kept)
            .into_iter()
            .partition(|m| m.scroller == s);
        before.kept = others;
        // Its coast is over: the scroll took it from there.
        before.coasts.retain(|m| m.scroller != s);
        let to = scroll::state(&self.doc, s, 3).0;
        let was = before.was.iter().find(|(w, _)| *w == s).map(|(_, at)| *at);
        let Some(was) = was.filter(|_| scroll::smooth(&self.doc, s)) else {
            self.scrolled(s);
            return;
        };
        let speed = |axis: Axis| {
            let had = before.speed.iter().find(|(w, a, _)| *w == s && *a == axis);
            had.map_or(0.0, |(_, _, v)| *v)
        };
        let movers: Vec<Mover> = [(Axis::X, was.0, to.0), (Axis::Y, was.1, to.1)]
            .into_iter()
            .filter_map(|(axis, was, to)| {
                // The target it had already: it goes on as it went.
                let same = kept
                    .iter()
                    .find(|m| m.axis == axis && (m.rest() - to).abs() < 0.01);
                same.copied()
                    .or_else(|| Mover::smooth(s, axis, (was, to), speed(axis), pace, now))
            })
            .collect();
        scroll::scroll_to(&mut self.doc, s, was.0, was.1, None);
        self.glide.replace(s, movers);
        self.scrolled(s);
    }

    /// The scroll [`Surface::before_scroll`] was for is done: a smooth
    /// scroll it left alone goes on as it went, and so does a coast.
    pub(super) fn scrolls_done(&mut self, before: Before) {
        self.glide.movers.extend(before.coasts);
        for m in before.kept {
            if let Some((_, was)) = before.was.iter().find(|(w, _)| *w == m.scroller) {
                scroll::scroll_to(&mut self.doc, m.scroller, was.0, was.1, None);
            }
            self.glide.movers.push(m);
        }
    }

    /// Another size, or the surface is hidden: a smooth scroll is at its
    /// target at once, where the program wanted it, and a coast stops
    /// where it is.
    pub fn arrive_scroll(&mut self) {
        for m in std::mem::take(&mut self.glide.movers) {
            if m.coasts() {
                continue;
            }
            let mut to = scroll::state(&self.doc, m.scroller, 3).0;
            match m.axis {
                Axis::X => to.0 = m.rest(),
                Axis::Y => to.1 = m.rest(),
            }
            if scroll::scroll_to(&mut self.doc, m.scroller, to.0, to.1, None) {
                self.scrolled(m.scroller);
            }
        }
        self.set_dirty();
    }

    /// A wheel's notch for `s`, which its gesture at CSS pixel (`x`, `y`)
    /// is latched to, by (`dx`, `dy`) CSS pixels. Where `s`'s style asks
    /// for it ([`scroll::wheel_smooth`], read at each notch) `s` goes to
    /// where the notch puts it over a short time, timed as Chromium times
    /// a wheel's: a notch that comes on the way adds to the target and
    /// keeps the speed. Where `s` snaps, the target is the snap position
    /// the notches so far come to. At an edge it stops: a notch shows
    /// nothing past it and leaves no coast. Where the style does not ask,
    /// the notch scrolls at once, as [`Surface::wheel_scroll`] has it.
    pub fn wheel_notch(&mut self, s: Scroller, at: (f32, f32), by: (f64, f64), hover: bool) {
        self.resolve_for_input();
        let own: Vec<Mover> = self
            .glide
            .movers
            .iter()
            .filter(|m| m.scroller == s)
            .copied()
            .collect();
        if !scroll::wheel_smooth(&self.doc, s) {
            // No longer asked for, by a delta or a class: what the
            // notches before left stops where it is.
            if !own.is_empty() {
                self.glide.replace(s, []);
                self.set_dirty();
            }
            // On the document resolved above: a notch costs one resolve
            // either way.
            let pointer = std::mem::replace(&mut self.pointer_at, hover.then_some(at));
            self.wheel_resolved(s, by.0, by.1, false);
            if !hover {
                self.pointer_at = pointer;
            }
            return;
        }
        let now = Instant::now().max(self.tick);
        let axes = self.scroll_axes;
        let (is, max) = scroll::state(&self.doc, s, 3);
        let from = match self.wheel_from.iter().find(|(w, _)| *w == s) {
            Some((_, from)) => *from,
            None => {
                self.wheel_from.push((s, is));
                is
            }
        };
        let mover = |axis: Axis| own.iter().find(|m| m.axis == axis);
        let want = |axis: Axis, is: f64, by: f64, max: f64| {
            let by = if axes & axis.bit() != 0 { by } else { 0.0 };
            (mover(axis).map_or(is, |m| m.rest()) + by).clamp(0.0, max)
        };
        let want = (
            want(Axis::X, is.0, by.0, max.0),
            want(Axis::Y, is.1, by.1, max.1),
        );
        let to = scroll::snap_target(&self.doc, s, from, want, ScrollSnapIntent::Direction)
            .unwrap_or(want);
        let movers: Vec<Mover> = [(Axis::X, is.0, to.0), (Axis::Y, is.1, to.1)]
            .into_iter()
            .filter_map(|(axis, is, to)| match mover(axis) {
                // The target it has already: it goes on as it went.
                Some(m) if (m.rest() - to).abs() < 0.01 => Some(*m),
                had => {
                    let speed = had.map_or(0.0, |m| m.speed(now));
                    Mover::smooth(s, axis, (is, to), speed, Pace::Wheel, now)
                }
            })
            .collect();
        if movers.is_empty() && own.is_empty() {
            return;
        }
        self.glide.replace(s, movers);
        // Its scrollbars show, and what the pointer is over is found
        // again at each of its frames.
        let pointer = std::mem::replace(&mut self.pointer_at, hover.then_some(at));
        self.scrolled(s);
        if !hover {
            self.pointer_at = pointer;
        }
    }

    /// A wheel's notch came: what scrolls by itself stops where it is, as
    /// for any scroll of the user's ([`Surface::settle_scroll`]), but for
    /// what the notches before it left, which this one may add to.
    pub fn settle_for_notch(&mut self) {
        let before = self.glide.movers.len();
        self.glide.movers.retain(|m| m.wheels());
        if self.glide.movers.len() != before {
            self.set_dirty();
        }
    }

    /// The coasts stop where they are, as in [`Surface::settle_scroll`]:
    /// the user's next scroll, press or touch landed on another surface,
    /// and what scrolls smoothly here goes on to its target.
    pub fn settle_coasts(&mut self) {
        let before = self.glide.movers.len();
        self.glide.movers.retain(|m| !m.coasts());
        if self.glide.movers.len() != before {
            self.set_dirty();
        }
    }

    /// What scrolls by itself stops where it is: the user's next scroll,
    /// press or touch on this surface. What a gesture scrolled snaps then
    /// as after a gesture with no coast. True if anything moved by itself.
    pub fn settle_scroll(&mut self) -> bool {
        let moving = self.gliding();
        if moving {
            self.glide.movers.clear();
            self.set_dirty();
        }
        moving
    }
}
