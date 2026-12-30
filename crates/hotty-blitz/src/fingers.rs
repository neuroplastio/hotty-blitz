//! The pointers' input of hotty 0.10 (SPEC §9, §9.1, §9.8, §9.9): one way
//! in for a mouse, a pen, a finger and a touchpad ([`Host::input`],
//! [`Host::scroll`], [`Host::pinch`]); a drag per finger; the gestures of
//! two fingers and of a touchpad's pinch; the wheel an element takes; and
//! the `pointer` the program hears when the kind changes.

use crate::body::Detail;
use crate::input::{
    self, CellsInput, CellsTouch, Device, Event, InputOutcome, Mods, Phase, PinchInput, PinchPhase,
    PointerInput, PointerKind, ScrollInput, ScrollPhase, ScrollUnit, Touch, TouchOutcome,
    TouchPhase, WheelOutcome,
};
use crate::{Effect, Host, TAP_SLOP, enter, pans_along, surface};

/// A finger down on a surface (SPEC §9.1).
pub(crate) struct Finger {
    /// The platform's id for it, from its touch to its lift.
    pub id: u64,
    /// The program's `finger`: the lowest no other finger down held when
    /// it touched.
    pub number: u32,
    pub surface: String,
    pub start: (f32, f32),
    pub at: (f32, f32),
    pub mods: Mods,
    pub pans: (bool, bool),
    pub touch: Touch,
    pub tap: bool,
    /// The surface took the touch as a context gesture (SPEC §9.1).
    /// The rest of the touch is the surface's and reports nothing.
    pub context_menu: bool,
    /// It does nothing more until it lifts (SPEC §9.1, §9.8): `touch`
    /// says whose it is meanwhile.
    pub idle: bool,
    /// The element with `gesture` around the one it touched, by id (§9.8).
    pub gesture: Option<String>,
    /// When it touched: a drag it becomes counts its points from then
    /// (§9.1).
    pub down: input::Stamp,
    /// Its screen point less its point on the surface, in device pixels,
    /// as the terminal last told where it is (`Host::input_cells`): input
    /// zones beneath are hit there (§9.13).
    pub offset: Option<(f32, f32)>,
}

impl Finger {
    /// A pan under way: the terminal's, past the slop.
    fn pans_now(&self) -> bool {
        !self.idle && self.touch == Touch::Terminal && !self.tap
    }

    /// A drag under way.
    fn drags(&self) -> bool {
        !self.idle && self.touch == Touch::Surface && !self.context_menu
    }
}

/// A gesture of fingers, or of a touchpad's pinch (SPEC §9.8).
pub(crate) struct Recogniser {
    pub surface: String,
    /// The element: `t`.
    target: String,
    /// The fingers in it, in the order they touched; none for a touchpad.
    members: Vec<u64>,
    /// Where each member was when the last of them touched: the slop and
    /// the start count from there.
    from: Vec<(u64, (f32, f32))>,
    started: bool,
    touchpad: bool,
    /// The modifier keys held at the touch that made it.
    mods: Mods,
    /// The touchpad's centre, in device pixels of the surface.
    centre: (f32, f32),
    scale: f64,
    angle: f64,
    /// The transform when the members last changed, and the spread and
    /// the direction between the first two then, and the turn since.
    base: (f64, f64),
    spread: f64,
    last_dir: f64,
    turn: f64,
    /// The centre at `gesturestart`, in CSS pixels, of the surface and
    /// from the element's box.
    began: ([f64; 2], [f64; 2]),
    /// The `gesture` owed at the next frame, and the last told.
    pending: Option<Event>,
    told: Option<Told>,
}

/// What a gesture's event told: its cell, its step, the bits of its scale
/// and its angle, and its fingers.
type Told = (i32, i32, Option<u64>, Option<u64>, u64, u64, u32);

/// A step of the wheel over the element a gesture's first scroll found
/// (SPEC §9.9), in CSS pixels, its kind of scroll guessed: what
/// [`Host::wheel_step`] takes.
pub(crate) struct WheelStep {
    pub device: Device,
    pub target: String,
    /// Where the pointer is, in device pixels of the surface.
    pub at: (f32, f32),
    pub dx: f64,
    pub dy: f64,
    pub mods: Mods,
    pub precise: bool,
}

/// The wheel an element takes, summed to the next frame (SPEC §9.9).
pub(crate) struct WheelSum {
    surface: String,
    target: String,
    dx: f64,
    dy: f64,
    at: (f32, f32),
    mods: Mods,
    precise: bool,
}

/// Where the wheel gesture under way goes: an element
/// that takes the wheel, from its start to its end (SPEC §9.9), and the
/// device's kind of scroll as first guessed, with the device and the Ctrl
/// it was guessed for.
#[derive(Clone, Debug, Default)]
pub(crate) struct WheelRoute {
    pub element: Option<(String, String)>,
    pub precise: Option<(bool, Device, bool)>,
}

fn dir(a: (f32, f32), b: (f32, f32)) -> f64 {
    f64::from(b.1 - a.1)
        .atan2(f64::from(b.0 - a.0))
        .to_degrees()
}

fn dist(a: (f32, f32), b: (f32, f32)) -> f64 {
    f64::from(b.0 - a.0).hypot(f64::from(b.1 - a.1))
}

/// `p` at the screen point its surface point is `offset` from.
fn on_screen(p: &PointerInput, offset: (f32, f32)) -> PointerInput {
    PointerInput {
        x: p.x + offset.0,
        y: p.y + offset.1,
        ..*p
    }
}

/// A wheel's notch: a mouse's scroll that is not precise. A touchpad's
/// scroll and a finger's pan follow the hand, and are none.
fn notch(w: &ScrollInput) -> bool {
    w.device == Device::Mouse && !w.precise
}

/// Whether `a` and `b` come from one pointer: the mouse, the pen and a
/// touchpad's pointer are one, a finger is its own by its id.
pub(crate) fn same_pointer(a: &PointerInput, b: &PointerInput) -> bool {
    let touch = |p: &PointerInput| p.device == Device::Touch;
    touch(a) == touch(b) && (!touch(a) || a.id == b.id)
}

/// Whether `moves` are all moves of one pointer ([`Host::input_moves`]).
fn one_pointer_moves(moves: &[PointerInput]) -> bool {
    moves
        .iter()
        .all(|p| p.phase == Phase::Move && same_pointer(p, &moves[0]))
}

fn mean(points: &[(f32, f32)]) -> (f32, f32) {
    let n = points.len().max(1) as f32;
    let (x, y) = points
        .iter()
        .fold((0.0, 0.0), |(x, y), p| (x + p.0, y + p.1));
    (x / n, y / n)
}

impl Host {
    /// The session is 0.12's, not 0.11's (SPEC §15; HOST.md §5).
    pub(crate) fn v012(&self) -> bool {
        self.version != "0.11"
    }

    /// The session is one that asked for 0.13.
    pub(crate) fn v013(&self) -> bool {
        self.asked_013
    }

    /// One pointer input: a mouse's, a pen's or a touchpad's pointer and
    /// buttons, or a finger's touch (SPEC §9, §9.1). `surface` is the
    /// surface it is over, or the one that holds it (a drag, a finger's
    /// touch, a press it took), counted from its top left even outside
    /// it; none for the cells, for a finger that began there.
    ///
    /// A mouse or a pen: `Move`, `Down`, `Up` and `Leave`, with the
    /// button (the DOM's number) of a press or a release; `Cancel` when
    /// the host lost it, as `Leave`. The primary button's press and
    /// release are a click's (SPEC §10.1); another is the surface's when
    /// an element takes it (§9), and a secondary one with `context` is the
    /// platform's context gesture. A press with Alt held is the program's
    /// (§9.2). `taken` says the surface took it, and the terminal reports
    /// nothing of it to the program.
    ///
    /// A finger: every phase of its touch, by its `id`. Whose it is so far
    /// comes back as `touch` (SPEC §9.1, §9.8):
    /// - `Down`: [`Touch::Undecided`] when it may drag, or may be part of
    ///   a gesture, and the terminal then holds its moves;
    ///   [`Touch::Terminal`] when the terminal may scroll with it;
    ///   [`Touch::Surface`] when it does nothing.
    /// - `Move`: `Undecided` until it has gone past [`TAP_SLOP`]; then
    ///   `Surface` if it drags or is a gesture's, or `Terminal`, a pan,
    ///   which the terminal scrolls with ([`Host::scroll`], a touch's).
    ///   A finger that was the terminal's becomes the surface's when a
    ///   gesture takes it over: the terminal stops its scroll there.
    /// - `Up`: `Surface` after a drag, a gesture or a tap (a click where
    ///   it lifted); `Terminal` after a pan or a long press.
    /// - `Cancel`: the platform cancelled the touch. Its drag ends, and so
    ///   does a gesture it was in. The finger is gone.
    /// - `Hold`: the terminal took the finger for a long press before it
    ///   dragged: over an element that takes the context gesture it is one;
    ///   over one a long press drags (`data-drag="hold"`) the drag begins,
    ///   `Surface`, and its moves and its lift are the drag's.
    /// - In the cells, `Surface` is the program's mouse (§9.6): `mouse` has
    ///   the reports the terminal makes of it.
    pub fn input(&mut self, surface: Option<&str>, p: &PointerInput) -> InputOutcome {
        self.input_at(surface, p, input::Stamp::of(p))
    }

    /// [`Host::input`], with what the terminal tells for input over cells
    /// (SPEC §9.13): `cells.screen`, where on the screen's cells a finger
    /// on a surface is, lets a gesture zone beneath that surface take two
    /// fingers no element of it asks `gesture` for. Without it a finger on
    /// a surface never reaches a zone, as with [`Host::input`].
    pub fn input_cells(
        &mut self,
        surface: Option<&str>,
        p: &PointerInput,
        cells: &crate::CellsInput,
    ) -> InputOutcome {
        self.zones.touch_screen = cells.screen.filter(|_| !cells.scrollback);
        let out = self.input(surface, p);
        self.zones.touch_screen = None;
        out
    }

    /// [`Host::input`] for an input that happened at `stamp`: one that
    /// waited for a surface rendering away.
    pub(crate) fn input_at(
        &mut self,
        surface: Option<&str>,
        p: &PointerInput,
        stamp: input::Stamp,
    ) -> InputOutcome {
        if let Some(name) = surface
            && let Some(stage) = self.motion_stage(name)
        {
            let action = stage.pointer(p);
            return InputOutcome {
                taken: true,
                touch: Touch::Surface,
                effects: stage.effects_of_input(name, action),
                ..Default::default()
            };
        }
        let kind = p.device.kind();
        let _via = input::via(Some(kind));
        let _stamp = input::stamped(stamp);
        let mut out = InputOutcome::default();
        if p.phase == Phase::Down {
            out.effects.extend(self.pointer_kind(kind, surface));
        }
        match (p.device, surface) {
            (Device::Touch, Some(name)) => {
                let o = self.finger_input(name, p);
                out.taken = o.touch == Touch::Surface;
                out.touch = o.touch;
                out.effects.extend(o.effects);
            }
            (Device::Touch, None) => {
                let o = self.cells_input(p);
                out.touch = match o.touch {
                    CellsTouch::Terminal => Touch::Terminal,
                    CellsTouch::Undecided => Touch::Undecided,
                    CellsTouch::Mouse => Touch::Surface,
                };
                out.taken = out.touch == Touch::Surface;
                out.mouse = o.mouse;
                out.effects.extend(o.effects);
            }
            (_, name) => {
                // The mouse over the cells is ""'s: a press there ends what
                // the surfaces held, and a held button's moves go on.
                let name = name.unwrap_or("");
                let kind = match p.phase {
                    Phase::Down => Some(PointerKind::Down),
                    Phase::Up => Some(PointerKind::Up),
                    Phase::Move => Some(PointerKind::Move),
                    Phase::Leave | Phase::Cancel => Some(PointerKind::Leave),
                    Phase::Hold => None,
                };
                if let Some(kind) = kind {
                    let o = if matches!(kind, PointerKind::Down | PointerKind::Up)
                        && (p.button != 0 || p.context)
                    {
                        self.route_button(
                            name, p.button, kind, p.x, p.y, p.mods, p.context, p.count,
                        )
                    } else {
                        self.pointer_routed(name, kind, p.x, p.y, p.mods, p.count)
                    };
                    out.taken = o.taken;
                    out.effects.extend(o.effects);
                }
            }
        }
        out
    }

    /// The moves of one pointer since the last input, oldest first, as one
    /// (SPEC §9.1, §9.4): what a terminal passes once a frame for a device
    /// that reports far more often. Each but the last only adds its point,
    /// at its own time, to what needs every point the platform reported: a
    /// drag's path, its ink and its release's velocity. The last is handled
    /// as [`Host::input`] handles a move, once for all of them: hit test,
    /// hover, what the host shows, and the events, at most one round.
    ///
    /// Inputs that are not all moves of one pointer (one kind, one finger)
    /// are handled one by one, as [`Host::input`] handles each. Returns what
    /// the last one made, with every input's effects.
    pub fn input_moves(&mut self, surface: Option<&str>, moves: &[PointerInput]) -> InputOutcome {
        let Some((last, rest)) = moves.split_last() else {
            return InputOutcome::default();
        };
        if !one_pointer_moves(moves) {
            let mut effects = Vec::new();
            let mut out = InputOutcome::default();
            for p in moves {
                out = self.input(surface, p);
                effects.append(&mut out.effects);
            }
            out.effects = effects;
            return out;
        }
        for p in rest {
            self.trail_at(surface, p, input::Stamp::of(p));
        }
        self.input(surface, last)
    }

    /// A move of a run that a later move of the same pointer follows
    /// ([`Host::input_moves`]), which happened at `stamp`: only a drag it
    /// moves hears it, for its path, its ink and its velocity. Anything
    /// else waits for the run's last move, which may still decide it.
    pub(crate) fn trail_at(
        &mut self,
        surface: Option<&str>,
        p: &PointerInput,
        stamp: input::Stamp,
    ) {
        let _stamp = input::stamped(stamp);
        let scale = self.config.metrics.scale.max(f32::EPSILON);
        let (x, y) = (p.x / scale, p.y / scale);
        if p.device == Device::Touch {
            let Some(name) = surface else {
                return;
            };
            if !self.finger_drags(name, p.id) {
                return;
            }
            let Some(n) = self.finger_at(p.id).map(|i| self.fingers[i].number) else {
                return;
            };
            self.use_slot(name, Some(n));
            if let Some(s) = self.surfaces.get_mut(name) {
                s.trail(x, y);
            }
            self.slot = (surface::MOUSE_SLOT, None);
            return;
        }
        if self.pinching() || self.program_press {
            return;
        }
        let Some(name) = self
            .button_hold
            .as_ref()
            .filter(|hold| hold.taken)
            .map(|hold| hold.surface.clone())
        else {
            return;
        };
        let slot = self.slot;
        if let Some(s) = self.surfaces.get_mut(&name) {
            s.use_slot(slot.0, slot.1);
            s.trail(x, y);
        }
    }

    /// How many pointer inputs reached a surface's document, for a test.
    #[doc(hidden)]
    pub fn pointer_rounds(&self) -> u64 {
        self.pointer_rounds
    }

    /// `pointer` (SPEC §9): the user pressed, touched or scrolled with
    /// another kind of pointer than the program last heard of, or the
    /// first since the query. None before any query, and over a detached
    /// surface.
    pub(crate) fn pointer_kind(
        &mut self,
        kind: &'static str,
        surface: Option<&str>,
    ) -> Option<Effect> {
        let heard = self.pointer_heard.as_mut()?;
        if *heard == Some(kind)
            || surface.is_some_and(|s| self.surfaces.get(s).is_some_and(|s| s.detached()))
        {
            return None;
        }
        *heard = Some(kind);
        let e = crate::terminal_event("pointer", &Detail::Pointer(kind));
        Some(Effect::Reply(e))
    }

    /// The slot of the pointer whose input is under way on `surface`: a
    /// finger's by its number, or the mouse's.
    fn use_slot(&mut self, surface: &str, number: Option<u32>) {
        self.slot = match number {
            Some(n) => (u64::from(n), Some(n)),
            None => (surface::MOUSE_SLOT, None),
        };
        let (key, finger) = self.slot;
        if let Some(s) = self.surfaces.get_mut(surface) {
            s.use_slot(key, finger);
        }
    }

    /// A finger on the surface it touched (SPEC §9.1, §9.8).
    fn finger_input(&mut self, surface: &str, p: &PointerInput) -> TouchOutcome {
        enter(&mut self.working, surface);
        // A tap is a click of its own (SPEC §9).
        self.click_run = None;
        // Where the finger is on the screen, told again: its surface may
        // have moved since it touched (SPEC §9.13).
        if p.phase != Phase::Down
            && let Some((x, y)) = self.zones.touch_screen
            && let Some(i) = self.finger_at(p.id)
        {
            self.fingers[i].offset = Some((x - p.x, y - p.y));
        }
        let zoned = |h: &Self| h.in_zone_gesture(p.id) || h.zones.drained.contains(&p.id);
        let out = match p.phase {
            Phase::Down => self.finger_down(surface, p),
            _ if zoned(self) => self.zone_surface_finger(p),
            Phase::Move => self.finger_move(p),
            Phase::Up => self.finger_up(p),
            Phase::Cancel | Phase::Leave => self.finger_cancel(p.id),
            Phase::Hold => self.finger_hold(p),
        };
        self.slot = (surface::MOUSE_SLOT, None);
        out
    }

    /// Whether finger `id` drags on `surface`: the surface's, past the
    /// slop, and in no gesture, so its moves only go to the surface.
    pub(crate) fn finger_drags(&self, surface: &str, id: u64) -> bool {
        let Some(f) = self.finger_at(id).map(|i| &self.fingers[i]) else {
            return false;
        };
        f.touch == Touch::Surface
            && !f.tap
            && !f.idle
            && !f.context_menu
            && f.surface == surface
            && !self
                .recogniser
                .as_ref()
                .is_some_and(|g| g.members.contains(&id))
    }

    fn finger_at(&self, id: u64) -> Option<usize> {
        self.fingers.iter().position(|f| f.id == id)
    }

    /// The cell of device pixel (`x`, `y`) of a surface, outside it too.
    pub(crate) fn cell_of(&self, (x, y): (f32, f32)) -> (i32, i32) {
        let m = self.config.metrics;
        (
            (x / m.cell_w.max(1) as f32).floor() as i32,
            (y / m.cell_h.max(1) as f32).floor() as i32,
        )
    }

    pub(crate) fn css(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let scale = self.config.metrics.scale.max(f32::EPSILON);
        (x / scale, y / scale)
    }

    fn finger_down(&mut self, surface: &str, p: &PointerInput) -> TouchOutcome {
        let mut out = TouchOutcome::default();
        // A touch stops what coasts where it is (SPEC §5.3), and holds
        // what springs back from past an edge.
        self.settle_scrolls(Some(surface));
        self.hold_bands();
        // The same finger again: the platform lost its lift.
        if self.finger_at(p.id).is_some() {
            out.effects = self.finger_cancel(p.id).effects;
        }
        let at = (p.x, p.y);
        let (cx, cy) = self.css(at);
        let cell = self.cell_of(at);
        // A backdrop takes no touch (hotty 0.6, V6-06): it is the
        // terminal's, to scroll with, and taps nothing.
        let backdrop = self.surfaces.get(surface).is_some_and(|s| s.backdrop);
        let pans = if p.mods.alt || backdrop {
            None
        } else {
            self.touch_pans(surface, p.x, p.y)
        };
        let gesture = if !p.mods.alt && !backdrop {
            self.surfaces
                .get_mut(surface)
                .and_then(|s| s.listener_at(cx, cy, cell, "gesture"))
        } else {
            None
        };
        // A finger stops a coast, and then taps nothing.
        let coasts = match self.surfaces.get_mut(surface) {
            Some(s) if !backdrop => s.cut_coasts(),
            _ => Vec::new(),
        };
        let caught = !coasts.is_empty();
        out.effects
            .extend(coasts.into_iter().map(|e| Effect::Reply(e.encode(surface))));
        let number = (0..)
            .find(|n| !self.fingers.iter().any(|f| f.number == *n))
            .unwrap_or(0);
        let mut f = Finger {
            id: p.id,
            number,
            surface: surface.to_string(),
            start: at,
            at,
            mods: p.mods,
            pans: pans.unwrap_or((true, true)),
            touch: if pans.is_some() {
                Touch::Undecided
            } else {
                Touch::Terminal
            },
            tap: !backdrop && !caught,
            context_menu: false,
            idle: false,
            gesture,
            down: input::stamp(),
            offset: self.zones.touch_screen.map(|(x, y)| (x - p.x, y - p.y)),
        };
        if let Some(effects) = self.zone_surface_down(&f, p) {
            // A gesture zone beneath has it: the surface keeps it idle.
            out.effects.extend(effects);
            f.idle = true;
            f.touch = Touch::Surface;
            f.tap = false;
            out.touch = Touch::Undecided;
            self.fingers.push(f);
            return out;
        }
        if !self.fingers.is_empty() {
            if let Some(g) = self
                .recogniser
                .as_ref()
                .filter(|g| g.surface == surface && !g.touchpad)
            {
                let target = g.target.clone();
                let inside = self
                    .surfaces
                    .get_mut(surface)
                    .is_some_and(|s| s.within(&target, cx, cy, cell));
                if inside {
                    f.touch = Touch::Surface;
                    f.tap = false;
                    self.fingers.push(f);
                    self.gesture_join(p.id);
                    out.touch = Touch::Surface;
                    return out;
                }
                // Outside the element: nothing until it lifts (§9.8).
                f.idle = true;
                f.touch = Touch::Surface;
                f.tap = false;
            } else if let Some(first) = self
                .fingers
                .iter()
                .find(|o| o.surface == surface && !o.idle && !o.context_menu && o.gesture.is_some())
            {
                let target = first.gesture.clone().expect("found above");
                let (first_id, first_at) = (first.id, first.at);
                let inside = self
                    .surfaces
                    .get_mut(surface)
                    .is_some_and(|s| s.within(&target, cx, cy, cell));
                if inside {
                    // A gesture, once one of the two goes past the slop.
                    f.touch = Touch::Undecided;
                    self.recogniser = Some(Recogniser {
                        surface: surface.to_string(),
                        target,
                        members: vec![first_id, p.id],
                        from: vec![(first_id, first_at), (p.id, at)],
                        started: false,
                        touchpad: false,
                        mods: p.mods,
                        centre: at,
                        scale: 1.0,
                        angle: 0.0,
                        base: (1.0, 0.0),
                        spread: 0.0,
                        last_dir: 0.0,
                        turn: 0.0,
                        began: Default::default(),
                        pending: None,
                        told: None,
                    });
                } else {
                    self.beside(&mut f);
                }
            } else {
                self.beside(&mut f);
            }
        }
        out.touch = f.touch;
        self.fingers.push(f);
        out
    }

    /// A finger touched a surface (SPEC §9.13): a gesture zone beneath has
    /// it when the element under it asks for no `gesture`, and either a
    /// gesture over cells is pending or under way, or one other finger is
    /// down, on the cells or on a surface under no such element either,
    /// with nothing of it delivered yet. Some when a zone has it.
    fn zone_surface_down(&mut self, f: &Finger, p: &PointerInput) -> Option<Vec<Effect>> {
        let offset = f.offset?;
        if f.gesture.is_some() || p.mods.alt {
            return None;
        }
        // The gate as for a pinch over a surface: the program reads the
        // mouse, and the terminal shows the screen (`Host::input_cells`).
        let at = PointerInput {
            reports: self.mouse_tracking,
            at_screen: true,
            ..on_screen(p, offset)
        };
        if self.zone_gesture_of_fingers() || self.fingers.is_empty() {
            // Joining, or with a finger on the cells: as on the cells.
            return self.zone_finger_down(&at);
        }
        let first = self.fresh_surface_finger()?;
        self.zone_surface_pinch(first, &at)
    }

    /// A finger touched the cells while none is down there (SPEC §9.13):
    /// a gesture of fingers under way takes it as it takes one on a
    /// surface, and one other finger down on a surface, under no element
    /// with `gesture` and with nothing of it delivered yet, makes a
    /// gesture of a zone beneath both with it. Some when a zone has it.
    pub(crate) fn zone_cells_down(&mut self, p: &PointerInput) -> Option<Vec<Effect>> {
        if self.cells_finger.is_some() || p.mods.alt {
            return None;
        }
        if self.zone_gesture_of_fingers() {
            return self.zone_gesture_joined(p);
        }
        let first = self.fresh_surface_finger()?;
        self.zone_surface_pinch(first, p)
    }

    /// The one finger down on a surface, by its id and its screen point,
    /// when the terminal told where it is and nothing of it was delivered
    /// yet: no element with `gesture` under it, no pan, drag or context
    /// gesture, nothing idle.
    fn fresh_surface_finger(&self) -> Option<(u64, (f32, f32))> {
        let [o] = self.fingers.as_slice() else {
            return None;
        };
        let fresh = o.tap
            && !o.idle
            && !o.context_menu
            && o.gesture.is_none()
            && matches!(o.touch, Touch::Undecided | Touch::Terminal);
        let off = o.offset.filter(|_| fresh)?;
        Some((o.id, (o.at.0 + off.0, o.at.1 + off.1)))
    }

    /// A finger on a surface that a gesture zone has, or ended early
    /// (§9.13): before the gesture starts it goes on as it was on the
    /// surface; once it starts, and after, the surface keeps it idle and
    /// its input is the zone's until it lifts.
    fn zone_surface_finger(&mut self, p: &PointerInput) -> TouchOutcome {
        let Some(i) = self.finger_at(p.id) else {
            return TouchOutcome::default();
        };
        let at = on_screen(p, self.fingers[i].offset.unwrap_or_default());
        let effects = if self.in_zone_gesture(p.id) {
            self.zone_finger(&at)
        } else {
            Vec::new()
        };
        if self.zones_gesture_started() {
            let members = self.zone_gesture_members();
            for f in self.fingers.iter_mut().filter(|f| members.contains(&f.id)) {
                f.idle = true;
                f.touch = Touch::Surface;
                f.tap = false;
            }
        }
        let drained = self.zones.drained.contains(&p.id);
        let held = drained || self.in_zone_gesture(p.id) && self.zones_gesture_started();
        if !held {
            let mut out = match p.phase {
                Phase::Move => self.finger_move(p),
                Phase::Up => self.finger_up(p),
                Phase::Cancel | Phase::Leave => self.finger_cancel(p.id),
                Phase::Hold => self.finger_hold(p),
                Phase::Down => TouchOutcome::default(),
            };
            out.effects.splice(0..0, effects);
            return out;
        }
        if drained {
            self.finger_drained(&at);
        }
        if matches!(p.phase, Phase::Up | Phase::Cancel | Phase::Leave) {
            self.forget_finger(p.id);
        }
        TouchOutcome {
            touch: Touch::Surface,
            effects,
        }
    }

    /// A finger that touched while others are down, as none of them makes
    /// a gesture of it (SPEC §9.1): the host's beside a pan; decided on its
    /// own otherwise, and never a pan beside a drag.
    fn beside(&self, f: &mut Finger) {
        if self.fingers.iter().any(Finger::pans_now) {
            f.idle = true;
            f.touch = Touch::Terminal;
            f.tap = false;
        } else if f.touch == Touch::Terminal {
            f.touch = Touch::Undecided;
        }
    }

    /// The drag of finger `i` ends early (SPEC §9.1): `dragend`, with `cut`.
    fn cut_finger(&mut self, i: usize) -> Vec<Effect> {
        let (name, number) = (self.fingers[i].surface.clone(), self.fingers[i].number);
        enter(&mut self.working, &name);
        self.use_slot(&name, Some(number));
        match self.surfaces.get_mut(&name) {
            Some(s) => s
                .touch_cancel()
                .into_iter()
                .map(|e| Effect::Reply(e.encode(&name)))
                .collect(),
            None => Vec::new(),
        }
    }

    fn finger_move(&mut self, p: &PointerInput) -> TouchOutcome {
        let mut out = TouchOutcome::default();
        let Some(i) = self.finger_at(p.id) else {
            return out;
        };
        self.fingers[i].at = (p.x, p.y);
        if self.fingers[i].context_menu {
            out.touch = Touch::Surface;
            return out;
        }
        if let Some(g) = self
            .recogniser
            .as_ref()
            .filter(|g| g.members.contains(&p.id))
        {
            if g.started {
                self.gesture_moved();
                out.touch = Touch::Surface;
                return out;
            }
            let from = g
                .from
                .iter()
                .find(|(id, _)| *id == p.id)
                .map_or(self.fingers[i].start, |(_, at)| *at);
            let (dx, dy) = self.css((p.x - from.0, p.y - from.1));
            if dx.hypot(dy) >= TAP_SLOP {
                out.effects = self.gesture_start();
                out.touch = Touch::Surface;
                return out;
            }
            // Within the slop, the first finger goes on as it was; the
            // second waits.
            if self.fingers[i].touch != Touch::Surface {
                out.touch = self.fingers[i].touch;
                return out;
            }
        }
        let f = &mut self.fingers[i];
        if f.idle {
            out.touch = f.touch;
            return out;
        }
        let (dx, dy) = {
            let scale = self.config.metrics.scale.max(f32::EPSILON);
            ((p.x - f.start.0) / scale, (p.y - f.start.1) / scale)
        };
        let was_tap = f.tap;
        if f.tap && dx.hypot(dy) >= TAP_SLOP {
            f.tap = false;
        }
        match f.touch {
            Touch::Terminal => {
                out.touch = Touch::Terminal;
                if was_tap && !self.fingers[i].tap {
                    self.pan_begins(p.id);
                }
            }
            Touch::Surface => {
                let (s, n) = (f.surface.clone(), f.number);
                out.touch = Touch::Surface;
                self.use_slot(&s, Some(n));
                out.effects = self.pointer_with(&s, PointerKind::Move, p.x, p.y, p.mods, false, 0);
            }
            Touch::Undecided if f.tap => out.touch = Touch::Undecided,
            Touch::Undecided => {
                if pans_along(dx, dy, f.pans) {
                    let beside_drag = self.fingers.iter().any(|o| o.id != p.id && o.drags());
                    let f = &mut self.fingers[i];
                    if beside_drag {
                        // It never pans beside a drag (SPEC §9.1).
                        f.idle = true;
                        f.touch = Touch::Surface;
                    } else {
                        f.touch = Touch::Terminal;
                        self.pan_begins(p.id);
                    }
                    out.touch = self.fingers[i].touch;
                } else {
                    f.touch = Touch::Surface;
                    let (s, start, keys, n) = (f.surface.clone(), f.start, f.mods, f.number);
                    let down = f.down;
                    out.touch = Touch::Surface;
                    self.use_slot(&s, Some(n));
                    out.effects =
                        self.touch_drag(&s, (start, down), keys, (p.x, p.y), p.mods, false);
                }
            }
        }
        out
    }

    /// Finger `id` began to pan: every other one still undecided is the
    /// host's from now (SPEC §9.1).
    fn pan_begins(&mut self, id: u64) {
        for f in self.fingers.iter_mut().filter(|f| f.id != id && !f.idle) {
            if f.touch == Touch::Undecided || f.touch == Touch::Terminal && f.tap {
                f.idle = true;
                f.touch = Touch::Terminal;
                f.tap = false;
            }
        }
    }

    fn finger_up(&mut self, p: &PointerInput) -> TouchOutcome {
        let mut out = TouchOutcome::default();
        // What the finger held past an edge springs back.
        self.release_bands();
        let Some(i) = self.finger_at(p.id) else {
            return out;
        };
        if let Some(g) = self
            .recogniser
            .as_ref()
            .filter(|g| g.members.contains(&p.id))
        {
            if g.started {
                out.effects = self.gesture_leave(p.id, false);
                self.forget_finger(p.id);
                out.touch = Touch::Surface;
                return out;
            }
            // Before it started: the gesture there was to be is none.
            self.recogniser = None;
        }
        let f = self.fingers.remove(i);
        if f.idle {
            out.touch = f.touch;
        } else if f.context_menu {
            // The lift after a context gesture makes no click (SPEC §9.1).
            out.touch = Touch::Surface;
        } else if f.touch == Touch::Surface {
            out.touch = Touch::Surface;
            self.use_slot(&f.surface, Some(f.number));
            out.effects =
                self.pointer_with(&f.surface, PointerKind::Up, p.x, p.y, p.mods, false, 0);
        } else if f.tap && self.surfaces.get(&f.surface).is_some_and(|s| s.placed) {
            out.touch = Touch::Surface;
            self.use_slot(&f.surface, Some(f.number));
            out.effects = self.tap(&f.surface, p.x, p.y, f.mods);
        }
        if let Some(s) = self.surfaces.get_mut(&f.surface) {
            s.drop_slot(u64::from(f.number));
        }
        out
    }

    /// The platform cancelled finger `id`, or lost it: its drag ends, a
    /// gesture it was in ends (SPEC §9.1, §9.8), and it is gone.
    fn finger_cancel(&mut self, id: u64) -> TouchOutcome {
        let mut out = TouchOutcome::default();
        self.release_bands();
        if self.finger_at(id).is_none() {
            return out;
        }
        if let Some(g) = self.recogniser.as_ref().filter(|g| g.members.contains(&id)) {
            if g.started {
                out.effects = self.gesture_leave(id, true);
            } else {
                self.recogniser = None;
            }
        }
        if let Some(i) = self.finger_at(id)
            && self.fingers[i].drags()
        {
            out.effects.extend(self.cut_finger(i));
        }
        self.forget_finger(id);
        out
    }

    fn forget_finger(&mut self, id: u64) {
        if let Some(i) = self.finger_at(id) {
            let f = self.fingers.remove(i);
            if let Some(s) = self.surfaces.get_mut(&f.surface) {
                s.drop_slot(u64::from(f.number));
            }
        }
    }

    fn finger_hold(&mut self, p: &PointerInput) -> TouchOutcome {
        let mut out = TouchOutcome::default();
        let Some(i) = self.finger_at(p.id) else {
            return out;
        };
        let in_gesture = self
            .recogniser
            .as_ref()
            .is_some_and(|g| g.members.contains(&p.id));
        let f = &self.fingers[i];
        if f.idle || in_gesture {
            out.touch = if in_gesture { Touch::Surface } else { f.touch };
            return out;
        }
        if f.context_menu || f.touch == Touch::Surface {
            out.touch = Touch::Surface;
            return out;
        }
        let (name, tap, keys) = (f.surface.clone(), f.tap, f.mods);
        // An element a long press drags is dragged from where the finger
        // touched (SPEC §9.1), unless the touch began with Alt held.
        if tap && !keys.alt {
            let (start, down, n) = (f.start, f.down, f.number);
            let (cx, cy) = self.css(start);
            let cell = self.cell_of(start);
            let drags = self
                .surfaces
                .get_mut(&name)
                .is_some_and(|s| s.placed && s.hold_drags(cx, cy, cell));
            if drags {
                let f = &mut self.fingers[i];
                f.tap = false;
                f.touch = Touch::Surface;
                out.touch = Touch::Surface;
                self.use_slot(&name, Some(n));
                out.effects = self.touch_drag(&name, (start, down), keys, (p.x, p.y), p.mods, true);
                return out;
            }
        }
        // An opted-in element takes the long press for a context menu,
        // unless Shift or Alt makes it the terminal's.
        let held = |m: Mods| m.shift || m.alt;
        let taken = if tap && !held(p.mods) && !held(keys) {
            self.long_press_at(&name, p.x, p.y, p.mods)
        } else {
            None
        };
        let f = &mut self.fingers[i];
        f.tap = false;
        match taken {
            Some(effects) => {
                f.context_menu = true;
                out.touch = Touch::Surface;
                out.effects = effects;
            }
            None => f.touch = Touch::Terminal,
        }
        out
    }

    /// The gesture's fingers, where they are now.
    fn members_at(&self, g: &Recogniser) -> Vec<(f32, f32)> {
        g.members
            .iter()
            .filter_map(|id| self.fingers.iter().find(|f| f.id == *id).map(|f| f.at))
            .collect()
    }

    /// One of the two went past the slop: the gesture starts (SPEC §9.8),
    /// taking over what its fingers did.
    fn gesture_start(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        let members = self
            .recogniser
            .as_ref()
            .map(|g| g.members.clone())
            .unwrap_or_default();
        let on = self
            .recogniser
            .as_ref()
            .map(|g| (g.surface.clone(), g.target.clone()));
        for id in &members {
            let Some(i) = self.finger_at(*id) else {
                continue;
            };
            if self.fingers[i].drags() {
                if let Some((name, target)) = &on
                    && let Some(s) = self.surfaces.get_mut(name)
                {
                    s.carry_drag(target, self.fingers[i].number);
                }
                effects.extend(self.cut_finger(i));
            }
            let f = &mut self.fingers[i];
            f.touch = Touch::Surface;
            f.tap = false;
            f.idle = false;
        }
        let Some(g) = self.recogniser.as_mut() else {
            return effects;
        };
        g.started = true;
        let from: Vec<(f32, f32)> = g.from.iter().map(|(_, at)| *at).collect();
        g.centre = mean(&from);
        g.spread = dist(from[0], from[1]);
        g.last_dir = dir(from[0], from[1]);
        let (centre, mods) = (g.centre, g.mods);
        effects.extend(self.gesture_begins(centre, mods));
        self.gesture_moved();
        effects
    }

    /// A gesture's event at `centre`, in device pixels of `surface`.
    #[allow(clippy::too_many_arguments)]
    fn gesture_event(
        &mut self,
        kind: &'static str,
        name: &str,
        target: &str,
        centre: (f32, f32),
        scale: f64,
        angle: f64,
        fingers: u32,
        began: ([f64; 2], [f64; 2]),
        snap: Option<String>,
    ) -> Option<Effect> {
        let mut e = self.gesture_detail(kind, name, target, centre, scale, angle, fingers, None)?;
        if self.v012()
            && let Some(Detail::Gesture { end, to, .. }) = &mut e.detail
        {
            *to = snap;
            let (from, origin) = began;
            let (x, y) = self.css(centre);
            let travel = [f64::from(x) - from[0], f64::from(y) - from[1]];
            *end = Some((travel, origin));
        }
        Some(Effect::Reply(e.encode(name)))
    }

    #[allow(clippy::too_many_arguments)]
    fn gesture_detail(
        &self,
        kind: &'static str,
        name: &str,
        target: &str,
        centre: (f32, f32),
        scale: f64,
        angle: f64,
        fingers: u32,
        mods: Option<Mods>,
    ) -> Option<Event> {
        let s = self.surfaces.get(name).filter(|s| !s.detached())?;
        let (c, r) = self.cell_of(centre);
        let (cx, cy) = self.css(centre);
        let (x, y) = s.steps_in(target, cx, cy);
        Some(Event {
            kind,
            target: target.to_string(),
            detail: Some(Detail::Gesture {
                c,
                r,
                x,
                y,
                scale,
                rotation: angle,
                fingers,
                mods: mods.and_then(|m| m.bits()),
                end: None,
                to: None,
                angle: !self.v012(),
            }),
        })
    }

    /// The fingers of the gesture moved, or changed: its transform and its
    /// centre now, owed to the next frame if they changed.
    fn gesture_moved(&mut self) {
        let Some(g) = self.recogniser.as_ref() else {
            return;
        };
        if !g.started {
            return;
        }
        let at = if g.touchpad {
            vec![g.centre]
        } else {
            self.members_at(g)
        };
        let Some(g) = self.recogniser.as_mut() else {
            return;
        };
        if !g.touchpad && at.len() >= 2 {
            let d = dir(at[0], at[1]);
            let mut turn = d - g.last_dir;
            while turn > 180.0 {
                turn -= 360.0;
            }
            while turn <= -180.0 {
                turn += 360.0;
            }
            g.turn += turn;
            g.last_dir = d;
            let spread = dist(at[0], at[1]);
            g.scale = if g.spread > 0.0 {
                g.base.0 * spread / g.spread
            } else {
                g.base.0
            };
            g.angle = g.base.1 + g.turn;
            g.centre = mean(&at);
        }
        let (name, target, centre, scale, angle, fingers) = (
            g.surface.clone(),
            g.target.clone(),
            g.centre,
            g.scale,
            g.angle,
            if g.touchpad {
                2
            } else {
                g.members.len() as u32
            },
        );
        let Some(e) = self.gesture_detail(
            "gesture", &name, &target, centre, scale, angle, fingers, None,
        ) else {
            return;
        };
        let at = self.css(centre);
        if let Some(s) = self.surfaces.get_mut(&name) {
            s.gesture_changed(scale, angle, at);
        }
        let told = match &e.detail {
            Some(Detail::Gesture { c, r, x, y, .. }) => {
                (*c, *r, *x, *y, scale.to_bits(), angle.to_bits(), fingers)
            }
            _ => return,
        };
        let g = self.recogniser.as_mut().expect("checked above");
        if g.told != Some(told) {
            g.told = Some(told);
            g.pending = Some(e);
        }
    }

    /// The gesture's `gesturestart`, at `centre`: what the program was told
    /// first, from which a `gesture` is a change.
    fn gesture_begins(&mut self, centre: (f32, f32), mods: Mods) -> Option<Effect> {
        let g = self.recogniser.as_ref()?;
        let (name, target) = (g.surface.clone(), g.target.clone());
        let fingers = if g.touchpad {
            2
        } else {
            g.members.len() as u32
        };
        let e = self.gesture_detail(
            "gesturestart",
            &name,
            &target,
            centre,
            1.0,
            0.0,
            fingers,
            Some(mods),
        )?;
        if let Some(Detail::Gesture { c, r, x, y, .. }) = &e.detail
            && let Some(g) = self.recogniser.as_mut()
        {
            g.told = Some((*c, *r, *x, *y, 1f64.to_bits(), 0f64.to_bits(), fingers));
        }
        let at = self.css(centre);
        let from = [f64::from(at.0), f64::from(at.1)];
        if let Some(s) = self.surfaces.get_mut(&name) {
            let origin = s.gesture_origin(&target, from);
            s.gesture_began(&target, at);
            if let Some(g) = self.recogniser.as_mut() {
                g.began = (from, origin);
            }
        }
        Some(Effect::Reply(e.encode(&name)))
    }

    /// The members changed: the spread and the turn are measured from now
    /// on between the first two, from where the transform is (SPEC §9.8).
    fn gesture_rebase(&mut self) {
        let Some(g) = self.recogniser.as_ref() else {
            return;
        };
        let at = self.members_at(g);
        let Some(g) = self.recogniser.as_mut() else {
            return;
        };
        g.base = (g.scale, g.angle);
        g.turn = 0.0;
        if at.len() >= 2 {
            g.spread = dist(at[0], at[1]);
            g.last_dir = dir(at[0], at[1]);
        }
    }

    /// Finger `id`, down inside the gesture's element, joins it.
    fn gesture_join(&mut self, id: u64) {
        let at = self.finger_at(id).map(|i| self.fingers[i].at);
        let Some(g) = self.recogniser.as_mut() else {
            return;
        };
        g.members.push(id);
        if let Some(at) = at {
            g.from.push((id, at));
        }
        if g.started {
            self.gesture_rebase();
            self.gesture_moved();
        }
    }

    /// Finger `id` lifted, or was lost (`lost`), from the gesture under way:
    /// `gestureend` when fewer than two are left or the host lost it, the
    /// rest doing nothing until they lift (SPEC §9.8).
    fn gesture_leave(&mut self, id: u64, lost: bool) -> Vec<Effect> {
        let Some(g) = self.recogniser.as_mut() else {
            return Vec::new();
        };
        let fingers = g.members.len() as u32;
        g.members.retain(|m| *m != id);
        g.from.retain(|(m, _)| *m != id);
        if g.members.len() >= 2 && !lost {
            self.gesture_rebase();
            self.gesture_moved();
            return Vec::new();
        }
        let g = self.recogniser.take().expect("checked above");
        for f in self
            .fingers
            .iter_mut()
            .filter(|f| g.members.contains(&f.id))
        {
            f.idle = true;
            f.touch = Touch::Surface;
            f.tap = false;
        }
        let to = self
            .surfaces
            .get_mut(&g.surface)
            .and_then(|s| s.gesture_ended(false));
        self.gesture_event(
            "gestureend",
            &g.surface,
            &g.target,
            g.centre,
            g.scale,
            g.angle,
            fingers,
            g.began,
            to,
        )
        .into_iter()
        .collect()
    }

    /// A gesture on `surface` ends with its placement or its document
    /// (SPEC §9.8), and the fingers on it do nothing more until they lift.
    /// `tell`: the program hears `gestureend` (not for a detached surface).
    pub(crate) fn end_touch_on(&mut self, surface: &str, tell: bool) -> Vec<Effect> {
        let mut effects = Vec::new();
        if let Some(g) = self.recogniser.take_if(|g| g.surface == surface) {
            let fingers = if g.touchpad {
                2
            } else {
                g.members.len() as u32
            };
            if g.started
                && let Some(s) = self.surfaces.get_mut(surface)
            {
                s.gesture_ended(true);
            }
            if g.started && tell {
                effects.extend(self.gesture_event(
                    "gestureend",
                    &g.surface,
                    &g.target,
                    g.centre,
                    g.scale,
                    g.angle,
                    fingers,
                    g.began,
                    None,
                ));
            }
        }
        for f in self.fingers.iter_mut().filter(|f| f.surface == surface) {
            if f.touch != Touch::Terminal || f.tap {
                f.idle = true;
                f.touch = Touch::Surface;
                f.tap = false;
            }
        }
        if self
            .wheel_sum
            .as_ref()
            .is_some_and(|w| w.surface == surface)
        {
            self.wheel_sum = None;
        }
        effects
    }

    /// A touchpad's pinch or rotation over `surface` (SPEC §9.8), at device
    /// pixel (`x`, `y`) of it. `taken`: an element with `gesture` takes it,
    /// from `Begin` to `End` or `Cancel`, and it is the program's
    /// gesture; otherwise the host's (a zoom), and the program hears none.
    pub fn pinch(&mut self, surface: &str, p: &PinchInput) -> WheelOutcome {
        self.pinch_cells(surface, p, &CellsInput::default())
    }

    /// [`Host::pinch`], with what the terminal tells for the input over
    /// cells (SPEC §9.13): over the cells (`surface` empty), or over a
    /// surface where no element with `gesture` is, a gesture zone takes the
    /// pinch. A pinch a zone holds goes on to its end; otherwise a stage
    /// comes first (§9.12).
    pub fn pinch_cells(
        &mut self,
        surface: &str,
        p: &PinchInput,
        cells: &CellsInput,
    ) -> WheelOutcome {
        if let Some(out) = self.zone_held_pinch(p, cells) {
            return out;
        }
        if self.motion_stage(surface).is_none()
            && let Some(out) = self.zone_fresh_pinch(surface, p, cells)
        {
            return out;
        }
        // Over the cells and no zone's: the terminal's.
        if surface.is_empty() {
            return WheelOutcome::default();
        }
        if let Some(stage) = self.motion_stage(surface) {
            let action = stage.pinch(p);
            return WheelOutcome {
                taken: true,
                effects: stage.effects_of_input(surface, action),
            };
        }
        let _via = input::via(Some(hotty::POINTER_MOUSE));
        let mut out = WheelOutcome::default();
        enter(&mut self.working, surface);
        match p.phase {
            PinchPhase::Begin => {
                let at = (p.x, p.y);
                let (cx, cy) = self.css(at);
                let cell = self.cell_of(at);
                let target = self
                    .surfaces
                    .get_mut(surface)
                    .filter(|s| s.placed && !s.backdrop)
                    .and_then(|s| s.listener_at(cx, cy, cell, "gesture"));
                let Some(target) = target else {
                    return out;
                };
                // A gesture of fingers on another surface goes on; one on
                // this surface ends.
                out.effects.extend(self.end_touch_on(surface, true));
                out.effects
                    .extend(self.pointer_kind(hotty::POINTER_MOUSE, Some(surface)));
                out.taken = true;
                self.recogniser = Some(Recogniser {
                    surface: surface.to_string(),
                    target,
                    members: Vec::new(),
                    from: Vec::new(),
                    started: true,
                    touchpad: true,
                    mods: p.mods,
                    centre: at,
                    scale: 1.0,
                    angle: 0.0,
                    base: (1.0, 0.0),
                    spread: 0.0,
                    last_dir: 0.0,
                    turn: 0.0,
                    began: Default::default(),
                    pending: None,
                    told: None,
                });
                out.effects.extend(self.gesture_begins(at, p.mods));
                self.pinch_moved(p);
            }
            PinchPhase::Update => {
                if !self.touchpad_on(surface) {
                    return out;
                }
                out.taken = true;
                if let Some(g) = self.recogniser.as_mut() {
                    g.centre = (g.centre.0 + p.dx, g.centre.1 + p.dy);
                }
                self.pinch_moved(p);
            }
            PinchPhase::End | PinchPhase::Cancel => {
                if !self.touchpad_on(surface) {
                    return out;
                }
                out.taken = true;
                if let Some(g) = self.recogniser.as_mut() {
                    g.centre = (g.centre.0 + p.dx, g.centre.1 + p.dy);
                    if p.phase == PinchPhase::End {
                        g.scale = p.scale;
                        g.angle = p.angle;
                    }
                }
                let g = self.recogniser.take().expect("checked above");
                let at = self.css(g.centre);
                let to = self.surfaces.get_mut(&g.surface).and_then(|s| {
                    s.gesture_changed(g.scale, g.angle, at);
                    s.gesture_ended(false)
                });
                out.effects.extend(self.gesture_event(
                    "gestureend",
                    &g.surface,
                    &g.target,
                    g.centre,
                    g.scale,
                    g.angle,
                    2,
                    g.began,
                    to,
                ));
            }
        }
        out
    }

    fn touchpad_on(&self, surface: &str) -> bool {
        self.recogniser
            .as_ref()
            .is_some_and(|g| g.touchpad && g.surface == surface)
    }

    /// The touchpad's pinch is the pointer's until it ends (SPEC §9.8).
    pub(crate) fn pinching(&self) -> bool {
        self.recogniser.as_ref().is_some_and(|g| g.touchpad)
    }

    fn pinch_moved(&mut self, p: &PinchInput) {
        if let Some(g) = self.recogniser.as_mut() {
            g.scale = p.scale;
            g.angle = p.angle;
        }
        self.gesture_moved();
    }

    /// A finger on the cells (SPEC §9.6), by its id: the first one down is
    /// the one an area takes; another ends its drag, and the rest of the
    /// gesture is the terminal's.
    fn cells_input(&mut self, p: &PointerInput) -> crate::CellsTouchOutcome {
        // What a zone ended early goes nowhere until it lifts (§9.13).
        if p.phase != Phase::Down && self.finger_drained(p) {
            return crate::CellsTouchOutcome {
                touch: CellsTouch::Mouse,
                ..Default::default()
            };
        }
        let mine = self.cells_finger.as_ref().is_some_and(|f| f.id == p.id);
        // A finger of a gesture over cells (§9.13). The first goes on as it
        // was until the gesture starts.
        if p.phase != Phase::Down && self.in_zone_gesture(p.id) {
            let effects = self.zone_finger(p);
            let member = self.in_zone_gesture(p.id);
            let started = member && self.zones_gesture_started();
            let drained = self.zones.drained.contains(&p.id);
            if mine && !started && !drained {
                let mut out = self.cells_touch_of(p, mine);
                out.effects.splice(0..0, effects);
                return out;
            }
            if drained && matches!(p.phase, Phase::Up | Phase::Cancel | Phase::Leave) {
                self.finger_drained(p);
            }
            return crate::CellsTouchOutcome {
                touch: if member && !started {
                    CellsTouch::Undecided
                } else {
                    CellsTouch::Mouse
                },
                effects,
                ..Default::default()
            };
        }
        self.cells_touch_of(p, mine)
    }

    fn cells_touch_of(&mut self, p: &PointerInput, mine: bool) -> crate::CellsTouchOutcome {
        let phase = match p.phase {
            Phase::Down => TouchPhase::Down,
            Phase::Move => TouchPhase::Move,
            Phase::Up => TouchPhase::Up,
            Phase::Cancel | Phase::Leave => TouchPhase::Cancel,
            Phase::Hold => TouchPhase::LongPress,
        };
        match p.phase {
            Phase::Down => {
                if let Some(effects) = self.zone_cells_down(p) {
                    return crate::CellsTouchOutcome {
                        touch: CellsTouch::Undecided,
                        effects,
                        ..Default::default()
                    };
                }
                if self.cells_finger.as_ref().is_some_and(|f| f.id != p.id)
                    && let Some(effects) = self.zone_finger_down(p)
                {
                    return crate::CellsTouchOutcome {
                        touch: CellsTouch::Undecided,
                        effects,
                        ..Default::default()
                    };
                }
                if let Some(f) = self.cells_finger.as_ref().filter(|f| f.id != p.id) {
                    let at = f.at;
                    let mut out =
                        self.cells_touch(TouchPhase::Cancel, at.0, at.1, p.mods, false, false);
                    out.touch = CellsTouch::Terminal;
                    return out;
                }
                let out = self.cells_touch(phase, p.x, p.y, p.mods, p.reports, p.at_screen);
                if let Some(f) = self.cells_finger.as_mut() {
                    f.id = p.id;
                }
                out
            }
            _ if !mine => crate::CellsTouchOutcome::default(),
            Phase::Cancel | Phase::Leave => {
                let out = self.cells_touch(phase, p.x, p.y, p.mods, false, false);
                self.cells_finger = None;
                out
            }
            _ => self.cells_touch(phase, p.x, p.y, p.mods, false, false),
        }
    }

    /// A wheel's turn, a touchpad's scroll, or a finger's pan the terminal
    /// scrolls with, over `surface` at device pixel (`x`, `y`) of it
    /// (SPEC §5.3, §9.9).
    ///
    /// `taken` is true if the surface took it: its document scrolled,
    /// `overscroll-behavior` stopped it there, or an element took the wheel
    /// (§9.9). Otherwise the host handles it as over the cells beneath
    /// (§9): scrollback, or the program's wheel input. The host offers a
    /// scroll with Ctrl held here first, and zooms only when it is not
    /// taken.
    ///
    /// A gesture goes where its first scroll went: the box that scrolls
    /// takes all of it, and it goes no further when that box reaches its
    /// end, as in a browser. Scrolls with [`ScrollPhase::None`] within 150
    /// ms of each other are one gesture; a press or the pointer leaving
    /// ends one, and so does [`ScrollPhase::End`]. A finger's pan, from
    /// its [`ScrollPhase::Begin`] to that, is one gesture however long the
    /// finger holds still. Shift turns a wheel's
    /// vertical delta horizontal, as browsers do, but for an element's
    /// wheel. The `view` a gesture changes (SPEC §9.5) waits for it to come
    /// to rest: [`Host::next_frame`] says when. So does what it scrolled,
    /// where that snaps (CSS Scroll Snap): it snaps then. A touch's scroll
    /// is never a `wheel`, and hotty-blitz adds no momentum of its own.
    ///
    /// A step of a gesture whose element is known, over that element's
    /// surface while it renders away, waits for it there with the moves
    /// ([`Host::home`]): the caller doesn't wait for the paint, and the
    /// step's feedback and its `wheel` come when the surface is back, in
    /// the order the input came. Anything else brings the surface home.
    pub fn scroll(&mut self, surface: &str, w: &ScrollInput) -> WheelOutcome {
        self.scroll_cells(surface, w, &CellsInput::default())
    }

    /// [`Host::scroll`], with what the terminal tells for the input over
    /// cells (SPEC §9.13): what a zone holds goes on to its end, and its
    /// momentum goes nowhere, whatever is under the pointer; then a stage
    /// (§9.12); then a touchpad's direct scroll over the cells may swipe in
    /// a swipe zone, and a modified wheel no element takes goes to a zone
    /// that asks for its keys.
    pub fn scroll_cells(
        &mut self,
        surface: &str,
        w: &ScrollInput,
        cells: &CellsInput,
    ) -> WheelOutcome {
        // The user's next scroll stops what coasts where it is (SPEC
        // §5.3): a touchpad's begins as its fingers touch.
        // A wheel's notch may add to what the notches before it left.
        if notch(w) {
            self.settle_for_notch(surface);
        } else if !matches!(w.phase, ScrollPhase::Momentum | ScrollPhase::MomentumEnd) {
            self.settle_scrolls(Some(surface));
        }
        // The fingers on the touchpad hold what springs back from past an
        // edge, and their lift lets it go: a finger's pan ends so too.
        // Where the platform sends momentum after the lift, its steps take
        // the band over again, and its end lets it go.
        match w.phase {
            ScrollPhase::Begin => self.hold_bands(),
            ScrollPhase::End | ScrollPhase::MomentumEnd => self.release_bands(),
            _ => {}
        }
        // A stage's scroll that begins anew, ends or stops coasting where
        // the pointer is by now, over something else: the stage hears it.
        let mut left = Vec::new();
        if matches!(
            w.phase,
            ScrollPhase::Begin | ScrollPhase::End | ScrollPhase::MomentumEnd
        ) {
            for (name, s) in self.surfaces.iter_mut() {
                if let Some(stage) = s.motion.as_deref_mut().filter(|_| name != surface) {
                    stage.scroll_elsewhere(w.phase, cells.cancel);
                    left.extend(stage.effects(name, None));
                }
            }
        }
        let mut out = self.scroll_routed(surface, w, cells);
        out.effects.splice(0..0, left);
        out
    }

    fn scroll_routed(
        &mut self,
        surface: &str,
        w: &ScrollInput,
        cells: &CellsInput,
    ) -> WheelOutcome {
        let carried = match self.zone_held_scroll(surface, w, cells) {
            Ok(out) => return out,
            Err(effects) => effects,
        };
        let mut out = match self.motion_stage(surface) {
            Some(_) => self.scroll_stage(surface, w, cells.cancel),
            // The end of momentum is no scroll, and only a stage hears it.
            None if w.phase == ScrollPhase::MomentumEnd => WheelOutcome::default(),
            None => match self.zone_fresh_scroll(surface, w, cells) {
                Some(out) => out,
                None => self.scroll_unzoned(surface, w),
            },
        };
        out.effects.splice(0..0, carried);
        out
    }

    /// A scroll over a stage (SPEC §9.12). `cancel`: the platform cancelled
    /// it, with its end.
    fn scroll_stage(&mut self, surface: &str, w: &ScrollInput, cancel: bool) -> WheelOutcome {
        let delta = self.scroll_css(surface, w, None);
        let Some(stage) = self.motion_stage(surface) else {
            return WheelOutcome::default();
        };
        let action = stage.wheel(w, delta, cancel);
        WheelOutcome {
            taken: true,
            effects: stage.effects_of_input(surface, action),
        }
    }

    fn scroll_unzoned(&mut self, surface: &str, w: &ScrollInput) -> WheelOutcome {
        let _via = input::via(Some(w.device.kind()));
        let mut out = WheelOutcome::default();
        let fresh = !matches!(
            w.phase,
            ScrollPhase::Update | ScrollPhase::Momentum | ScrollPhase::End
        ) && !self
            .gesture
            .as_ref()
            .is_some_and(|g| g.live(std::time::Instant::now()));
        let decided = !fresh && w.phase != ScrollPhase::Begin && w.unit != ScrollUnit::Pages;
        let waits = decided
            && self.is_away(surface)
            && self
                .wheel_route
                .element
                .as_ref()
                .is_some_and(|(name, _)| name == surface);
        if !waits {
            self.home(surface);
            if let Some(name) = self.wheel_route.element.as_ref().map(|e| e.0.clone()) {
                self.home(&name);
            }
        }
        enter(&mut self.working, surface);
        if w.phase == ScrollPhase::Begin {
            self.gesture = None;
        }
        let element = self.wheel_element(surface, w, fresh || w.phase == ScrollPhase::Begin);
        let (dx, dy) = self.scroll_css(surface, w, element.as_ref().map(|(_, id)| id.as_str()));
        if dx != 0.0 || dy != 0.0 {
            match element {
                Some((name, target)) => {
                    out.taken = true;
                    // The first guess holds, so that a swipe does not
                    // switch halfway (SPEC §9.9); another device, or Ctrl
                    // taken or let go, is not the same swipe.
                    let precise = match self.wheel_route.precise {
                        Some((p, device, ctrl)) if (device, ctrl) == (w.device, w.mods.ctrl) => p,
                        _ => {
                            self.wheel_route.precise = Some((w.precise, w.device, w.mods.ctrl));
                            w.precise
                        }
                    };
                    let step = WheelStep {
                        device: w.device,
                        target,
                        at: (w.x, w.y),
                        dx,
                        dy,
                        mods: w.mods,
                        precise,
                    };
                    match self.away.get_mut(&name) {
                        Some(a) if waits => a.queued.push(crate::away::Queued::Wheel(step)),
                        _ => out.effects.extend(self.wheel_step(&name, &step)),
                    }
                    if let Some(g) = self.gesture.as_mut() {
                        g.at = std::time::Instant::now();
                    }
                }
                None => {
                    // The wheel stops a coast.
                    if w.device != Device::Touch
                        && let Some(s) = self.surfaces.get_mut(surface)
                    {
                        out.effects.extend(
                            s.cut_coasts()
                                .into_iter()
                                .map(|e| Effect::Reply(e.encode(surface))),
                        );
                    }
                    if w.device != Device::Touch {
                        out.effects
                            .extend(self.pointer_kind(w.device.kind(), Some(surface)));
                    }
                    let o = self.wheel_css(
                        surface,
                        w.x,
                        w.y,
                        dx,
                        dy,
                        w.mods,
                        w.device == Device::Touch,
                        // What follows the hand shows past an edge: its
                        // own steps, and the platform's momentum after.
                        w.precise
                            && matches!(
                                w.phase,
                                ScrollPhase::Begin | ScrollPhase::Update | ScrollPhase::Momentum
                            ),
                        notch(w),
                    );
                    out.taken = o.taken;
                    out.effects.extend(o.effects);
                    let panning = w.device == Device::Touch
                        && matches!(w.phase, ScrollPhase::Begin | ScrollPhase::Update);
                    if let Some(g) = self.gesture.as_mut() {
                        g.held = panning;
                    }
                }
            }
        }
        if w.phase == ScrollPhase::End {
            self.coast_on(w);
            self.end_gesture();
        }
        out
    }

    /// The element whose wheel the gesture is (SPEC
    /// §9.9): found at a gesture's first scroll, kept to its end.
    fn wheel_element(
        &mut self,
        surface: &str,
        w: &ScrollInput,
        fresh: bool,
    ) -> Option<(String, String)> {
        if fresh {
            let at = (w.x, w.y);
            let (cx, cy) = self.css(at);
            let cell = self.cell_of(at);
            let element = if w.device != Device::Touch {
                self.surfaces
                    .get_mut(surface)
                    .filter(|s| s.placed && !s.backdrop)
                    .and_then(|s| s.listener_at(cx, cy, cell, "wheel"))
                    .map(|id| (surface.to_string(), id))
            } else {
                None
            };
            self.wheel_route = crate::fingers::WheelRoute {
                element,
                precise: Some((w.precise, w.device, w.mods.ctrl)),
            };
            if self.wheel_route.element.is_some() {
                // Its first scroll begins a gesture as any other does.
                self.gesture = Some(crate::Gesture::new(std::time::Instant::now()));
            }
        }
        self.wheel_route.element.clone()
    }

    /// A scroll's deltas in CSS pixels (SPEC §9.9): a line a cell's height
    /// down and its width across, a page what it is over.
    fn scroll_css(&self, surface: &str, w: &ScrollInput, element: Option<&str>) -> (f64, f64) {
        match w.unit {
            ScrollUnit::Pixels => (w.dx, w.dy),
            ScrollUnit::Lines => {
                let (cw, ch) = crate::css_cell(&self.config.metrics);
                (w.dx * f64::from(cw), w.dy * f64::from(ch))
            }
            ScrollUnit::Pages => {
                let (pw, ph) = self
                    .surfaces
                    .get(surface)
                    .map_or((0.0, 0.0), |s| s.page_of(element));
                (w.dx * pw, w.dy * ph)
            }
        }
    }

    /// A step of the wheel over element `step.target` of surface `name`:
    /// it stops a coast there, says which pointer it is, and is added to
    /// what is owed at the next frame.
    pub(crate) fn wheel_step(&mut self, name: &str, step: &WheelStep) -> Vec<Effect> {
        let _via = input::via(Some(step.device.kind()));
        let mut effects = Vec::new();
        if step.device != Device::Touch {
            if let Some(s) = self.surfaces.get_mut(name) {
                effects.extend(
                    s.cut_coasts()
                        .into_iter()
                        .map(|e| Effect::Reply(e.encode(name))),
                );
            }
            effects.extend(self.pointer_kind(step.device.kind(), Some(name)));
        }
        effects.extend(self.wheel_add(
            name,
            &step.target,
            step.at,
            step.dx,
            step.dy,
            step.mods,
            step.precise,
        ));
        effects
    }

    /// The wheel an element takes, added to what is owed at the next
    /// frame; what was owed for another element, other keys or another
    /// kind of scroll first.
    #[allow(clippy::too_many_arguments)]
    fn wheel_add(
        &mut self,
        surface: &str,
        target: &str,
        at: (f32, f32),
        dx: f64,
        dy: f64,
        mods: Mods,
        precise: bool,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        // Once, before anything counts it: what the host shows and what the
        // program hears are the same.
        let gain = match self.surfaces.get(surface) {
            Some(s) if precise && !mods.ctrl => s.pan_gain(target),
            _ => 1.0,
        };
        let (dx, dy) = (dx * gain, dy * gain);
        if self.wheel_sum.as_ref().is_some_and(|w| {
            w.surface != surface || w.target != target || w.mods != mods || w.precise != precise
        }) {
            effects.extend(self.flush_wheel());
        }
        // A wheel that rested with no frame since: its `wheelend` goes
        // before this one moves on.
        let now = std::time::Instant::now();
        if self
            .surfaces
            .get(surface)
            .is_some_and(|s| s.wheel_rests(now))
        {
            effects.extend(self.flush_wheel());
            if let Some(s) = self.surfaces.get_mut(surface) {
                effects.extend(
                    s.rest_wheels(now)
                        .into_iter()
                        .map(|e| Effect::Reply(e.encode(surface))),
                );
            }
        }
        if let Some(s) = self.surfaces.get_mut(surface) {
            let (x, y) = (at.0, at.1);
            let scale = self.config.metrics.scale;
            s.wheel_shown(
                target,
                (dx, dy),
                mods.ctrl.then_some(precise),
                (x / scale, y / scale),
            );
        }
        let sum = self.wheel_sum.get_or_insert_with(|| WheelSum {
            surface: surface.to_string(),
            target: target.to_string(),
            dx: 0.0,
            dy: 0.0,
            at,
            mods,
            precise,
        });
        sum.dx += dx;
        sum.dy += dy;
        sum.at = at;
        effects
    }

    fn flush_wheel(&mut self) -> Option<Effect> {
        // Its event needs its surface: one painting away comes home.
        if let Some(name) = self.wheel_sum.as_ref().map(|w| w.surface.clone()) {
            self.home(&name);
        }
        let w = self.wheel_sum.take()?;
        let s = self.surfaces.get(&w.surface).filter(|s| !s.detached())?;
        let (c, r) = self.cell_of(w.at);
        let (cx, cy) = self.css(w.at);
        let (x, y) = s.steps_in(&w.target, cx, cy);
        let moves = s.local() && s.wheel_moves(&w.target);
        let mut offset = None;
        if let Some(s) = self.surfaces.get_mut(&w.surface) {
            if moves {
                let at = [f64::from(cx), f64::from(cy)];
                offset = Some(s.wheel_offset(&w.target, at, w.mods.ctrl));
            }
            s.wheel_made(&w.target);
        }
        let e = Event {
            kind: "wheel",
            target: w.target,
            detail: Some(Detail::Wheel {
                dx: w.dx,
                dy: w.dy,
                c,
                r,
                x,
                y,
                offset,
                mods: w.mods.bits(),
                precise: w.precise,
            }),
        };
        Some(Effect::Reply(e.encode(&w.surface)))
    }

    /// What the input owes the next frame: the wheel an element took and a
    /// gesture's transform (SPEC §9.8, §9.9), at most one each a frame.
    pub(crate) fn owed_input(&self) -> bool {
        self.wheel_owed()
            || self.zones_owed()
            || self
                .recogniser
                .as_ref()
                .is_some_and(|g| g.pending.is_some())
    }

    /// Whether a `wheel` is owed whose surface is here: one for a surface
    /// painting away waits for it to come back.
    fn wheel_owed(&self) -> bool {
        self.wheel_sum
            .as_ref()
            .is_some_and(|w| !self.is_away(&w.surface))
    }

    /// The `wheel` owed to surface `name`, if any, before its wheel's
    /// `wheelend`.
    pub(crate) fn wheel_before_rest(&mut self, name: &str) -> Option<Effect> {
        if self.wheel_sum.as_ref().is_some_and(|w| w.surface == name) {
            self.flush_wheel()
        } else {
            None
        }
    }

    /// What the input owes the frame: a `wheel` whose surface paints away
    /// waits for the first frame after it is back, so the frame never
    /// waits for the paint.
    pub(crate) fn take_input(&mut self) -> Vec<Effect> {
        let mut effects = self.take_zones();
        if self.wheel_owed() {
            effects.extend(self.flush_wheel());
        }
        if let Some(g) = self.recogniser.as_mut()
            && let Some(e) = g.pending.take()
        {
            let name = g.surface.clone();
            effects.push(Effect::Reply(e.encode(&name)));
        }
        effects
    }

    /// Forgets the session's input: RIS, or the end of the program's output.
    pub(crate) fn reset_input(&mut self) {
        self.recogniser = None;
        self.wheel_sum = None;
        self.wheel_route = WheelRoute::default();
        self.pointer_heard = None;
    }
}
