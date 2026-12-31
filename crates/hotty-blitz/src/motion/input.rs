//! What the user does to a stage: the pointer, the fingers, the wheel and a
//! pinch, as the pose they move and the action they commit to (SPEC §9.12).

use super::plan::Zone;
use super::*;
use crate::body::{Detail, float};
use crate::input::{
    Device, Event, Phase, PinchInput, PinchPhase, PointerInput, ScrollInput, ScrollPhase,
};

pub(super) struct Drag {
    start: Point,
    last: Point,
    time: Instant,
    down: Instant,
    velocity: Point,
    /// The view that was pressed, and its map. None and an empty map for a
    /// press on the ground of a stage with a camera, or on a view without
    /// a map there: it moves the camera and nothing else.
    view: Option<View>,
    zone: Zone,
    axis: Option<usize>,
    action: String,
    progress: f32,
    moved: bool,
    held: bool,
    can_sort: bool,
    caught: bool,
    /// The button that began it, as the DOM numbers it. Any that a stage
    /// takes moves it, and only the primary's click is a tap (SPEC §9).
    button: u32,
    /// The finger whose it is; none for a mouse's or a pen's.
    finger: Option<u64>,
}
pub(super) struct Wheel {
    action: String,
    axis: usize,
    sign: f32,
    travel: Point,
    rest: Instant,
    threshold: f32,
}
pub(super) struct Pinch {
    origin: Point,
    span: f32,
    camera: Option<[f32; 3]>,
    progress: f32,
    /// Two fingers on the screen make it, not a touchpad.
    fingers: bool,
}
/// What has a stage's camera (`phase`, SPEC §9.12).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Had {
    /// Neither an input nor the camera's own way.
    #[default]
    Rest,
    /// An input that can move it is down on the stage: a finger, a button,
    /// or a touchpad's direct scroll or pinch.
    Held,
    /// It was let go and moves on by itself.
    Coast,
}
impl Had {
    fn name(self) -> &'static str {
        match self {
            Had::Rest => "rest",
            Had::Held => "held",
            Had::Coast => "coast",
        }
    }
}
/// What was down when a new plan or a committed action ended the input: it
/// moves nothing and brings no report until it is up. What comes down after
/// that is a new input, though one of these still rests on the glass.
#[derive(Default)]
pub(super) struct Dead {
    fingers: std::collections::BTreeSet<u64>,
    button: bool,
    scroll: bool,
    pinch: bool,
}
/// The platform's momentum after a touchpad's direct scroll.
pub(super) enum Momentum {
    /// The scroll ended, and until then its first momentum may still come:
    /// the camera is held as it was told, and is at rest if none comes.
    Awaited(Instant),
    /// It runs, and has stopped if no more of it comes until then.
    Running(Instant),
}
/// How long a direct scroll's end waits for the momentum's first event,
/// and after which pause a momentum that nobody ended is over.
const MOMENTUM_WAIT: Duration = Duration::from_millis(50);
const MOMENTUM_PAUSE: Duration = Duration::from_millis(100);
/// An action the user committed to, for the program.
pub(crate) struct Outcome {
    rev: i64,
    camera: [f32; 3],
    travel: Point,
    pub(super) drop: String,
    pub(super) action: String,
}
impl Stage {
    /// What has the camera now.
    fn has(&self) -> Had {
        if self.plan.camera.is_none() {
            return Had::Rest;
        }
        let fingers = self.touching && !self.fingers.is_empty();
        let awaited = matches!(self.momentum, Some(Momentum::Awaited(_)));
        if self.drag.is_some() || self.pinch.is_some() || self.scrolling || fingers || awaited {
            Had::Held
        } else if self.coast.is_some() || self.momentum.is_some() {
            Had::Coast
        } else {
            Had::Rest
        }
    }
    /// Tells the program what has the camera, if that is not what it was
    /// told last: at once, with the camera as it is, and in place of a
    /// report that waits. `cut`: at rest because the input was cancelled.
    pub(super) fn tell(&mut self, cut: bool) {
        let has = self.has();
        let Some(camera) = self.plan.camera else {
            self.told = Had::Rest;
            return;
        };
        if has == self.told {
            return;
        }
        self.told = has;
        self.camera_due = None;
        self.camera_sent = Some(camera);
        self.notched = false;
        self.said.push(Event {
            kind: "camera",
            target: String::new(),
            detail: Some(Detail::Camera {
                rev: self.plan.rev,
                camera: camera.map(float),
                phase: Some(has.name()),
                cut: cut && has == Had::Rest,
            }),
        });
    }
    /// A new plan or a committed action ends what the user does with the
    /// camera: it is at rest, no report says so, and what is down brings
    /// nothing more (SPEC §9.12).
    pub(super) fn kill(&mut self) {
        self.bury();
        self.drag = None;
        self.pinch = None;
        self.coast = None;
        self.momentum = None;
        self.told = Had::Rest;
    }
    /// What is down brings nothing more until it is up.
    fn bury(&mut self) {
        self.dead.fingers.extend(self.fingers.keys().copied());
        self.dead.button |= self.drag.as_ref().is_some_and(|d| d.finger.is_none());
        self.dead.scroll |= self.scrolling || self.momentum.is_some();
        self.dead.pinch |= self.pinch.as_ref().is_some_and(|g| !g.fingers);
        self.fingers.clear();
        self.scrolling = false;
        self.touching = false;
    }
    /// The window lost the focus, or the host ended the input itself: what
    /// holds the camera is cancelled there, and the report says `cut`. A
    /// camera that was let go moves on.
    pub(crate) fn cut(&mut self) {
        let fingers = self.touching && !self.fingers.is_empty();
        if self.plan.camera.is_none()
            || !(self.drag.is_some() || self.pinch.is_some() || self.scrolling || fingers)
        {
            return;
        }
        self.bury();
        if self.pinch.is_some() {
            self.end_pinch(true);
        } else if self.drag.is_some() {
            self.rollback();
        }
        self.momentum = None;
        self.tell(true);
    }
    /// The scroll that holds this camera, or its momentum, began anew,
    /// ended or stopped over something else than this stage, where the
    /// pointer is by now. An end is the fingers' lift, and a new begin
    /// without one is a scroll whose end the host never heard: cut.
    pub(crate) fn scroll_elsewhere(&mut self, phase: ScrollPhase, cancel: bool) {
        let held = std::mem::take(&mut self.scrolling);
        if phase != ScrollPhase::End {
            self.dead.scroll = false;
        }
        if !held && self.momentum.is_none() {
            return;
        }
        let now = Instant::now();
        match phase {
            ScrollPhase::End if held => {
                self.momentum =
                    (!cancel && self.flings).then(|| Momentum::Awaited(now + MOMENTUM_WAIT));
                self.momentum_due(now);
                self.tell(cancel);
            }
            ScrollPhase::End => {}
            _ => {
                self.momentum = None;
                self.tell(held);
            }
        }
    }
    /// What the clock alone does to a camera that nobody draws: a coast is
    /// over where it would have come to rest, and so is a momentum that
    /// stopped coming.
    pub(super) fn settle_unseen(&mut self, now: Instant) {
        if let Some((_, [vx, vy])) = self.coast.take() {
            self.pan(vx * 0.275, vy * 0.275);
        }
        self.momentum_due(now);
        self.tell(false);
    }
    /// When the clock alone changes what has the camera.
    pub(super) fn phase_due(&self, now: Instant) -> Option<Instant> {
        match self.momentum {
            Some(Momentum::Awaited(t) | Momentum::Running(t)) => Some(t),
            None => self.coast.map(|_| now),
        }
    }
    /// A momentum that was awaited did not come, or one that ran stopped.
    fn momentum_due(&mut self, now: Instant) {
        if let Some(Momentum::Awaited(t) | Momentum::Running(t)) = self.momentum {
            if now >= t {
                self.momentum = None;
            } else {
                self.due = Some(self.due.map_or(t, |d| d.min(t)));
            }
        }
    }
    /// The reports of what has the camera that wait, and the `motion`
    /// event of an action.
    pub(crate) fn effects(&mut self, name: &str, result: Option<Outcome>) -> Vec<Effect> {
        let mut out: Vec<_> = self
            .said
            .drain(..)
            .map(|e| Effect::Reply(e.encode(name)))
            .collect();
        let Some(o) = result else { return out };
        let e = Event {
            kind: "motion",
            target: o.action,
            detail: Some(Detail::Motion {
                rev: o.rev,
                travel: o.travel.map(float),
                drop: o.drop,
                camera: o.camera.map(float),
            }),
        };
        out.push(Effect::Reply(e.encode(name)));
        out
    }
    /// The `camera` event that is due at `now`, if one is.
    pub(super) fn camera_moved(&mut self, name: &str, now: Instant) -> Option<Effect> {
        self.camera_due.filter(|t| *t <= now)?;
        self.camera_due = None;
        self.camera_sent = self.plan.camera;
        let e = Event {
            kind: "camera",
            target: String::new(),
            detail: Some(Detail::Camera {
                rev: self.plan.rev,
                camera: self.plan.camera?.map(float),
                phase: (!std::mem::take(&mut self.notched)).then(|| self.told.name()),
                cut: false,
            }),
        };
        Some(Effect::Reply(e.encode(name)))
    }
    /// The `landed` event, once a plan's move or a steered one is over
    /// (SPEC §9.14): when the time of its last pose has come, which was
    /// made ahead of it for the frame that shows it. The host is woken for
    /// it (`lands_at`) and makes no picture.
    pub(super) fn landing(&mut self, name: &str, now: Instant) -> Option<Effect> {
        if !self.tells || self.flight.is_some() || self.lands.is_some_and(|t| t > now) {
            return None;
        }
        self.lands = None;
        self.tells = false;
        let e = Event {
            kind: "landed",
            target: String::new(),
            detail: Some(Detail::Landed { rev: self.plan.rev }),
        };
        Some(Effect::Reply(e.encode(name)))
    }
    /// When `landed` is still to be told for a last pose that is made.
    pub(super) fn lands_at(&self) -> Option<Instant> {
        self.lands.filter(|_| self.tells && self.flight.is_none())
    }
    /// The program does something to the stage whose last pose is made:
    /// that move is over, and its `landed` goes first.
    pub(crate) fn landing_first(&mut self, name: &str) -> Option<Effect> {
        let at = self.lands.take()?;
        self.landing(name, at)
    }
    /// What the user's input made the stage say. Where it took the stage
    /// in hand, a move whose last pose is made is over, and its `landed`
    /// goes before anything of the gesture.
    pub(crate) fn effects_of_input(&mut self, name: &str, result: Option<Outcome>) -> Vec<Effect> {
        let taken = result.is_some() || !self.said.is_empty() || self.by_hand();
        let first = taken.then(|| self.landing_first(name)).flatten();
        first
            .into_iter()
            .chain(self.effects(name, result))
            .collect()
    }
    fn hit(&self, p: Point) -> Option<View> {
        self.pose
            .iter()
            .rev()
            .find(|v| v.hit.is_some() && v.contains(p))
            .cloned()
    }
    /// Commits to `action`: the stage takes no other until the program's
    /// next plan, and shows the action's route to its end, if it has one.
    fn activate(&mut self, action: String, travel: Point, drop: String) -> Option<Outcome> {
        if action.is_empty() {
            return None;
        }
        self.kill();
        self.pending.clone_from(&action);
        if let Some(route) = self.plan.routes.get(&action) {
            let to = self.project(&route.views, route.camera);
            let shift = route.shift;
            let ms = if self.plan.ms == 0 {
                duration()
            } else {
                self.plan.ms
            };
            if !self.settle(&action, true) {
                self.animate(to, shift, ms, None);
            }
        }
        Some(Outcome {
            action,
            rev: self.plan.rev,
            camera: self.plan.camera.unwrap_or([0., 0., 1.]),
            travel,
            drop,
        })
    }
    fn scroll_by(&mut self, key: &str, dy: f32) {
        let max = self
            .plan
            .views
            .iter()
            .filter(|v| v.scroll == key)
            .filter_map(|v| v.clip.map(|[_, y, _, h]| v.r[1] + v.r[3] - y - h))
            .fold(0., f32::max);
        let offset = self.offsets.entry(key.into()).or_default();
        *offset = (*offset + dy).clamp(0., max);
        self.pose = self.base();
        self.flight = None;
        self.wake();
    }
    fn pan(&mut self, dx: f32, dy: f32) {
        if let Some(c) = &mut self.plan.camera {
            c[0] = (c[0] + dx).clamp(-1e6, 1e6);
            c[1] = (c[1] + dy).clamp(-1e6, 1e6);
            self.pose = self.base();
            self.flight = None;
            self.wake();
        }
    }
    /// `at`: the time the pose is of (`frame_time`), which the coast goes
    /// by, and `next` when its next pose is due; what waits goes by `now`.
    pub(super) fn inertia(&mut self, now: Instant, at: Instant, next: Instant) {
        if let Some((last, [vx, vy])) = self.coast {
            let dt = at.saturating_duration_since(last).as_secs_f32();
            let decay = (-dt / 0.275).exp();
            self.pan(vx * 0.275 * (1. - decay), vy * 0.275 * (1. - decay));
            self.coast =
                (vx.hypot(vy) * decay > 25.).then_some((at.max(last), [vx * decay, vy * decay]));
            self.due = self.coast.map(|_| next);
        }
        self.momentum_due(now);
        if let Some(w) = &self.wheel {
            self.due = Some(self.due.map_or(w.rest, |t| t.min(w.rest)));
        }
        if let Some(d) = &mut self.drag
            && d.can_sort
            && !d.moved
            && !d.held
        {
            let at = d.down + Duration::from_millis(380);
            if now >= at {
                d.held = true;
            } else {
                self.due = Some(self.due.map_or(at, |t| t.min(at)));
            }
        }
    }
    /// `acts`: a wheel's notch zooms, which opens what it reaches at 1.5.
    /// An input that holds the camera opens nothing, then or at its lift:
    /// the program decides at the lift, whose report has the scale.
    fn zoom(&mut self, old: [f32; 3], p: Point, at: Point, k: f32, acts: bool) -> Option<Outcome> {
        let growing = k > old[2];
        let k = k.clamp(0.035, 1.5);
        let [x, y, z] = old;
        self.plan.camera = Some([
            (at[0] - (p[0] - x) * k / z).clamp(-1e6, 1e6),
            (at[1] - (p[1] - y) * k / z).clamp(-1e6, 1e6),
            k,
        ]);
        self.pose = self.base();
        self.flight = None;
        self.wake();
        if acts
            && k >= 1.5
            && growing
            && let Some(view) = self.hit(at)
            && view.world
        {
            return self.activate(view.hit.unwrap().tap, [0.; 2], String::new());
        }
        None
    }
    // Keep the original endpoints on release. Restarting from the
    // partially translated layers would add the entrance offset twice.
    fn settle(&mut self, action: &str, commit: bool) -> bool {
        let Some((id, p)) = self.scrubbed.take() else {
            return false;
        };
        if id != action {
            return false;
        }
        let Some(route) = self.plan.routes.get(&id) else {
            return false;
        };
        let end = if commit { 1. } else { 0. };
        (self.grid, self.named, self.shown) = (None, None, None);
        self.flight = Some(Flight {
            begun: true,
            start: Instant::now(),
            from: self.base(),
            to: self.project(&route.views, route.camera),
            seconds: ((end - p).abs() * 0.4).clamp(0.001, 0.28),
            shift: route.shift,
            range: [p, end],
            ease: None,
            land: (!commit).then(|| self.base()),
            hold: None,
        });
        self.wake();
        true
    }
    pub(super) fn scrub(&mut self, action: &str, progress: f32) {
        if self.reduced {
            return;
        }
        if let Some(route) = self.plan.routes.get(action) {
            self.scrubbed = Some((action.to_owned(), progress));
            self.pose = blend(
                &self.base(),
                &self.project(&route.views, route.camera),
                progress,
                route.shift,
            );
            self.flight = None;
            self.wake();
        }
    }
    fn rollback(&mut self) {
        self.drag = None;
        self.pinch = None;
        self.hover.clear();
        self.coast = None;
        if let Some((id, _)) = self.scrubbed.clone()
            && self.settle(&id, false)
        {
            return;
        }
        let base = self.base();
        self.animate(base.clone(), [0.; 2], 180, Some(base));
    }
    fn magnify(&mut self, at: Point, ratio: f32) -> Option<Outcome> {
        let g = self.pinch.as_mut()?;
        if let Some(camera) = g.camera {
            let origin = g.origin;
            return self.zoom(camera, origin, at, camera[2] * ratio, false);
        }
        let p = ((1. - ratio) / 0.52).clamp(0., 1.);
        g.progress = p;
        self.scrub(&self.plan.reveal.clone(), p);
        None
    }
    fn end_pinch(&mut self, cancel: bool) -> Option<Outcome> {
        let g = self.pinch.take()?;
        if cancel {
            self.plan.camera = g.camera;
            self.rollback();
        } else if g.camera.is_none() {
            if g.progress > 0.27 {
                return self.activate(self.plan.reveal.clone(), [0.; 2], String::new());
            }
            self.rollback();
        }
        None
    }
    /// A touchpad's pinch.
    pub(crate) fn pinch(&mut self, p: &PinchInput) -> Option<Outcome> {
        let held = self.has() == Had::Held;
        let out = self.pinched(p);
        self.tell(held && p.phase == PinchPhase::Cancel);
        out
    }
    fn pinched(&mut self, p: &PinchInput) -> Option<Outcome> {
        let ends = matches!(p.phase, PinchPhase::End | PinchPhase::Cancel);
        if self.dead.pinch {
            if p.phase != PinchPhase::Begin {
                self.dead.pinch = !ends;
                return None;
            }
            self.dead.pinch = false;
        }
        if !self.pending.is_empty() || self.steer.is_some() {
            // Its end is its end, though the stage takes nothing now.
            if ends && self.pinch.as_ref().is_some_and(|g| !g.fingers) {
                self.pinch = None;
            }
            return None;
        }
        let at = [p.x / self.scale, p.y / self.scale];
        if !at.into_iter().all(bounded) || !p.scale.is_finite() {
            return None;
        }
        match p.phase {
            PinchPhase::Begin => {
                self.start_pinch(at, 1., false);
                None
            }
            PinchPhase::Update => self.magnify(at, p.scale as f32),
            PinchPhase::End | PinchPhase::Cancel => self.end_pinch(p.phase == PinchPhase::Cancel),
        }
    }
    fn start_pinch(&mut self, at: Point, span: f32, fingers: bool) {
        self.drag = None;
        self.scrubbed = None;
        self.flight = None;
        self.coast = None;
        self.hover.clear();
        self.pose = self.base();
        self.wake();
        self.pinch = Some(Pinch {
            origin: at,
            span: span.max(1.),
            camera: self.plan.camera,
            progress: 0.,
            fingers,
        });
    }
    /// A button's or a finger's press, move and end.
    pub(crate) fn pointer(&mut self, p: &PointerInput) -> Option<Outcome> {
        let held = self.has() == Had::Held;
        let out = self.pointed(p);
        self.tell(held && p.phase == Phase::Cancel);
        out
    }
    fn pointed(&mut self, p: &PointerInput) -> Option<Outcome> {
        let at = [p.x / self.scale, p.y / self.scale];
        let touch = p.device == Device::Touch;
        let ends = matches!(p.phase, Phase::Up | Phase::Cancel);
        let known = at.into_iter().all(bounded);
        if touch && self.dead.fingers.contains(&p.id) {
            if ends {
                self.dead.fingers.remove(&p.id);
            }
            return None;
        }
        if !touch && self.dead.button {
            match p.phase {
                Phase::Move => return None,
                Phase::Up | Phase::Cancel => {
                    self.dead.button = false;
                    return None;
                }
                Phase::Down => self.dead.button = false,
                _ => {}
            }
        }
        // The fingers that are down, also while the stage takes nothing: a
        // plan that comes then ends them with the rest.
        if touch {
            match p.phase {
                Phase::Down | Phase::Move if known => {
                    self.fingers.insert(p.id, at);
                }
                Phase::Cancel | Phase::Up => {
                    self.fingers.remove(&p.id);
                    self.touching &= !self.fingers.is_empty();
                }
                _ => {}
            }
        }
        if !self.pending.is_empty() || self.steer.is_some() || !known {
            // Its end is its end, though the stage takes nothing now.
            if ends {
                if self
                    .drag
                    .as_ref()
                    .is_some_and(|d| d.finger == touch.then_some(p.id))
                {
                    self.drag = None;
                }
                if touch && self.pinch.as_ref().is_some_and(|g| g.fingers) {
                    self.pinch = None;
                }
            }
            return None;
        }
        let now = Instant::now();
        if touch {
            if ends && self.pinch.is_some() {
                return self.end_pinch(p.phase == Phase::Cancel);
            }
            if self.fingers.len() >= 2 {
                let mut all = self.fingers.values();
                let a = all.next().unwrap();
                let b = all.next().unwrap();
                let center = [(a[0] + b[0]) / 2., (a[1] + b[1]) / 2.];
                let span = (a[0] - b[0]).hypot(a[1] - b[1]);
                if let Some(g) = &self.pinch {
                    return self.magnify(center, span / g.span);
                }
                self.start_pinch(center, span, true);
                self.touching = true;
                return None;
            }
        }
        match p.phase {
            Phase::Down => {
                // A press with Alt is the program's, for a mouse and a pen
                // only: a finger's stays the stage's (SPEC §9.2).
                let programs = p.mods.alt && p.device != Device::Touch;
                if self.drag.is_some() || p.button > 1 || programs {
                    return None;
                }
                if self.wheel.take().is_some() {
                    self.scrubbed = None;
                    self.pose = self.base();
                }
                let caught = self.coast.take().is_some();
                self.hover.clear();
                self.wake();
                // A camera lets the user pan the world by dragging, and asks
                // for no view under the press (SPEC §9.12): the ground, and
                // a view without a map, which stops no press, hold it too.
                // Such a press taps nothing and has no action.
                let view = self.hit(at);
                if view.is_none() && (self.plan.camera.is_none() || self.live_cell_at(at)) {
                    return None;
                }
                let zone = view
                    .as_ref()
                    .and_then(|v| v.hit.clone())
                    .unwrap_or_default();
                let can_sort = !zone.reorder.is_empty() && p.device != Device::Mouse;
                self.drag = Some(Drag {
                    start: at,
                    last: at,
                    time: now,
                    down: now,
                    velocity: [0.; 2],
                    view,
                    zone,
                    axis: None,
                    action: String::new(),
                    progress: 0.,
                    moved: false,
                    held: false,
                    can_sort,
                    caught,
                    button: p.button,
                    finger: touch.then_some(p.id),
                });
                self.touching |= touch;
            }
            Phase::Hold => {
                if let Some(d) = &mut self.drag
                    && d.can_sort
                    && !d.moved
                {
                    d.held = true;
                }
            }
            Phase::Cancel => self.rollback(),
            Phase::Leave => {
                if !self.hover.is_empty() {
                    self.hover.clear();
                    self.wake();
                }
            }
            Phase::Move if self.drag.is_none() => {
                let tip = self
                    .hit(at)
                    .and_then(|v| v.hit)
                    .map(|h| h.tip)
                    .unwrap_or_default();
                if self.hover != tip {
                    self.hover = tip;
                    self.wake();
                }
            }
            Phase::Move | Phase::Up => {
                let mut d = self.drag.take()?;
                let travel = [at[0] - d.start[0], at[1] - d.start[1]];
                let [dx, dy] = travel;
                if !d.moved
                    && dx.abs().max(dy.abs()) >= if self.plan.camera.is_some() { 4. } else { 8. }
                {
                    d.moved = true;
                    let vertical = dy.abs() > dx.abs();
                    d.axis = Some(usize::from(vertical));
                    if vertical && !d.can_sort && !d.zone.reorder.is_empty() {
                        d.held = true;
                    }
                    d.action = if d.held {
                        &d.zone.reorder
                    } else if !d.zone.resize.is_empty()
                        && d.view
                            .as_ref()
                            .is_some_and(|v| vertical == (v.r[2] > v.r[3]))
                    {
                        &d.zone.resize
                    } else if vertical {
                        if dy < 0. { &d.zone.up } else { &d.zone.down }
                    } else if dx < 0. {
                        &d.zone.left
                    } else {
                        &d.zone.right
                    }
                    .clone();
                }
                if d.moved {
                    if d.held
                        && let Some(mut ghost) = d.view.clone()
                    {
                        self.pose = self.base();
                        ghost.r[0] += dx;
                        ghost.r[1] += dy;
                        ghost.alpha = 0.8;
                        ghost.clip = None;
                        ghost.hit = None;
                        self.pose.push(ghost);
                        self.wake();
                    } else if self.plan.camera.is_some() {
                        let delta = [at[0] - d.last[0], at[1] - d.last[1]];
                        if delta != [0.; 2] {
                            let dt = now.duration_since(d.time).as_secs_f32().max(0.008);
                            d.velocity = delta.map(|n| (n / dt).clamp(-2800., 2800.));
                            d.time = now;
                            self.pan(delta[0], delta[1]);
                        }
                    } else if let Some(scroll) = d
                        .view
                        .as_ref()
                        .map(|v| &v.scroll)
                        .filter(|s| d.action.is_empty() && !s.is_empty())
                    {
                        self.scroll_by(scroll, d.last[1] - at[1]);
                    } else if let Some(v) = d
                        .view
                        .as_ref()
                        .filter(|_| !d.zone.resize.is_empty() && d.action == d.zone.resize)
                    {
                        let delta = if v.r[2] > v.r[3] { dy } else { dx };
                        let key = format!("{}{}", d.action, if delta < 0. { "L" } else { "R" });
                        if let Some(r) = self.plan.routes.get(&key) {
                            self.scrub(&key, (delta.abs() / r.distance.max(1.)).min(1.));
                        }
                    } else if let Some(route) = self.plan.routes.get(&d.action) {
                        let n = travel[d.axis.unwrap()];
                        let sign = if d.action == d.zone.left || d.action == d.zone.up {
                            -1.
                        } else {
                            1.
                        };
                        d.progress = n * sign;
                        self.scrub(
                            &d.action,
                            (d.progress / route.distance.max(1.)).clamp(0., 1.),
                        );
                    }
                }
                d.last = at;
                if p.phase != Phase::Up {
                    self.drag = Some(d);
                    return None;
                }
                if !d.moved {
                    if !d.caught && !d.held && d.button == 0 {
                        return self.activate(d.zone.tap, travel, String::new());
                    }
                } else if d.held {
                    self.pose = self.base();
                    self.wake();
                    let drop = self.hit(at).and_then(|v| v.hit)?.reorder;
                    if !drop.is_empty() {
                        return self.activate(d.zone.reorder, travel, drop);
                    }
                } else if self.plan.camera.is_some() {
                    if !self.reduced && now.duration_since(d.time) < Duration::from_millis(95) {
                        (self.grid, self.named, self.shown) = (None, None, None);
                        self.coast = Some((now, d.velocity));
                        self.wake();
                    }
                } else if !d.action.is_empty() {
                    if d.action == d.zone.resize
                        || self
                            .plan
                            .routes
                            .get(&d.action)
                            .is_some_and(|r| d.progress >= r.threshold)
                    {
                        return self.activate(d.action, travel, String::new());
                    }
                    self.rollback();
                }
            }
        }
        None
    }
    pub(super) fn rest_wheel(&mut self, now: Instant) -> Option<Outcome> {
        if self.wheel.as_ref()?.rest > now {
            return None;
        }
        let w = self.wheel.take()?;
        if w.sign * w.travel[w.axis] >= w.threshold {
            self.wheel_until = Some(now + Duration::from_millis(150));
            self.activate(w.action, w.travel, String::new())
        } else {
            self.rollback();
            None
        }
    }

    /// A wheel's notch, or a step of a touchpad's scroll. `cancel`: the
    /// platform cancelled the scroll, with its end.
    pub(crate) fn wheel(
        &mut self,
        w: &ScrollInput,
        delta: (f64, f64),
        cancel: bool,
    ) -> Option<Outcome> {
        let held = self.has() == Had::Held;
        let out = self.wheeled(w, delta, cancel);
        self.tell(held && cancel);
        out
    }
    fn wheeled(&mut self, w: &ScrollInput, delta: (f64, f64), cancel: bool) -> Option<Outcome> {
        let now = Instant::now();
        let fresh = matches!(w.phase, ScrollPhase::None | ScrollPhase::Begin);
        if std::mem::replace(&mut self.dead.scroll, false) && !fresh {
            // The rest of a scroll that a plan ended, to the end of its
            // momentum.
            self.dead.scroll = w.phase != ScrollPhase::MomentumEnd;
            return None;
        }
        let pt = [w.x / self.scale, w.y / self.scale];
        let (mut dx, mut dy) = (delta.0 as f32, delta.1 as f32);
        if dx == 0. && w.mods.shift {
            dx = dy;
            dy = 0.;
        }
        let taken = self.pending.is_empty()
            && self.drag.is_none()
            && self.pinch.is_none()
            && self.steer.is_none();
        // What has the camera, also where the stage takes nothing now: a
        // scroll's end is its end.
        let held = self.scrolling;
        match w.phase {
            ScrollPhase::Begin => {
                self.momentum = None;
                self.scrolling = taken && self.stops && self.plan.camera.is_some();
            }
            ScrollPhase::End => {
                self.scrolling = false;
                self.momentum = (held && !cancel && self.flings)
                    .then(|| Momentum::Awaited(now + MOMENTUM_WAIT));
                self.momentum_due(now);
            }
            ScrollPhase::Momentum if self.momentum.is_some() => {
                self.momentum = Some(Momentum::Running(now + MOMENTUM_PAUSE));
                self.momentum_due(now);
            }
            ScrollPhase::MomentumEnd => {
                self.momentum = None;
                return None;
            }
            _ => {}
        }
        if ![dx, dy, pt[0], pt[1]].into_iter().all(bounded) || !taken {
            return None;
        }
        // A scroll that says where it begins and ends holds the camera,
        // and so does the momentum that the platform sends after it. Any
        // other is a wheel, whose stop nobody can tell.
        let phased = held || self.scrolling || self.momentum.is_some();
        if !phased && self.has() == Had::Held {
            // A wheel does nothing while a finger holds the camera.
            return None;
        }
        if self.coast.take().is_some() {
            // What ends a coast says so before it moves anything.
            self.tell(false);
        }
        if self.wheel_until.is_some_and(|t| t > now) && w.phase != ScrollPhase::Begin {
            self.wheel_until = Some(now + Duration::from_millis(150));
            return None;
        }
        if let Some(c) = self.plan.camera {
            if w.mods.ctrl || (!w.precise && dx == 0.) {
                if dy == 0. {
                    return None;
                }
                let rate = if w.precise { 0.009 } else { 0.0095 };
                let acts = !phased;
                let output = self.zoom(c, pt, pt, c[2] * (-dy * rate).exp(), acts);
                if output.is_some() {
                    self.wheel_until = Some(now + Duration::from_millis(240));
                }
                self.notched |= !phased && output.is_none();
                return output;
            }
            self.pan(-dx, -dy);
            self.notched |= !phased && (dx != 0. || dy != 0.);
            return None;
        }
        if let Some(burst) = self.wheel.as_mut() {
            burst.travel[0] -= dx;
            burst.travel[1] -= dy;
            let travel = burst.sign * burst.travel[burst.axis];
            let crossed = travel >= burst.threshold;
            burst.rest = if matches!(w.phase, ScrollPhase::End | ScrollPhase::Momentum) {
                now
            } else {
                now + Duration::from_millis(if crossed { 55 } else { 100 })
            };
            let action = burst.action.clone();
            let distance = self.plan.routes[&action].distance.max(1.);
            self.scrub(&action, (travel / distance).clamp(0., 1.));
            self.wake();
            return None;
        }
        let view = self.hit(pt)?;
        let z = view.hit?;
        let action = if w.mods.ctrl && dy > 0. {
            self.plan.reveal.clone()
        } else if dx.abs() > dy.abs() {
            if dx > 0. { z.left } else { z.right }
        } else if dy > 0. {
            z.up
        } else {
            z.down
        };
        if !action.is_empty() && (dx.abs() + dy.abs()) > 0. {
            if w.precise
                && let Some(route) = self.plan.routes.get(&action)
            {
                let axis = usize::from(dy.abs() >= dx.abs());
                let threshold = if w.mods.ctrl { 15. } else { route.threshold };
                self.wheel = Some(Wheel {
                    action,
                    axis,
                    sign: -[dx, dy][axis].signum(),
                    travel: [0.; 2],
                    rest: now,
                    threshold,
                });
                return self.wheeled(w, delta, cancel);
            }
            self.wheel_until = Some(now + Duration::from_millis(150));
            return self.activate(action, [-dx, -dy], String::new());
        }
        if !view.scroll.is_empty() {
            self.scroll_by(&view.scroll, dy);
        }
        None
    }
}
