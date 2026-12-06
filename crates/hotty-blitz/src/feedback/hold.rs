//! The hold (SPEC §9.11): what the host shows for each drag, gesture and wheel,
//! from its start until the program answers the round that carried its end
//! (§9.10), and for a pinch past a limit until it has eased back.

use std::collections::BTreeMap;
use std::time::Instant;

use blitz_dom::NodeId;
use kurbo::{Point, Rect};

use super::ink::Ink;
use super::moves::{Coast, WheelOp, eased};
use super::release::Release;
use super::show::Shown;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum What {
    Drag,
    Gesture,
    Wheel,
    /// What shows past a zoom limit with `bounce`, of no round: it goes
    /// once it has eased back.
    Bounce,
}

/// Where a gesture's centre began.
pub(crate) struct Centre {
    /// In the surface's CSS pixels.
    pub from: [f64; 2],
    /// The same, from the top left of the element's box before the host
    /// moved it.
    pub pivot: [f64; 2],
    /// The translation of the drag that became the gesture.
    pub carried: [f64; 2],
}

/// A wheel the host shows: `group` the event it is in, and `round` that
/// event's, once it went.
pub(crate) struct Wheeled {
    pub op: WheelOp,
    pub group: Option<u64>,
    pub round: Option<u64>,
}

/// What the host shows for one drag or gesture of an element.
pub(crate) struct Part {
    /// The element's id: `t` of the `dragstart` or `gesturestart`.
    pub element: String,
    pub what: What,
    pub finger: Option<u32>,
    /// A drag's offset, or the travel of a gesture's centre.
    pub translate: [f64; 2],
    /// A gesture's centre.
    pub centre: Option<Centre>,
    /// A gesture's scale and rotation.
    pub scale: f64,
    pub rotation: f64,
    /// What a snap added to the scale at a gesture's end or a wheel's
    /// rest, about the fingers' centre or the pointer as it was then; a
    /// bounce's factor past the limit, about the same.
    pub settled: Option<(Point, f64)>,
    /// A bounce easing back: the factor it started from, and when.
    pub ease: Option<(Instant, f64)>,
    /// A wheel's moves not yet answered, and when the last came.
    pub wheels: Vec<Wheeled>,
    pub wheeled_at: Option<Instant>,
    /// What the wheel has moved the element by since it began.
    pub total: [f64; 2],
    /// The pointer of a touchpad's last Ctrl wheel, which a zoom snap
    /// settles about; none where the last Ctrl wheel was a wheel's notch.
    pub pinched: Option<Point>,
    /// How far past a zoom limit the fingers are, as a ratio: 1 within it.
    pub excess: f64,
    /// The coast after the release, while it moves.
    pub coast: Option<Coast>,
    /// What of the translation the program's answer to `dragend` has
    /// taken into its document while the coast goes on: its rest.
    pub committed: [f64; 2],
    /// A coast was cut short: the part lasts until `coastcancel`'s round,
    /// held here once it went, is answered.
    pub cut: Option<Option<u64>>,
    /// Where it comes to rest, if it coasted.
    pub rest: Option<[f64; 2]>,
    /// A property a release wrote.
    pub snap: Option<(String, String)>,
    pub release: Release,
    pub ink: Option<Ink>,
    /// It was let go: the round with its end answers it.
    pub released: bool,
    /// The wheel's plain moves are held until the answer to `wheelend`'s
    /// round, not taken out round by round (`data-wheel="move hold"`).
    pub hold: bool,
    round: Option<u64>,
}

impl Part {
    pub fn new(element: String, what: What, finger: Option<u32>) -> Part {
        Part {
            element,
            what,
            finger,
            translate: [0.0, 0.0],
            centre: None,
            scale: 1.0,
            rotation: 0.0,
            settled: None,
            ease: None,
            wheels: Vec::new(),
            wheeled_at: None,
            total: [0.0, 0.0],
            pinched: None,
            excess: 1.0,
            coast: None,
            committed: [0.0, 0.0],
            cut: None,
            rest: None,
            snap: None,
            release: Release::default(),
            ink: None,
            released: false,
            hold: false,
            round: None,
        }
    }
}

/// The events whose rounds the hold and the ink follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Went {
    Drag,
    DragEnd,
    GestureEnd,
    Wheel,
    CoastCancel,
    WheelEnd,
}

/// One of them went to the program, as its surface's event `count`.
#[derive(Debug)]
pub(crate) struct Sent {
    pub surface: String,
    /// The event's `t`.
    pub target: String,
    pub went: Went,
    pub finger: Option<u32>,
    pub count: u64,
    /// The events it stands for.
    pub merged: u32,
}

/// What the host shows on one surface.
#[derive(Default)]
pub(crate) struct Feedback {
    /// In the order they began.
    pub parts: Vec<Part>,
    /// What the document shows of them, by element id (show.rs).
    pub shown: BTreeMap<String, Shown>,
    /// Each pointer's hold of `:active`.
    pub active: Vec<(u64, Vec<NodeId>)>,
    /// Where ink changed since it was last taken, in CSS pixels.
    pub inked: Vec<Rect>,
    /// The wheel events made so far (`Wheeled::group`).
    pub groups: u64,
}

impl Feedback {
    /// The drag under way of `finger`'s pointer.
    pub fn drag(&mut self, finger: Option<u32>) -> Option<&mut Part> {
        self.parts
            .iter_mut()
            .find(|p| p.what == What::Drag && p.finger == finger && !p.released)
    }

    pub fn gesture(&mut self) -> Option<&mut Part> {
        self.parts
            .iter_mut()
            .find(|p| p.what == What::Gesture && !p.released)
    }

    /// The drag or gesture under way was cut short: it holds nothing.
    pub fn cut(&mut self, what: What, finger: Option<u32>) {
        let found = self
            .parts
            .iter()
            .position(|p| p.what == what && p.finger == finger && !p.released);
        if let Some(i) = found {
            self.drop_part(i);
        }
    }

    /// The wheel's moves of the element with id `id` that have not rested.
    pub fn wheel(&mut self, id: &str) -> Option<&mut Part> {
        self.parts
            .iter_mut()
            .find(|p| p.what == What::Wheel && p.element == id && !p.released)
    }

    /// The factor shown past a limit on the element with id `id`, but for
    /// one easing back already.
    pub fn bounced(&self, id: &str) -> Option<f64> {
        self.parts
            .iter()
            .find(|p| p.what == What::Bounce && p.element == id && p.ease.is_none())
            .and_then(|p| p.settled.map(|s| s.1))
    }

    /// Shows `factor` past a limit on the element with id `id` about `at`,
    /// in place of what showed past it; none where it is 1.
    pub fn bounce(&mut self, id: &str, at: Point, factor: f64) {
        let found = self
            .parts
            .iter()
            .position(|p| p.what == What::Bounce && p.element == id && p.ease.is_none());
        if factor == 1.0 {
            if let Some(i) = found {
                self.drop_part(i);
            }
            return;
        }
        let i = found.unwrap_or_else(|| {
            self.parts
                .push(Part::new(id.to_string(), What::Bounce, None));
            self.parts.len() - 1
        });
        self.parts[i].settled = Some((at, factor));
    }

    /// What showed past a limit on the element with id `id` eases from
    /// `factor` of the scale it is let go to, about `at`.
    pub fn ease_back(&mut self, id: &str, at: Point, factor: f64, now: Instant) {
        self.bounce(id, at, factor);
        if let Some(p) = self
            .parts
            .iter_mut()
            .find(|p| p.what == What::Bounce && p.element == id && p.ease.is_none())
        {
            p.ease = Some((now, factor));
        }
    }

    /// Moves the coasts and the eases to where they are at `now`. A coast
    /// that rests, and whose `dragend` was answered, goes, as does an ease
    /// that is over. Returns whether any moved.
    pub fn coast(&mut self, now: Instant) -> bool {
        let mut moved = false;
        let mut i = 0;
        while i < self.parts.len() {
            let p = &mut self.parts[i];
            if let (Some((start, from)), Some(settled)) = (p.ease, &mut p.settled) {
                moved = true;
                match eased(from, start, now) {
                    Some(factor) => settled.1 = factor,
                    None => {
                        self.drop_part(i);
                        continue;
                    }
                }
            }
            if let Some(coast) = p.coast {
                moved = true;
                let (at, rests) = coast.at(now);
                p.translate = at;
                if rests {
                    p.coast = None;
                    if Some(p.committed) == p.rest {
                        self.drop_part(i);
                        continue;
                    }
                }
            }
            i += 1;
        }
        moved
    }

    /// Stops every coast where it is at `now`. Returns each one's element
    /// and translation.
    pub fn cut_coasts(&mut self, now: Instant) -> Vec<(String, [f64; 2])> {
        let mut cut = Vec::new();
        for p in &mut self.parts {
            if let Some(coast) = p.coast.take() {
                p.translate = coast.at(now).0;
                p.cut = Some(None);
                cut.push((p.element.clone(), p.translate));
            }
        }
        cut
    }

    pub fn clear(&mut self) {
        while !self.parts.is_empty() {
            self.drop_part(0);
        }
    }

    fn drop_part(&mut self, i: usize) {
        let part = self.parts.remove(i);
        self.inked.extend(part.ink.and_then(|ink| ink.bounds()));
    }

    /// A `wheel` of the element with id `target` was made: it carries the
    /// moves not yet in one.
    pub fn wheel_made(&mut self, target: &str) {
        self.groups += 1;
        let group = self.groups;
        for p in self.parts.iter_mut().filter(|p| p.element == target) {
            for w in p.wheels.iter_mut().filter(|w| w.group.is_none()) {
                w.group = Some(group);
            }
        }
    }

    pub fn sent(&mut self, s: &Sent) {
        let what = match s.went {
            Went::Drag => {
                let ink = self
                    .parts
                    .iter_mut()
                    .filter(|p| p.what == What::Drag && p.finger == s.finger)
                    .find_map(|p| p.ink.as_mut().filter(|ink| ink.owes()));
                if let Some(ink) = ink {
                    ink.went(s.count, s.merged);
                }
                return;
            }
            Went::Wheel => {
                let waiting = self
                    .parts
                    .iter_mut()
                    .filter(|p| p.element == s.target)
                    .flat_map(|p| p.wheels.iter_mut())
                    .filter(|w| w.round.is_none() && w.group.is_some());
                let (mut events, mut last) = (0, None);
                for w in waiting {
                    if w.group != last {
                        if events == s.merged {
                            break;
                        }
                        events += 1;
                        last = w.group;
                    }
                    w.round = Some(s.count);
                }
                return;
            }
            Went::CoastCancel => {
                let cut = self
                    .parts
                    .iter_mut()
                    .find(|p| p.element == s.target && p.cut == Some(None));
                if let Some(part) = cut {
                    part.cut = Some(Some(s.count));
                }
                return;
            }
            Went::DragEnd => What::Drag,
            Went::GestureEnd => What::Gesture,
            Went::WheelEnd => What::Wheel,
        };
        let ended = self.parts.iter_mut().find(|p| {
            p.what == what
                && p.released
                && p.round.is_none()
                && match what {
                    What::Drag => p.finger == s.finger,
                    What::Wheel => p.element == s.target,
                    What::Gesture | What::Bounce => true,
                }
        });
        if let Some(part) = ended {
            part.round = Some(s.count);
        }
    }

    /// A command answered up to `ack`: the parts whose end it covers are
    /// dropped, or wait for their coast to rest; ink commits what it
    /// covers, and so do the wheel's moves where no policy settles them,
    /// but for the plain wheel's under `hold`; under `hold` a Ctrl wheel's
    /// go round by round whatever the policy.
    pub fn answered(&mut self, ack: u64) {
        let covers = |round: Option<u64>| round.is_some_and(|r| r <= ack);
        let mut i = 0;
        while i < self.parts.len() {
            let p = &mut self.parts[i];
            let ended = covers(p.round);
            let gone = if p.what == What::Wheel {
                if p.release.stays() || p.hold {
                    let hold = p.hold;
                    p.wheels
                        .retain(|w| !covers(w.round) || (hold && matches!(w.op, WheelOp::Pan(_))));
                }
                ended
            } else if p.cut.is_some() {
                // The program's answer to `dragend` moved it to the rest.
                if ended {
                    p.committed = p.rest.unwrap_or_default();
                }
                covers(p.cut.flatten())
            } else if ended && p.coast.is_some() {
                p.committed = p.rest.unwrap_or_default();
                false
            } else {
                ended
            };
            if gone {
                self.drop_part(i);
                continue;
            }
            if let Some(ink) = &mut self.parts[i].ink {
                self.inked.extend(ink.answered(ack));
            }
            i += 1;
        }
    }
}
