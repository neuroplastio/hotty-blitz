//! How far a drag's pointer went and how fast it was going when it was let
//! go (SPEC §9.1: `translation` and `velocity`).

use std::collections::VecDeque;

use crate::input::{self, Stamp};

/// Milliseconds of travel a velocity is measured over.
const WINDOW: i64 = 100;

/// A drag's pointer: where it began and where it has been lately, in CSS
/// pixels of the surface.
pub(crate) struct Motion {
    press: Stamp,
    from: (f32, f32),
    at: (f32, f32),
    /// The moves, with their milliseconds since the press: those of the
    /// last `WINDOW`, and the newest older than that.
    moves: VecDeque<(i64, (f32, f32))>,
}

impl Motion {
    pub fn new(press: Stamp, from: (f32, f32)) -> Motion {
        Motion {
            press,
            from,
            at: from,
            moves: VecDeque::new(),
        }
    }

    /// The press the drag began with.
    pub fn press(&self) -> Stamp {
        self.press
    }

    fn now(&self) -> i64 {
        input::stamp().ms_since(&self.press)
    }

    /// A move the platform reported, now.
    pub fn moved(&mut self, at: (f32, f32)) {
        let now = self.now();
        self.at = at;
        self.moves.push_back((now, at));
        while self.moves.get(1).is_some_and(|m| m.0 <= now - WINDOW) {
            self.moves.pop_front();
        }
    }

    /// Whether the velocity can still change with no move: for a window
    /// after the last one.
    pub fn settling(&self) -> bool {
        self.moves
            .back()
            .is_some_and(|m| self.now() <= m.0 + WINDOW + 1)
    }

    /// Where the pointer was last.
    pub fn at(&self) -> (f32, f32) {
        self.at
    }

    /// The travel from where the drag began to `to`.
    pub fn translation(&self, to: (f32, f32)) -> [f64; 2] {
        [
            f64::from(to.0) - f64::from(self.from.0),
            f64::from(to.1) - f64::from(self.from.1),
        ]
    }

    /// CSS pixels per millisecond, let go at `to` now: from the last move
    /// at or before `WINDOW` ago, else from the press.
    pub fn velocity(&self, to: (f32, f32)) -> [f64; 2] {
        let now = self.now();
        let (then, from) = self
            .moves
            .iter()
            .rev()
            .find(|m| m.0 <= now - WINDOW)
            .copied()
            .unwrap_or((0, self.from));
        let ms = (now - then).max(1) as f64;
        [
            (f64::from(to.0) - f64::from(from.0)) / ms,
            (f64::from(to.1) - f64::from(from.1)) / ms,
        ]
    }
}
