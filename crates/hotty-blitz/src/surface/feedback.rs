//! A surface's drags and gestures as local feedback (SPEC §9.11) sees them:
//! where their input meets what the host shows (`crate::feedback`).

use std::time::Instant;

use blitz_dom::{BaseDocument, LocalName, NodeId};
use kurbo::Point;

use super::{Drag, Surface};
use crate::body::Detail;
use crate::feedback::{
    Centre, Coast, Ink, Part, RESISTANCE, Release, Sent, Settled, Stroke, What, WheelOp, Wheeled,
    Zoom,
};
use crate::input::Event;
use crate::paint::DevRect;
use crate::scroll;

impl Surface {
    /// A drag began at CSS pixel `at`: its element is `:active` until the
    /// release, and a paced surface shows it itself from now.
    pub(super) fn drag_began(&mut self, d: &Drag, at: (f32, f32)) {
        let scale = f64::from(self.viewport.2);
        if !self.v012 {
            return;
        }
        let Some(node) = self.doc.get_element_by_id(&d.start) else {
            return;
        };
        self.feedback
            .press(&mut self.doc, &mut self.damage, scale, self.slot, node);
        if self.local() {
            let mut part = Part::new(d.start.clone(), What::Drag, d.finger);
            if let Some(release) = self.release_of(node) {
                part.release = release;
                part.translate = part.release.dragged([0.0, 0.0]);
                if part.release.chooses() {
                    let value = property_value(&self.doc, &d.start, &part.release);
                    part.release.aimed = part.release.settle([0.0, 0.0], [0.0, 0.0], value).to;
                }
            }
            let inks = self
                .doc
                .get_node(node)
                .and_then(|n| n.attr(LocalName::from("data-ink")))
                .map(|ink| self.v013 && ink == "variable");
            if let Some(variable) = inks {
                let pressed = variable.then(|| d.motion.press());
                part.ink = Some(Ink::new(&self.doc, node, at, pressed));
            }
            self.feedback.parts.push(part);
        }
        self.show_feedback();
    }

    /// What `data-release` says of the element at `node`, where it is
    /// drawn now; none without it.
    fn release_of(&self, node: NodeId) -> Option<Release> {
        let value = self
            .doc
            .get_node(node)?
            .attr(LocalName::from("data-release"))?;
        let scale = f64::from(self.viewport.2);
        let rect = scroll::drawn_rect(&self.doc, node)
            .map_or([0.0; 4], |r| [r.x0, r.y0, r.width(), r.height()]);
        let vp = self.doc.viewport();
        let surface = (
            f64::from(vp.window_size.0) / scale,
            f64::from(vp.window_size.1) / scale,
        );
        let root = scroll::root_scale(&self.doc, node);
        Some(Release::new(value, rect, surface, root))
    }

    /// The pointer of drag `d` moved to `at`, which made a `drag` or not.
    /// Returns where a release now aims, when that changed and the
    /// element asks.
    pub(super) fn drag_moved(&mut self, d: &mut Drag, at: (f32, f32), told: bool) -> Option<Event> {
        d.motion.moved(at);
        let by = d.motion.translation(at);
        let part = self.feedback.drag(d.finger)?;
        part.translate = part.release.dragged(by);
        let mut changed = None;
        if let Some(ink) = &mut part.ink {
            changed = ink.push(at);
            if told {
                ink.mark();
            }
        }
        self.feedback.inked.extend(changed);
        self.show_feedback();
        self.aim(d)
    }

    /// Where a release of drag `d` would take its element now, when that
    /// changed and the element asks.
    fn aim(&mut self, d: &Drag) -> Option<Event> {
        let listens = self
            .doc
            .get_element_by_id(&d.start)
            .is_some_and(|n| self.listens(n, hotty::kind::AIM));
        if !listens {
            return None;
        }
        let at = d.motion.at();
        let value = self
            .feedback
            .drag(d.finger)
            .map(|p| property_value(&self.doc, &p.element, &p.release))?;
        let part = self.feedback.drag(d.finger)?;
        if !part.release.chooses() {
            return None;
        }
        let to = part
            .release
            .settle(d.motion.translation(at), d.motion.velocity(at), value)
            .to;
        if to == part.release.aimed {
            return None;
        }
        part.release.aimed.clone_from(&to);
        let target = part.element.clone();
        to.map(|to| Event {
            kind: hotty::kind::AIM,
            target,
            detail: Some(Detail::Aim { to }),
        })
    }

    /// The aims that changed with no move, as a held pointer's velocity
    /// fell.
    pub(crate) fn reaim(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        if let Some(d) = self.drag.take() {
            events.extend(self.aim(&d));
            self.drag = Some(d);
        }
        for i in 0..self.parked.len() {
            if let Some(d) = self.parked[i].1.drag.take() {
                events.extend(self.aim(&d));
                self.parked[i].1.drag = Some(d);
            }
        }
        events
    }

    /// When a held pointer's aim may next change with no move.
    pub(super) fn aim_due(&self) -> Option<Instant> {
        let aims = |d: &Drag| {
            d.motion.settling()
                && self.feedback.parts.iter().any(|p| {
                    p.what == What::Drag
                        && p.finger == d.finger
                        && !p.released
                        && p.release.chooses()
                })
        };
        self.drag
            .iter()
            .chain(self.parked.iter().filter_map(|p| p.1.drag.as_ref()))
            .any(aims)
            .then(|| self.tick + self.frame_interval)
    }

    /// Drag `d` was let go at `at`: `e`, its `dragend`, says how far and
    /// how fast, and the release settles what the host shows.
    pub(super) fn drag_ended(&mut self, d: &mut Drag, at: (f32, f32), e: &mut Event) {
        let by = d.motion.translation(at);
        let velocity = d.motion.velocity(at);
        let value = self
            .feedback
            .drag(d.finger)
            .map(|p| property_value(&self.doc, &p.element, &p.release));
        let mut settled = Settled::default();
        let mut changed = None;
        if let Some(part) = self.feedback.drag(d.finger) {
            settled = part.release.settle(by, velocity, value.unwrap_or(0.0));
            part.translate = settled.translate;
            part.snap = settled.snap.take();
            part.released = true;
            if let Some(rate) = part.release.coast()
                && velocity != [0.0, 0.0]
            {
                let coast = Coast {
                    from: part.translate,
                    velocity,
                    rate,
                    start: Instant::now(),
                };
                part.rest = Some(coast.rest());
                part.coast = Some(coast);
            }
            if let Some(ink) = &mut part.ink {
                changed = ink.push(at);
            }
        }
        self.feedback.inked.extend(changed);
        self.measure(e, by, velocity, settled.to);
        self.show_feedback();
    }

    /// Drag `d` was cut short (`e`, its `dragend`): the host shows nothing
    /// of it.
    pub(super) fn drag_cut(&mut self, d: &Drag, e: &mut Event) {
        let at = d.motion.at();
        self.measure(e, d.motion.translation(at), d.motion.velocity(at), None);
        self.feedback.cut(What::Drag, d.finger);
        self.show_feedback();
    }

    /// `translation`, `velocity` and `to` into a `dragend`.
    fn measure(&self, e: &mut Event, by: [f64; 2], speed: [f64; 2], chosen: Option<String>) {
        if let Some(Detail::Drag {
            translation,
            velocity,
            to,
            ..
        }) = &mut e.detail
            && self.v012
        {
            *translation = Some(by);
            *velocity = Some(speed);
            *to = chosen;
        }
    }

    /// The pointer in use was released, or lost.
    pub(crate) fn pointer_released(&mut self) {
        self.release_press(self.slot);
    }

    pub(super) fn release_press(&mut self, slot: u64) {
        let scale = f64::from(self.viewport.2);
        if self
            .feedback
            .release_press(&mut self.doc, &mut self.damage, scale, slot)
        {
            self.set_dirty();
        }
    }

    /// Everything the host shows goes, and every hold of `:active`.
    pub(super) fn forget_feedback(&mut self) {
        while let Some(slot) = self.feedback.active.first().map(|a| a.0) {
            self.release_press(slot);
        }
        self.feedback.clear();
        self.show_feedback();
    }

    /// A drag of the element with id `target` is about to be cut short by
    /// a gesture, which goes on from its translation.
    pub(crate) fn carry_drag(&mut self, target: &str, finger: u32) {
        if let Some(part) = self.feedback.drag(Some(finger))
            && part.element == target
        {
            let [x, y] = part.translate;
            self.carried = [self.carried[0] + x, self.carried[1] + y];
        }
    }

    /// A gesture (SPEC §9.8) began on the element with id `target`, its
    /// centre at CSS pixel `at`.
    pub(crate) fn gesture_began(&mut self, target: &str, at: (f32, f32)) {
        let carried = std::mem::take(&mut self.carried);
        if !self.local() {
            return;
        }
        let from = [f64::from(at.0), f64::from(at.1)];
        let mut part = Part::new(target.to_string(), What::Gesture, None);
        part.centre = Some(Centre {
            from,
            pivot: self.in_box(target, from),
            carried,
        });
        self.feedback.parts.push(part);
        self.show_feedback();
    }

    pub(crate) fn gesture_changed(&mut self, scale: f64, rotation: f64, at: (f32, f32)) {
        let Some(part) = self.feedback.gesture() else {
            return;
        };
        let (id, own) = (part.element.clone(), part.scale);
        // The element's other parts; none where the fingers met.
        let others = if own > 0.0 {
            self.feedback.composed(&id).scale / own
        } else {
            1.0
        };
        let hard = self.zoom_bounded(&id, others, scale);
        let bounce = self.bounces(&id);
        if let Some(part) = self.feedback.gesture() {
            (part.scale, part.rotation) = (hard, rotation);
            if let Some(c) = &part.centre {
                part.translate = [f64::from(at.0) - c.from[0], f64::from(at.1) - c.from[1]];
                if bounce {
                    let about = Point::new(
                        c.pivot[0] + part.translate[0],
                        c.pivot[1] + part.translate[1],
                    );
                    let over = past(scale / hard).powf(RESISTANCE);
                    self.feedback.bounce(&id, about, over);
                }
            }
            self.show_feedback();
        }
    }

    /// Whether a pinch of the element with id `id` may show past its zoom
    /// limits.
    fn bounces(&self, id: &str) -> bool {
        self.limits(id).is_some_and(|(_, l)| l.bounce)
    }

    fn limits(&self, id: &str) -> Option<(NodeId, Zoom)> {
        let node = self.doc.get_element_by_id(id)?;
        let value = self
            .doc
            .get_node(node)?
            .attr(LocalName::from("data-zoom"))?;
        Some((node, Zoom::new(value)?))
    }

    /// How far CSS pixel `at` is from the top left of the box of the
    /// element with id `id`, as drawn: no transform but the root's moves
    /// it, the host's included.
    fn in_box(&self, id: &str, at: [f64; 2]) -> [f64; 2] {
        self.doc
            .get_element_by_id(id)
            .and_then(|n| scroll::corner(&self.doc, n))
            .map_or(at, |p| [at[0] - p.x, at[1] - p.y])
    }

    /// `by`, a distance as drawn, in the CSS pixels of the element with id
    /// `id`: less the root's scale.
    fn unscaled(&self, id: &str, by: [f64; 2]) -> [f64; 2] {
        let root = self
            .doc
            .get_element_by_id(id)
            .map_or([1.0, 1.0], |n| scroll::root_scale(&self.doc, n));
        [by[0] / root[0], by[1] / root[1]]
    }

    /// The `origin` of a gesture that began at CSS pixel `at` on the
    /// element with id `id` (SPEC §9.8).
    pub(crate) fn gesture_origin(&self, id: &str, at: [f64; 2]) -> [f64; 2] {
        self.unscaled(id, self.in_box(id, at))
    }

    /// The `offset` of a `wheel` at CSS pixel `at` over the element with id
    /// `id` (SPEC §9.11): from the top left of its box, and for a Ctrl
    /// wheel under `data-wheel="move hold"` less the translation held, the
    /// point under the pointer as the program has the element.
    pub(crate) fn wheel_offset(&mut self, id: &str, at: [f64; 2], ctrl: bool) -> [f64; 2] {
        let [x, y] = self.in_box(id, at);
        let held = self
            .feedback
            .wheel(id)
            .filter(|p| ctrl && p.hold)
            .map_or([0.0, 0.0], |p| p.held());
        self.unscaled(id, [x - held[0], y - held[1]])
    }

    /// Whether the element with id `id` has `data-wheel="move"` or
    /// `"move hold"`.
    pub(crate) fn wheel_moves(&self, id: &str) -> bool {
        self.wheel_policy(id).is_some()
    }

    /// What `data-wheel` says of the element with id `id`: none where the
    /// wheel does not move it, `Some(true)` where it holds the plain
    /// wheel's moves until `wheelend`'s round is answered.
    fn wheel_policy(&self, id: &str) -> Option<bool> {
        let value = self
            .doc
            .get_element_by_id(id)
            .and_then(|n| self.doc.get_node(n))
            .and_then(|n| n.attr(LocalName::from("data-wheel")))?;
        wheel_words(value)
    }

    /// What `data-pan-gain` of the element with id `id` makes of the plain
    /// wheel of a device that scrolls by pixels (SPEC §9.11): 1 in a session
    /// before 0.13, and where the host does not move the element.
    pub(crate) fn pan_gain(&self, id: &str) -> f64 {
        if !self.v013 || !self.local() || !self.wheel_moves(id) {
            return 1.0;
        }
        self.doc
            .get_element_by_id(id)
            .and_then(|n| self.doc.get_node(n))
            .and_then(|n| n.attr(LocalName::from("data-pan-gain")))
            .and_then(gain)
            .unwrap_or(1.0)
    }

    /// A wheel of `by` CSS pixels at `at` over the element with id
    /// `target`: a paced surface shows it at once. `ctrl`: Ctrl is held,
    /// and the device scrolls by pixels, as a touchpad's pinch does in a
    /// browser, or by a wheel's notches.
    pub(crate) fn wheel_shown(
        &mut self,
        target: &str,
        (dx, dy): (f64, f64),
        ctrl: Option<bool>,
        at: (f32, f32),
    ) {
        if !self.local() {
            return;
        }
        let Some(hold) = self.wheel_policy(target) else {
            return;
        };
        if self.feedback.wheel(target).is_none() {
            let mut part = Part::new(target.to_string(), What::Wheel, None);
            part.hold = hold;
            if let Some(release) = self
                .doc
                .get_element_by_id(target)
                .and_then(|node| self.release_of(node))
            {
                part.release = release;
            }
            self.feedback.parts.push(part);
        }
        let op = if let Some(precise) = ctrl {
            let [x, y] = self.in_box(target, [f64::from(at.0), f64::from(at.1)]);
            let about = Point::new(x, y);
            let k = (-dy / if precise { 100.0 } else { 500.0 }).exp();
            let shown = self.feedback.composed(target).scale;
            let bounce = precise && self.bounces(target);
            let excess = self.feedback.wheel(target).map_or(1.0, |p| p.excess);
            let want = if bounce { k * excess } else { k };
            let by = self.zoom_bounded(target, shown, want);
            if bounce {
                let excess = past(want / by);
                if let Some(part) = self.feedback.wheel(target) {
                    part.excess = excess;
                }
                self.feedback.bounce(target, about, excess.powf(RESISTANCE));
            }
            // Under `hold` it scales beneath the held moves, about the
            // point under the pointer.
            let held = self
                .feedback
                .wheel(target)
                .filter(|p| p.hold)
                .map_or([0.0, 0.0], |p| p.held());
            if let Some(part) = self.feedback.wheel(target) {
                part.pinched = precise.then_some(about);
            }
            WheelOp::Zoom {
                at: Point::new(x - held[0], y - held[1]),
                by,
            }
        } else {
            WheelOp::Pan([-dx, -dy])
        };
        if let Some(part) = self.feedback.wheel(target) {
            if let WheelOp::Pan(by) = op {
                part.total = [part.total[0] + by[0], part.total[1] + by[1]];
            }
            part.wheeled_at = Some(Instant::now());
            part.wheels.push(Wheeled {
                op,
                group: None,
                round: None,
            });
        }
        self.show_feedback();
    }

    /// When the next of the wheel's moves comes to rest.
    pub(super) fn wheel_rest_due(&self) -> Option<Instant> {
        self.feedback
            .parts
            .iter()
            .filter(|p| p.what == What::Wheel && !p.released)
            .filter_map(|p| p.wheeled_at.map(|t| t + crate::GESTURE))
            .min()
    }

    /// Whether any of the wheel's moves has come to rest by `now`.
    pub(crate) fn wheel_rests(&self, now: Instant) -> bool {
        self.wheel_rest_due().is_some_and(|t| t <= now)
    }

    /// Settles the wheel's moves that are at rest by `now`: each one's
    /// `wheelend`.
    pub(crate) fn rest_wheels(&mut self, now: Instant) -> Vec<Event> {
        let rests = |p: &Part| {
            p.what == What::Wheel
                && !p.released
                && p.wheeled_at.is_some_and(|t| t + crate::GESTURE <= now)
        };
        let due: Vec<String> = self
            .feedback
            .parts
            .iter()
            .filter(|p| rests(p))
            .map(|p| p.element.clone())
            .collect();
        let mut events = Vec::new();
        for id in due {
            let Some(part) = self.feedback.wheel(&id) else {
                continue;
            };
            let (translation, pinched) = (part.total, part.pinched);
            let value = property_value(&self.doc, &id, &part.release);
            let settled = (!part.release.stays())
                .then(|| part.release.settle(translation, [0.0, 0.0], value));
            let before = self.feedback.composed(&id).scale;
            // A touchpad's pinch, as Ctrl with the wheel, settles as one.
            let snap = pinched.and_then(|at| Some((at, self.zoom_settled(&id)?)));
            let mut to = None;
            if let Some(part) = self.feedback.wheel(&id) {
                part.released = true;
                if let Some(settled) = settled {
                    part.translate = settled.translate;
                    part.snap = settled.snap;
                    to = settled.to;
                }
                if let Some((at, (by, written))) = snap {
                    part.settled = Some((at, by));
                    to = Some(written);
                }
            }
            if let Some(at) = pinched {
                self.let_go(&id, at, before);
            }
            events.push(Event {
                kind: "wheelend",
                target: id,
                detail: Some(Detail::WheelEnd { translation, to }),
            });
        }
        if !events.is_empty() {
            self.show_feedback();
        }
        events
    }

    /// The pinch of the element with id `id` was let go about `at`, its
    /// scale having been `before`: what showed past a limit eases back.
    fn let_go(&mut self, id: &str, at: Point, before: f64) {
        let Some(over) = self.feedback.bounced(id) else {
            return;
        };
        let after = self.feedback.composed(id).scale;
        self.feedback
            .ease_back(id, at, before * over / after, Instant::now());
    }

    /// The `wheel` of the element with id `target` was made.
    pub(crate) fn wheel_made(&mut self, target: &str) {
        self.feedback.wheel_made(target);
    }

    /// Stops every coast where it is: each one's `coastcancel`.
    pub(crate) fn cut_coasts(&mut self) -> Vec<Event> {
        let now = Instant::now();
        self.coast(now);
        let cut = self.feedback.cut_coasts(now);
        if !cut.is_empty() {
            self.show_feedback();
        }
        cut.into_iter()
            .map(|(target, translation)| Event {
                kind: "coastcancel",
                target,
                detail: Some(Detail::CoastCancel { translation }),
            })
            .collect()
    }

    /// Moves the coasts to where they are at `now`.
    pub(super) fn coast(&mut self, now: Instant) {
        if self.feedback.coast(now) {
            self.show_feedback();
        }
    }

    /// Whether the host's feedback moves anything at `now`, for `view`
    /// (SPEC §9.5): `Some(None)` while a drag, a gesture, a coast or an
    /// ease does, `Some(Some(end))` while a wheel did until `end`, `None`
    /// at rest.
    pub(crate) fn feedback_motion(&self, now: Instant) -> Option<Option<Instant>> {
        let mut wheel = None;
        for p in &self.feedback.parts {
            if p.coast.is_some() || p.ease.is_some() {
                return Some(None);
            }
            match p.what {
                What::Wheel if !p.released => {
                    wheel = wheel.max(p.wheeled_at.map(|t| t + crate::GESTURE));
                }
                What::Drag | What::Gesture if !p.released => return Some(None),
                _ => {}
            }
        }
        wheel.filter(|&end| end > now).map(Some)
    }

    /// Whether a coast or an ease is under way: it wants every frame.
    pub(super) fn coasting(&self) -> bool {
        self.feedback
            .parts
            .iter()
            .any(|p| p.coast.is_some() || p.ease.is_some())
    }

    /// The gesture ended: held until `gestureend`'s round is answered, or,
    /// `cut` with its placement or document, not at all. Returns the snap
    /// its scale settled on, where `data-zoom` has them (SPEC §9.11).
    pub(crate) fn gesture_ended(&mut self, cut: bool) -> Option<String> {
        let mut to = None;
        let ending = self.feedback.gesture().map(|part| {
            let pivot = part.centre.as_ref().map_or([0.0; 2], |c| c.pivot);
            let at = Point::new(pivot[0] + part.translate[0], pivot[1] + part.translate[1]);
            (part.element.clone(), at)
        });
        if let Some((id, at)) = ending {
            if cut {
                self.feedback.cut(What::Gesture, None);
                self.feedback.bounce(&id, at, 1.0);
            } else {
                let before = self.feedback.composed(&id).scale;
                let snap = self.zoom_settled(&id);
                if let Some(part) = self.feedback.gesture() {
                    part.released = true;
                    if let Some((by, written)) = snap {
                        part.settled = Some((at, by));
                        to = Some(written);
                    }
                }
                self.let_go(&id, at, before);
            }
        }
        self.show_feedback();
        to
    }

    /// What a snap multiplies the scale of a pinch of the element with id
    /// `id` by at its end, and the snap: the element's whole scale as
    /// shown, held parts included, goes to the snap over the program's.
    fn zoom_settled(&self, id: &str) -> Option<(f64, String)> {
        let (node, zoom) = self.limits(id)?;
        let shown = self.feedback.composed(id).scale;
        let (scale, to) =
            zoom.settle(&self.doc.resolved_style_value(node, &zoom.property), shown)?;
        Some((self.zoom_bounded(id, shown, scale / shown), to))
    }

    /// The factor `by` on the scale of the element with id `id`, already
    /// shown at `others`, as far as its `data-zoom` lets it go. The host's
    /// translation is composed from what this keeps, so the point scaled
    /// about stays where it is at a limit.
    fn zoom_bounded(&self, id: &str, others: f64, by: f64) -> f64 {
        match self.limits(id) {
            Some((node, limits)) if others > 0.0 => {
                let value = self.doc.resolved_style_value(node, &limits.property);
                limits.bound(&value, others, by)
            }
            _ => by,
        }
    }

    /// Whether the host shows local feedback here: a paced surface of a
    /// 0.12 session (SPEC §9.11).
    pub(crate) fn local(&self) -> bool {
        self.v012 && self.paced
    }

    /// The surface is paced, or not: an unpaced one shows nothing of its
    /// own.
    pub(crate) fn set_paced(&mut self, paced: bool) {
        self.paced = paced;
        if !paced {
            self.feedback.clear();
            self.show_feedback();
        }
    }

    /// One of the surface's events whose rounds the hold follows went.
    pub(crate) fn event_went(&mut self, sent: &Sent) {
        self.feedback.sent(sent);
    }

    /// A command answered up to `ack` (SPEC §9.10).
    pub(crate) fn answered(&mut self, ack: u64) {
        self.feedback.answered(ack);
        self.show_feedback();
    }

    /// Brings the document and the damage up to what the hold says.
    pub(super) fn show_feedback(&mut self) {
        if self.move_feedback_layer() {
            return;
        }
        let scale = f64::from(self.viewport.2);
        let mut changed = self.feedback.show(&mut self.doc, &mut self.damage, scale);
        self.note_pan();
        for r in self.feedback.inked.drain(..) {
            changed = true;
            let r = r.scale_from_origin(scale);
            self.damage.add(DevRect {
                x0: r.x0,
                y0: r.y0,
                x1: r.x1,
                y1: r.y1,
            });
        }
        if changed {
            self.set_dirty();
        }
    }

    /// The ink to paint over the document.
    pub(super) fn ink_strokes(&self) -> Vec<Stroke> {
        ink_strokes(&self.doc, &self.feedback.parts, f64::from(self.viewport.2))
    }

    /// Whether any ink is on the surface.
    pub(super) fn inking(&self) -> bool {
        self.feedback.parts.iter().any(|p| p.ink.is_some())
    }

    /// What the host shows on the element with id `id`, for a test
    /// (SPEC §16): the host's value of each of `properties`, its
    /// `aria-busy` and `data-hotty-moving` as shown, whether it matches
    /// `:active` and whether ink shows on it.
    pub(crate) fn look(&mut self, id: &str, properties: &[String]) -> Option<Look> {
        self.resolve();
        let node = self.doc.get_element_by_id(id)?;
        let element = self.doc.get_node(node)?.element_data()?;
        let shown = |name: &str| {
            let name = LocalName::from(name);
            element
                .attr(name.clone())
                .or_else(|| element.host_attribute(&name))
                .map(str::to_string)
        };
        Some(Look {
            properties: properties
                .iter()
                .map(|name| element.host_property(name))
                .collect(),
            busy: shown("aria-busy"),
            moving: shown("data-hotty-moving"),
            active: self.doc.get_node(node)?.is_active(),
            ink: self
                .feedback
                .parts
                .iter()
                .any(|p| p.element == id && p.ink.is_some())
                && !self.ink_strokes().is_empty(),
        })
    }
}

/// What [`Surface::look`] reports.
#[doc(hidden)]
#[derive(Debug)]
pub struct Look {
    /// Each property's value as the host set it, as CSS writes it.
    pub properties: Vec<Option<String>>,
    /// `aria-busy`.
    pub busy: Option<String>,
    /// `data-hotty-moving`.
    pub moving: Option<String>,
    pub active: bool,
    pub ink: bool,
}

fn ink_strokes(doc: &BaseDocument, parts: &[Part], scale: f64) -> Vec<Stroke> {
    parts
        .iter()
        .filter_map(|p| {
            p.ink
                .as_ref()?
                .stroke(doc, doc.get_element_by_id(&p.element)?, scale)
        })
        .collect()
}

/// `data-wheel`'s words: `move`, or `move hold`, separated by whitespace;
/// anything else does not move the element.
fn wheel_words(value: &str) -> Option<bool> {
    let mut words = value.split_ascii_whitespace();
    if words.next() != Some("move") {
        return None;
    }
    match (words.next(), words.next()) {
        (None, _) => Some(false),
        (Some("hold"), None) => Some(true),
        _ => None,
    }
}

/// A `data-pan-gain`: a decimal from 0.1 to 10.
fn gain(value: &str) -> Option<f64> {
    let decimal = value.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let gain: f64 = value.parse().ok().filter(|_| decimal)?;
    (0.1..=10.0).contains(&gain).then_some(gain)
}

/// How far past a limit a ratio is, 1 where only rounding says it is.
fn past(ratio: f64) -> f64 {
    if (ratio - 1.0).abs() < 1e-9 {
        1.0
    } else {
        ratio
    }
}

/// The value of the property a release starts from, on the element with id
/// `id`: a number, 0 where it is none.
fn property_value(doc: &BaseDocument, id: &str, release: &Release) -> f64 {
    release
        .property()
        .zip(doc.get_element_by_id(id))
        .and_then(|(name, node)| doc.resolved_style_value(node, name).trim().parse().ok())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::wheel_words;

    #[test]
    fn data_wheel_takes_move_and_move_hold_alone() {
        assert_eq!(wheel_words("move"), Some(false));
        assert_eq!(wheel_words(" move "), Some(false));
        assert_eq!(wheel_words("move hold"), Some(true));
        assert_eq!(wheel_words("\tmove\n  hold "), Some(true));
        for other in [
            "",
            "hold",
            "hold move",
            "move hold hold",
            "move coast",
            "moves",
        ] {
            assert_eq!(wheel_words(other), None, "{other:?}");
        }
    }
}
