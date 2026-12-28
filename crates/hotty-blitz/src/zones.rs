//! Input over cells (SPEC §9.13): the rectangles of the screen where a
//! program that reads the mouse takes a swipe, a gesture or a modified
//! wheel. A zone draws nothing and takes no focus. Each input it takes is
//! captured by the zone it began in until it ends, and reaches the program
//! as events with no `s`, counted in the terminal stream (§9.10).
//!
//! Its events are written as `hotty::Event`s here rather than through
//! `body::Detail`: `Detail` is public and matched exhaustively by
//! embedders, and 0.13.1 keeps 0.13.0's public types (gov P-5).

use crate::input::{
    self, CellsInput, CellsTouch, Device, Mods, PinchInput, PinchPhase, PointerInput, ScrollInput,
    ScrollPhase, ScrollUnit, WheelOutcome,
};
use crate::{Effect, Host, TAP_SLOP};

/// Unphased notches this soon after the last of a stream, with the same
/// keys and kind of scroll, belong to it, as a wheel gesture's do
/// (`crate::GESTURE`).
const STREAM: std::time::Duration = std::time::Duration::from_millis(150);

/// The program's zones and the input they hold (SPEC §9.13).
#[derive(Default)]
pub(crate) struct Zones {
    /// The terminal offers `zones` (Host::set_zones).
    pub on: bool,
    /// And tells a direct touchpad scroll's begin and stop: `padswipe`.
    pub padswipe: bool,
    /// The terminal tells a direct touchpad scroll's begin and stop,
    /// whether it offers zones or not: such a scroll holds a stage's
    /// camera (SPEC §9.12).
    pub pad_stops: bool,
    /// The main screen's list and the alternate screen's.
    pub lists: [Vec<hotty::Zone>; 2],
    /// The swipe under way.
    swipe: Option<Swipe>,
    /// The gesture of fingers or a touchpad's pinch, pending or under way.
    gesture: Option<Pinch>,
    /// The modified wheel a zone took since the last frame.
    wheel: Option<WheelSum>,
    /// The stream of wheel input a zone took.
    stream: Option<Stream>,
    /// The platform's momentum after a captured stream goes nowhere.
    drain_momentum: bool,
    /// A touchpad scroll whose swipe was cut goes nowhere until it stops.
    drain_pad: bool,
    /// A touchpad pinch that was cut goes nowhere until it ends.
    drain_pinch: bool,
    /// Fingers whose input a zone ended early: nothing until they lift.
    pub drained: Vec<u64>,
    /// Where on the screen's cells, in device pixels, the touch being
    /// handled is, as `Host::input_cells` tells it.
    pub touch_screen: Option<(f32, f32)>,
}

/// A swipe (SPEC §9.13): the zone it began in, the screen cell it began
/// at, the kind of pointer, the finger (none for a touchpad), and its
/// cumulative translation in CSS pixels, with what was last told.
struct Swipe {
    id: String,
    alt: bool,
    cell: (i64, i64),
    pointer: &'static str,
    finger: Option<u64>,
    translation: (f64, f64),
    told: (f64, f64),
}

/// A gesture over cells (SPEC §9.13, as §9.8 has it): two fingers that
/// began in one gesture zone, or a touchpad's pinch.
struct Pinch {
    id: String,
    alt: bool,
    /// The fingers in it, in the order they touched, where each is, and
    /// where each was when the last touched: none for a touchpad.
    members: Vec<(u64, (f32, f32))>,
    from: Vec<(u64, (f32, f32))>,
    started: bool,
    touchpad: bool,
    mods: Mods,
    /// The centre now and at the start, in device pixels of the cells.
    centre: (f32, f32),
    start: (f32, f32),
    scale: f64,
    rotation: f64,
    /// The transform when the members last changed, the spread and the
    /// direction between the first two then, and the turn since.
    base: (f64, f64),
    spread: f64,
    last_dir: f64,
    turn: f64,
    /// A `gesture` is owed at the next frame, and what was last told.
    owed: bool,
    told: Option<Told>,
}

/// What a gesture's event told: its cell, the bits of its scale and its
/// rotation, and its fingers.
type Told = ((i64, i64), u64, u64, u32);

/// The modified wheel a zone took since the last frame.
struct WheelSum {
    id: String,
    cell: (i64, i64),
    dx: f64,
    dy: f64,
    mods: u8,
    precise: bool,
}

/// A stream of wheel input a zone took: by phases, from a begin to the
/// platform's stop, or notches within [`STREAM`] of each other with the
/// same keys and kind of scroll. A `dead` one lost its zone, or its keys
/// on a phased stream, and the rest of it goes nowhere.
struct Stream {
    id: String,
    mods: u8,
    precise: bool,
    phased: bool,
    dead: bool,
    at: std::time::Instant,
}

/// Whether zone `z` covers cell (`c`, `r`) of the screen.
fn covers(z: &hotty::Zone, (c, r): (i64, i64)) -> bool {
    let inside = |at: i64, from: u64, len: u64| {
        u64::try_from(at).is_ok_and(|at| at >= from && at - from < len)
    };
    inside(c, z.c, z.w) && inside(r, z.r, z.h)
}

fn dir(a: (f32, f32), b: (f32, f32)) -> f64 {
    f64::from(b.1 - a.1)
        .atan2(f64::from(b.0 - a.0))
        .to_degrees()
}

fn dist(a: (f32, f32), b: (f32, f32)) -> f64 {
    f64::from(b.0 - a.0).hypot(f64::from(b.1 - a.1))
}

fn mean(points: &[(f32, f32)]) -> (f32, f32) {
    let n = points.len().max(1) as f32;
    let (x, y) = points
        .iter()
        .fold((0.0, 0.0), |(x, y), p| (x + p.0, y + p.1));
    (x / n, y / n)
}

fn vec2((x, y): (f64, f64)) -> hotty::Vec2 {
    hotty::Vec2 { x, y }
}

/// A scroll that starts a stream: an unphased notch, or a begin.
fn starts(w: &ScrollInput) -> bool {
    matches!(w.phase, ScrollPhase::None | ScrollPhase::Begin)
}

fn taken(effects: Vec<Effect>) -> WheelOutcome {
    WheelOutcome {
        taken: true,
        effects,
    }
}

impl Host {
    /// Whether the terminal offers input over cells (SPEC §9.13), and
    /// whether it tells a direct touchpad scroll's begin and stop, so that
    /// a touchpad swipes (`padswipe`). A program has them only after a
    /// query answered in 0.13; a program that asked hears `caps`. Turning
    /// them off ends what they hold.
    ///
    /// Where it tells the begin and the stop, with zones or without, a
    /// direct scroll holds a stage's camera from one to the other (SPEC
    /// §9.12). Where it doesn't, a stage takes every scroll for a wheel's,
    /// whose stop nobody can tell.
    pub fn set_zones(&mut self, on: bool, padswipe: bool) {
        if !on {
            let cut = self.cut_zones();
            self.owed.extend(cut);
            self.zones.lists = Default::default();
        }
        self.zones.on = on;
        self.zones.padswipe = on && padswipe;
        self.zones.pad_stops = padswipe;
        let owed = self.caps_changed();
        self.owed.extend(owed);
    }

    /// A program has input over cells: offered, and a query answered in
    /// 0.13 (SPEC §9.13).
    pub(crate) fn zones_offered(&self) -> bool {
        self.zones.on && self.v013()
    }

    /// The zones work now: offered, the program reads the mouse's buttons
    /// and the terminal shows the screen, not its scrollback (§9.6).
    fn zones_live(&self, reports: bool, at_screen: bool) -> bool {
        self.zones_offered() && reports && at_screen
    }

    /// `a=zones` (SPEC §9.13): the active screen's list replaced at once,
    /// or cleared with no body or none. What the new list no longer asks
    /// for is cut.
    pub(crate) fn zones_command(
        &mut self,
        cmd: &hotty::Message,
    ) -> Result<Vec<Effect>, (&'static str, String)> {
        if !self.zones_offered() {
            return Err((
                "EINVAL",
                "zones needs a query answered in 0.13 with zones".into(),
            ));
        }
        let list = hotty::host::zones_of(cmd)
            .map_err(|e| ("EINVAL", format!("bad zones: {}", e.detail)))?;
        let alt = self.menu.on_alt;
        self.zones.lists[usize::from(alt)] = list;
        Ok(self.cut_unasked())
    }

    /// Whether zone `id` on a screen asks for an input still.
    fn asks(&self, alt: bool, id: &str, want: impl Fn(&hotty::Zone) -> bool) -> bool {
        self.zones.lists[usize::from(alt)]
            .iter()
            .any(|z| z.id == id && want(z))
    }

    /// Cuts each capture whose zone no longer asks for its input; a wheel
    /// stream's rest goes nowhere.
    fn cut_unasked(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        if let Some((alt, id)) = self.zones.swipe.as_ref().map(|s| (s.alt, s.id.clone()))
            && !self.asks(alt, &id, |z| z.swipe)
        {
            effects.extend(self.cut_swipe());
        }
        if let Some((alt, id)) = self.zones.gesture.as_ref().map(|g| (g.alt, g.id.clone()))
            && !self.asks(alt, &id, |z| z.gesture)
        {
            effects.extend(self.cut_pinch());
        }
        if let Some((id, mods)) = self
            .zones
            .stream
            .as_ref()
            .filter(|s| !s.dead)
            .map(|s| (s.id.clone(), s.mods))
            && !self.asks(self.menu.on_alt, &id, |z| z.wheel.contains(&mods))
        {
            effects.extend(self.kill_stream());
        }
        effects
    }

    /// The wheel stream a zone took loses it: what was summed goes, and the
    /// rest of the stream goes nowhere.
    fn kill_stream(&mut self) -> Vec<Effect> {
        let effects = self.flush_zone_wheel();
        if let Some(s) = self.zones.stream.as_mut() {
            s.dead = true;
        }
        effects
    }

    /// Everything the zones hold ends: a swipe or a gesture with `cut`,
    /// and the rest of its input drained. A screen change, the mouse no
    /// longer reported, focus lost.
    pub(crate) fn cut_zones(&mut self) -> Vec<Effect> {
        let mut effects = self.cut_swipe();
        effects.extend(self.cut_pinch());
        effects.extend(self.kill_stream());
        effects
    }

    /// The terminal lost what holds the input over cells: its window lost
    /// focus. A swipe or a gesture under way ends with `cut`, and the rest
    /// of what a zone held goes nowhere (SPEC §9.13).
    ///
    /// So does an input that holds a stage's camera: the stage is at rest,
    /// and its report says `cut` (SPEC §9.12).
    pub fn cancel_cells_input(&mut self) -> Vec<Effect> {
        let mut effects = self.cut_zones();
        for (name, s) in self.surfaces.iter_mut().filter(|(_, s)| s.placed) {
            if let Some(stage) = s.motion.as_deref_mut() {
                stage.cut();
                effects.extend(stage.effects(name, None));
            }
        }
        effects
    }

    /// Full reset (RIS): the lists go and what they hold is dropped, with
    /// no event; the input under way goes nowhere until it ends.
    pub(crate) fn reset_zones(&mut self) {
        let z = &mut self.zones;
        z.lists = Default::default();
        if let Some(s) = z.swipe.take() {
            match s.finger {
                Some(id) => z.drained.push(id),
                None => z.drain_pad = true,
            }
        }
        if let Some(g) = z.gesture.take() {
            if g.touchpad {
                z.drain_pinch = true;
            }
            z.drained.extend(g.members.iter().map(|m| m.0));
        }
        z.wheel = None;
        if let Some(s) = z.stream.as_mut() {
            s.dead = true;
        }
    }

    /// The last zone of the screen at cell `cell` that asks for `want`.
    fn zone_at(&self, cell: (i64, i64), want: impl Fn(&hotty::Zone) -> bool) -> Option<String> {
        self.zones.lists[usize::from(self.menu.on_alt)]
            .iter()
            .rev()
            .find(|z| want(z) && covers(z, cell))
            .map(|z| z.id.clone())
    }

    /// The screen's cell at device pixel `at` of the cells.
    fn zone_cell(&self, at: (f32, f32)) -> (i64, i64) {
        let m = self.config.metrics;
        (
            (at.0 / m.cell_w.max(1) as f32).floor() as i64,
            (at.1 / m.cell_h.max(1) as f32).floor() as i64,
        )
    }

    fn zone_css(&self, (x, y): (f32, f32)) -> (f64, f64) {
        let scale = f64::from(self.config.metrics.scale.max(f32::EPSILON));
        (f64::from(x) / scale, f64::from(y) / scale)
    }

    /// An event of a zone's: no `s`, and `t` the zone (SPEC §9.13).
    fn zone_event(kind: &str, id: &str, fill: impl FnOnce(&mut hotty::Event)) -> Effect {
        let mut e = hotty::Event {
            kind: kind.to_string(),
            target: id.to_string(),
            ..hotty::Event::default()
        };
        fill(&mut e);
        Effect::Reply(hotty::host::encode_event(&e).into_bytes())
    }

    // Swipes.

    /// The swipe zone a finger touching at device pixel (`x`, `y`) of the
    /// cells may start a swipe in: unmodified, the program reading the
    /// mouse and the screen shown (SPEC §9.13).
    pub(crate) fn swipe_zone(
        &self,
        x: f32,
        y: f32,
        mods: Mods,
        reports: bool,
        at_screen: bool,
    ) -> Option<String> {
        if !self.zones_live(reports, at_screen) || mods != Mods::default() {
            return None;
        }
        self.zone_at(self.zone_cell((x, y)), |z| z.swipe)
    }

    /// The gesture zone at device pixel (`x`, `y`) of the cells.
    pub(crate) fn gesture_zone(
        &self,
        x: f32,
        y: f32,
        reports: bool,
        at_screen: bool,
    ) -> Option<String> {
        if !self.zones_live(reports, at_screen) {
            return None;
        }
        self.zone_at(self.zone_cell((x, y)), |z| z.gesture)
    }

    /// A finger past the slop in swipe zone `id` from device pixel
    /// `start`, now at `at`: `swipestart`, with the move through the slop
    /// owed to the frame.
    pub(crate) fn swipe_begins(
        &mut self,
        id: String,
        finger: u64,
        start: (f32, f32),
        at: (f32, f32),
    ) -> Vec<Effect> {
        let cell = self.zone_cell(start);
        self.zones.swipe = Some(Swipe {
            id,
            alt: self.menu.on_alt,
            cell,
            pointer: hotty::POINTER_TOUCH,
            finger: Some(finger),
            translation: (0.0, 0.0),
            told: (0.0, 0.0),
        });
        self.swipe_moved(start, at);
        vec![self.swipe_event(hotty::kind::SWIPE_START, None)]
    }

    /// The swipe's finger moved to device pixel `at`, from `start`.
    pub(crate) fn swipe_moved(&mut self, start: (f32, f32), at: (f32, f32)) {
        let (sx, sy) = self.zone_css(start);
        let (ax, ay) = self.zone_css(at);
        if let Some(s) = self.zones.swipe.as_mut() {
            s.translation = (ax - sx, ay - sy);
        }
    }

    /// The swipe ends at its lift or stop, its last move included, at
    /// `speed` in CSS pixels a millisecond.
    pub(crate) fn swipe_ends(&mut self, speed: [f64; 2]) -> Vec<Effect> {
        if self.zones.swipe.is_none() {
            return Vec::new();
        }
        let e = self.swipe_event(hotty::kind::SWIPE_END, Some(speed));
        self.zones.swipe = None;
        vec![e]
    }

    /// The swipe ends early: `swipeend` with `cut`, once, and the rest of
    /// its input goes nowhere.
    pub(crate) fn cut_swipe(&mut self) -> Vec<Effect> {
        let Some(finger) = self.zones.swipe.as_ref().map(|s| s.finger) else {
            return Vec::new();
        };
        let e = self.swipe_event(hotty::kind::SWIPE_END, None);
        self.zones.swipe = None;
        match finger {
            Some(id) => {
                self.zones.drained.push(id);
                if let Some(f) = self.cells_finger.as_mut().filter(|f| f.id == id) {
                    f.touch = CellsTouch::Mouse;
                    f.zoned = true;
                }
            }
            None => self.zones.drain_pad = true,
        }
        vec![e]
    }

    /// The swipe's event of `kind`: its translation as it is, or none for
    /// a `swipestart`. A `swipeend` has its `speed`, and is `cut` without.
    fn swipe_event(&mut self, kind: &str, speed: Option<[f64; 2]>) -> Effect {
        let s = self.zones.swipe.as_mut().expect("a swipe under way");
        let translation = if kind == hotty::kind::SWIPE_START {
            (0.0, 0.0)
        } else {
            s.translation
        };
        s.told = translation;
        let (cell, pointer) = (s.cell, s.pointer);
        Host::zone_event(kind, &s.id, |e| {
            e.c = Some(cell.0);
            e.r = Some(cell.1);
            e.pointer = pointer.to_string();
            e.translation = Some(vec2(translation));
            e.velocity = speed.map(|[x, y]| vec2((x, y)));
            e.cut = kind == hotty::kind::SWIPE_END && speed.is_none();
        })
    }

    /// Whether finger `p.id` is drained: its input goes nowhere until it
    /// lifts, which forgets it.
    pub(crate) fn finger_drained(&mut self, p: &PointerInput) -> bool {
        let Some(i) = self.zones.drained.iter().position(|f| *f == p.id) else {
            return false;
        };
        if matches!(
            p.phase,
            input::Phase::Up | input::Phase::Cancel | input::Phase::Leave
        ) {
            self.zones.drained.remove(i);
            if self.cells_finger.as_ref().is_some_and(|f| f.id == p.id) {
                self.cells_finger = None;
            }
        }
        true
    }

    // Gestures of fingers.

    /// Another finger touched the cells while the first is down: a
    /// gesture's second, where both began in one gesture zone and the
    /// first was not yet taken by a pan or a drag (SPEC §9.13); a third
    /// joins a gesture under way. None when it is no gesture's.
    pub(crate) fn zone_finger_down(&mut self, p: &PointerInput) -> Option<Vec<Effect>> {
        let at = (p.x, p.y);
        if let Some(effects) = self.zone_gesture_joined(p) {
            return Some(effects);
        }
        let first = self.cells_finger.as_ref()?;
        let id = first.zone_gesture.clone()?;
        // A pan the terminal took, or an area's drag, keeps its finger; a
        // swipe gives way to the gesture.
        let taken = match first.touch {
            CellsTouch::Mouse if first.zoned => false,
            CellsTouch::Terminal | CellsTouch::Mouse => !first.tap,
            CellsTouch::Undecided => false,
        };
        if taken || self.zones.drained.contains(&first.id) {
            return None;
        }
        if self
            .gesture_zone(at.0, at.1, p.reports, p.at_screen)
            .as_deref()
            != Some(&id)
        {
            return None;
        }
        let first = (first.id, first.at);
        self.zone_pinch_pending(id, first, p);
        Some(Vec::new())
    }

    /// Another finger down while a gesture over cells is under way or
    /// pending: a third joins it inside its zone once it has started, and
    /// goes nowhere until it lifts otherwise (§9.8). None with no gesture.
    pub(crate) fn zone_gesture_joined(&mut self, p: &PointerInput) -> Option<Vec<Effect>> {
        let at = (p.x, p.y);
        if let Some((id, alt, started)) = self
            .zones
            .gesture
            .as_ref()
            .filter(|g| !g.touchpad)
            .map(|g| (g.id.clone(), g.alt, g.started))
        {
            let inside = alt == self.menu.on_alt
                && self
                    .gesture_zone(at.0, at.1, p.reports, p.at_screen)
                    .as_deref()
                    == Some(&id);
            if !inside || !started {
                // Outside it, or before it starts: nothing until it lifts.
                self.zones.drained.push(p.id);
                return Some(Vec::new());
            }
            let g = self.zones.gesture.as_mut().expect("checked above");
            g.members.push((p.id, at));
            g.from = g.members.clone();
            self.pinch_rebase();
            self.pinch_owe();
            return Some(Vec::new());
        }
        None
    }

    /// A second finger, at `p`, with `first` (id and where it is now) in
    /// gesture zone `id`: a gesture, once one goes past the slop.
    fn zone_pinch_pending(&mut self, id: String, first: (u64, (f32, f32)), p: &PointerInput) {
        let at = (p.x, p.y);
        let members = vec![first, (p.id, at)];
        self.zones.gesture = Some(Pinch {
            id,
            alt: self.menu.on_alt,
            members: members.clone(),
            from: members,
            started: false,
            touchpad: false,
            mods: p.mods,
            centre: at,
            start: at,
            scale: 1.0,
            rotation: 0.0,
            base: (1.0, 0.0),
            spread: 0.0,
            last_dir: 0.0,
            turn: 0.0,
            owed: false,
            told: None,
        });
    }

    /// A second finger at `p`, on the screen's cells, while `first` (its
    /// id and screen point) is down on a surface (SPEC §9.13): a gesture,
    /// pending, when both are in one gesture zone. The caller has seen
    /// that no element under either asks for `gesture` and that nothing
    /// of `first` was delivered yet. Some when the zone has `p`.
    pub(crate) fn zone_surface_pinch(
        &mut self,
        first: (u64, (f32, f32)),
        p: &PointerInput,
    ) -> Option<Vec<Effect>> {
        if self.zones.drained.contains(&first.0) {
            return None;
        }
        let id = self.gesture_zone(p.x, p.y, p.reports, p.at_screen)?;
        if self
            .gesture_zone(first.1.0, first.1.1, p.reports, p.at_screen)
            .as_deref()
            != Some(&id)
        {
            return None;
        }
        self.zone_pinch_pending(id, first, p);
        Some(Vec::new())
    }

    /// Whether a gesture of fingers over cells is pending or under way.
    pub(crate) fn zone_gesture_of_fingers(&self) -> bool {
        self.zones.gesture.as_ref().is_some_and(|g| !g.touchpad)
    }

    /// The fingers of the gesture over cells.
    pub(crate) fn zone_gesture_members(&self) -> Vec<u64> {
        self.zones
            .gesture
            .as_ref()
            .map(|g| g.members.iter().map(|m| m.0).collect())
            .unwrap_or_default()
    }

    /// Whether finger `id` is in the gesture over cells.
    pub(crate) fn in_zone_gesture(&self, id: u64) -> bool {
        self.zones
            .gesture
            .as_ref()
            .is_some_and(|g| !g.touchpad && g.members.iter().any(|m| m.0 == id))
    }

    /// Whether the gesture over cells has started.
    pub(crate) fn zones_gesture_started(&self) -> bool {
        self.zones.gesture.as_ref().is_some_and(|g| g.started)
    }

    /// A finger of the gesture over cells moved, lifted or was cancelled.
    pub(crate) fn zone_finger(&mut self, p: &PointerInput) -> Vec<Effect> {
        let mut effects = Vec::new();
        let at = (p.x, p.y);
        let slop = f64::from(TAP_SLOP * self.config.metrics.scale.max(f32::EPSILON));
        let Some(g) = self.zones.gesture.as_mut() else {
            return effects;
        };
        match p.phase {
            input::Phase::Move | input::Phase::Hold => {
                if let Some(m) = g.members.iter_mut().find(|m| m.0 == p.id) {
                    m.1 = at;
                }
                if g.started {
                    self.zone_pinch_moved();
                } else if g
                    .members
                    .iter()
                    .zip(&g.from)
                    .any(|(m, f)| dist(m.1, f.1) >= slop)
                {
                    effects.extend(self.pinch_start());
                }
            }
            input::Phase::Up => {
                if !g.started {
                    // A quick second finger is a tap: no gesture, and the
                    // first goes on as it was (§9.8). The first lifting
                    // ends as it would have, and leaves the other nothing.
                    let first = g.members[0].0 == p.id;
                    let others: Vec<u64> = g
                        .members
                        .iter()
                        .map(|m| m.0)
                        .filter(|id| *id != p.id)
                        .collect();
                    self.zones.gesture = None;
                    if first {
                        self.zones.drained.extend(others);
                    }
                    return effects;
                }
                if let Some(m) = g.members.iter_mut().find(|m| m.0 == p.id) {
                    m.1 = at;
                }
                let fingers = g.members.len() as u32;
                if g.members.len() <= 2 {
                    effects.extend(self.pinch_ends(false, fingers));
                } else {
                    g.members.retain(|m| m.0 != p.id);
                    g.from = g.members.clone();
                    self.pinch_rebase();
                    self.pinch_owe();
                }
            }
            input::Phase::Cancel | input::Phase::Leave => {
                if g.started {
                    effects.extend(self.cut_pinch());
                } else {
                    self.zones.gesture = None;
                }
            }
            input::Phase::Down => {}
        }
        effects
    }

    /// One of the fingers went past the slop: the gesture starts, a swipe
    /// of its first finger cut before it (SPEC §9.13).
    fn pinch_start(&mut self) -> Vec<Effect> {
        let mut effects = self.cut_swipe();
        let Some(g) = self.zones.gesture.as_mut() else {
            return effects;
        };
        let members: Vec<u64> = g.members.iter().map(|m| m.0).collect();
        g.started = true;
        let from: Vec<(f32, f32)> = g.from.iter().map(|m| m.1).collect();
        g.start = mean(&from);
        g.centre = g.start;
        g.spread = dist(from[0], from[1]);
        g.last_dir = dir(from[0], from[1]);
        // The finger the swipe was is the gesture's, not drained.
        self.zones.drained.retain(|f| !members.contains(f));
        if let Some(f) = self
            .cells_finger
            .as_mut()
            .filter(|f| members.contains(&f.id))
        {
            f.touch = CellsTouch::Mouse;
            f.zoned = true;
        }
        effects.push(self.pinch_start_event());
        self.zone_pinch_moved();
        effects
    }

    /// The members changed: the transform goes on from where it is.
    fn pinch_rebase(&mut self) {
        let Some(g) = self.zones.gesture.as_mut() else {
            return;
        };
        if g.members.len() < 2 {
            return;
        }
        g.base = (g.scale, g.rotation);
        g.spread = dist(g.members[0].1, g.members[1].1);
        g.last_dir = dir(g.members[0].1, g.members[1].1);
        g.turn = 0.0;
        let points: Vec<(f32, f32)> = g.members.iter().map(|m| m.1).collect();
        g.centre = mean(&points);
    }

    /// The fingers moved: the transform and the centre now, owed to the
    /// next frame if they changed.
    fn zone_pinch_moved(&mut self) {
        let Some(g) = self.zones.gesture.as_mut() else {
            return;
        };
        if !g.started || g.touchpad || g.members.len() < 2 {
            return;
        }
        let (a, b) = (g.members[0].1, g.members[1].1);
        let now = dir(a, b);
        let mut d = now - g.last_dir;
        while d > 180.0 {
            d -= 360.0;
        }
        while d < -180.0 {
            d += 360.0;
        }
        g.turn += d;
        g.last_dir = now;
        if g.spread > 0.0 {
            g.scale = g.base.0 * dist(a, b) / g.spread;
        }
        g.rotation = g.base.1 + g.turn;
        let points: Vec<(f32, f32)> = g.members.iter().map(|m| m.1).collect();
        g.centre = mean(&points);
        self.pinch_owe();
    }

    /// What a `gesture` would tell now.
    fn pinch_told(&self) -> Option<Told> {
        let g = self.zones.gesture.as_ref()?;
        Some((
            self.zone_cell(g.centre),
            g.scale.to_bits(),
            g.rotation.to_bits(),
            g.members.len().max(2) as u32,
        ))
    }

    /// A `gesture` is owed when what it would tell changed.
    fn pinch_owe(&mut self) {
        let now = self.pinch_told();
        if let Some(g) = self.zones.gesture.as_mut()
            && g.told != now
        {
            g.owed = true;
        }
    }

    /// The gesture ends: `gestureend` with how many fingers made it, and
    /// the rest of its fingers go nowhere until they lift (§9.8).
    fn pinch_ends(&mut self, cut: bool, fingers: u32) -> Vec<Effect> {
        if !self.zones_gesture_started() {
            self.zones.gesture = None;
            return Vec::new();
        }
        let e = self.pinch_end_event(cut, fingers);
        let g = self.zones.gesture.take().expect("checked above");
        if g.touchpad {
            self.zones.drain_pinch = cut;
        } else {
            for (id, _) in g.members {
                self.zones.drained.push(id);
                if let Some(f) = self.cells_finger.as_mut().filter(|f| f.id == id) {
                    f.touch = CellsTouch::Mouse;
                    f.zoned = true;
                }
            }
        }
        vec![e]
    }

    /// The gesture ends early: `gestureend` with `cut`.
    fn cut_pinch(&mut self) -> Vec<Effect> {
        let fingers = self
            .zones
            .gesture
            .as_ref()
            .map_or(2, |g| g.members.len().max(2) as u32);
        self.pinch_ends(true, fingers)
    }

    /// The gesture as `hotty::Gesture` at `centre`, with `fingers`.
    fn pinch_gesture(&self, centre: (f32, f32), fingers: Option<u32>) -> hotty::Gesture {
        let g = self.zones.gesture.as_ref().expect("a gesture under way");
        let (c, r) = self.zone_cell(centre);
        hotty::Gesture {
            c,
            r,
            x: None,
            y: None,
            scale: g.scale,
            rotation: g.rotation,
            fingers: fingers.unwrap_or(g.members.len().max(2) as u32),
        }
    }

    /// `gesturestart`: the cell of the centre at the start, the keys held
    /// and the kind of pointer. What it tells is what a `gesture` changes.
    fn pinch_start_event(&mut self) -> Effect {
        let told = self.pinch_told();
        let g = self.zones.gesture.as_ref().expect("a gesture under way");
        let gesture = self.pinch_gesture(g.start, None);
        let pointer = if g.touchpad {
            hotty::POINTER_MOUSE
        } else {
            hotty::POINTER_TOUCH
        };
        let (id, mods) = (g.id.clone(), g.mods.bits().map_or(0, u32::from));
        if let Some(g) = self.zones.gesture.as_mut() {
            g.told = told;
        }
        Host::zone_event(hotty::kind::GESTURE_START, &id, |e| {
            e.gesture = Some(gesture);
            e.mods = mods;
            e.pointer = pointer.to_string();
        })
    }

    /// `gestureend`: the transform at the end, the centre's travel, and
    /// where it started from the screen's top left, in CSS pixels.
    fn pinch_end_event(&mut self, cut: bool, fingers: u32) -> Effect {
        let g = self.zones.gesture.as_ref().expect("a gesture under way");
        let gesture = self.pinch_gesture(g.centre, Some(fingers));
        let (sx, sy) = self.zone_css(g.start);
        let (cx, cy) = self.zone_css(g.centre);
        Host::zone_event(hotty::kind::GESTURE_END, &g.id, |e| {
            e.gesture = Some(gesture);
            e.translation = Some(vec2((cx - sx, cy - sy)));
            e.origin = Some(vec2((sx, sy)));
            e.cut = cut;
        })
    }

    // A touchpad's pinch.

    /// A touchpad's pinch a zone holds goes on to its end, wherever the
    /// pointer is; one that was cut goes nowhere until it ends.
    pub(crate) fn zone_held_pinch(
        &mut self,
        p: &PinchInput,
        cells: &CellsInput,
    ) -> Option<WheelOutcome> {
        if self.zones.drain_pinch {
            if matches!(
                p.phase,
                PinchPhase::End | PinchPhase::Cancel | PinchPhase::Begin
            ) {
                self.zones.drain_pinch = false;
            }
            if p.phase != PinchPhase::Begin {
                return Some(taken(Vec::new()));
            }
        }
        let g = self.zones.gesture.as_mut().filter(|g| g.touchpad)?;
        g.centre = (g.centre.0 + p.dx, g.centre.1 + p.dy);
        if p.phase != PinchPhase::Cancel {
            g.scale = p.scale;
            g.rotation = p.angle;
        }
        Some(taken(match p.phase {
            PinchPhase::Begin | PinchPhase::Update => {
                self.pinch_owe();
                Vec::new()
            }
            PinchPhase::End if !cells.cancel => self.pinch_ends(false, 2),
            PinchPhase::End | PinchPhase::Cancel => self.pinch_ends(true, 2),
        }))
    }

    /// A touchpad's pinch begins over `surface` (empty: the cells) at
    /// (`p.x`, `p.y`) of it: a gesture zone under the pointer takes it,
    /// unless an element with `gesture` is there (SPEC §9.13).
    pub(crate) fn zone_fresh_pinch(
        &mut self,
        surface: &str,
        p: &PinchInput,
        cells: &CellsInput,
    ) -> Option<WheelOutcome> {
        if p.phase != PinchPhase::Begin || !self.zones_live(self.mouse_tracking, !cells.scrollback)
        {
            return None;
        }
        let at = if surface.is_empty() {
            (p.x, p.y)
        } else {
            cells.screen?
        };
        if !surface.is_empty() && self.listens(surface, (p.x, p.y), "gesture") {
            return None;
        }
        let id = self.zone_at(self.zone_cell(at), |z| z.gesture)?;
        let mut effects: Vec<Effect> = self.cut_swipe();
        effects.extend(self.pointer_kind(hotty::POINTER_MOUSE, None));
        self.zones.gesture = Some(Pinch {
            id,
            alt: self.menu.on_alt,
            members: Vec::new(),
            from: Vec::new(),
            started: true,
            touchpad: true,
            mods: p.mods,
            centre: at,
            start: at,
            scale: p.scale,
            rotation: p.angle,
            base: (1.0, 0.0),
            spread: 0.0,
            last_dir: 0.0,
            turn: 0.0,
            owed: false,
            told: None,
        });
        effects.push(self.pinch_start_event());
        Some(taken(effects))
    }

    /// Whether an element of `surface` at device pixel `at` of it, or one
    /// around it, has `kind` in its `data-on`.
    fn listens(&mut self, surface: &str, at: (f32, f32), kind: &str) -> bool {
        let (cx, cy) = self.css(at);
        let cell = self.cell_of(at);
        self.surfaces
            .get_mut(surface)
            .filter(|s| s.placed && !s.backdrop)
            .and_then(|s| s.listener_at(cx, cy, cell, kind))
            .is_some()
    }

    // The wheel and a touchpad's swipe.

    /// What the zones hold of a wheel's turn or a touchpad's scroll, before
    /// a stage or anything else (SPEC §9.13): a touchpad's swipe to its
    /// stop, a wheel stream a zone took (its rest drained once it lost its
    /// zone, or its keys while phased), and the momentum after either.
    /// `Err` with what it flushed when it holds none of it.
    pub(crate) fn zone_held_scroll(
        &mut self,
        surface: &str,
        w: &ScrollInput,
        cells: &CellsInput,
    ) -> Result<WheelOutcome, Vec<Effect>> {
        if w.device == Device::Touch {
            return Err(Vec::new());
        }
        let ends = w.phase == ScrollPhase::End;
        // A swipe the touchpad began goes on wherever the pointer is.
        if self
            .zones
            .swipe
            .as_ref()
            .is_some_and(|s| s.finger.is_none())
        {
            return Ok(taken(self.pad_swipe_step(w, cells.cancel)));
        }
        if self.zones.drain_pad {
            match w.phase {
                ScrollPhase::End => {
                    self.zones.drain_pad = false;
                    self.zones.drain_momentum = true;
                    return Ok(taken(Vec::new()));
                }
                ScrollPhase::Update | ScrollPhase::Momentum | ScrollPhase::MomentumEnd => {
                    return Ok(taken(Vec::new()));
                }
                ScrollPhase::Begin | ScrollPhase::None => self.zones.drain_pad = false,
            }
        }
        if matches!(w.phase, ScrollPhase::Momentum | ScrollPhase::MomentumEnd)
            && self.zones.drain_momentum
        {
            return Ok(taken(Vec::new()));
        }
        if starts(w) {
            self.zones.drain_momentum = false;
        }
        let Some((phased, dead, keys, recent)) = self.zones.stream.as_ref().map(|s| {
            (
                s.phased,
                s.dead,
                w.mods.bits() == Some(s.mods) && w.precise == s.precise,
                s.at.elapsed() < STREAM,
            )
        }) else {
            return Err(Vec::new());
        };
        if phased {
            if !matches!(w.phase, ScrollPhase::Update | ScrollPhase::End) {
                // A new stream: the last is over.
                let effects = self.flush_zone_wheel();
                self.zones.stream = None;
                return Err(effects);
            }
            // To its stop, whatever keys are let go meanwhile.
            let mut effects = Vec::new();
            if !keys && !dead {
                effects.extend(self.kill_stream());
            }
            if !self.zones.stream.as_ref().is_some_and(|s| s.dead) {
                let id = s_id(&self.zones.stream);
                let cell = self.zone_wheel_cell(surface, w, cells);
                effects.extend(self.zone_wheel_step(&id, cell, w));
            }
            if ends {
                effects.extend(self.flush_zone_wheel());
                self.zones.stream = None;
                self.zones.drain_momentum = true;
            }
            return Ok(taken(effects));
        }
        // Notches: the same keys and kind within the pause go on; others
        // begin anew where the pointer is.
        if w.phase == ScrollPhase::None && keys && recent {
            let mut effects = Vec::new();
            if dead {
                if let Some(s) = self.zones.stream.as_mut() {
                    s.at = std::time::Instant::now();
                }
            } else {
                let id = s_id(&self.zones.stream);
                let cell = self.zone_wheel_cell(surface, w, cells);
                effects.extend(self.zone_wheel_step(&id, cell, w));
            }
            return Ok(taken(effects));
        }
        let effects = self.flush_zone_wheel();
        self.zones.stream = None;
        Err(effects)
    }

    /// A wheel's turn or a touchpad's scroll the zones hold none of, over
    /// `surface` (empty: the cells), after a stage (SPEC §9.13): a
    /// touchpad's direct scroll, unmodified, over the cells swipes in a
    /// swipe zone; a modified wheel no element takes goes to the last zone
    /// that asks for its keys. None for the rest of the host.
    pub(crate) fn zone_fresh_scroll(
        &mut self,
        surface: &str,
        w: &ScrollInput,
        cells: &CellsInput,
    ) -> Option<WheelOutcome> {
        if w.device == Device::Touch
            || !starts(w)
            || !self.zones_live(self.mouse_tracking, !cells.scrollback)
        {
            return None;
        }
        let at = if surface.is_empty() {
            (w.x, w.y)
        } else {
            cells.screen?
        };
        let cell = self.zone_cell(at);
        let mut effects = Vec::new();
        match w.mods.bits() {
            // A touchpad's direct scroll over the cells, unmodified.
            None => {
                let swipes = surface.is_empty()
                    && self.zones.padswipe
                    && w.device == Device::Touchpad
                    && w.precise
                    && cells.direct
                    && w.phase == ScrollPhase::Begin;
                if !swipes {
                    return None;
                }
                let id = self.zone_at(cell, |z| z.swipe)?;
                effects.extend(self.pointer_kind(hotty::POINTER_MOUSE, None));
                self.zones.swipe = Some(Swipe {
                    id,
                    alt: self.menu.on_alt,
                    cell,
                    pointer: hotty::POINTER_MOUSE,
                    finger: None,
                    translation: (0.0, 0.0),
                    told: (0.0, 0.0),
                });
                effects.push(self.swipe_event(hotty::kind::SWIPE_START, None));
                effects.extend(self.pad_swipe_step(w, cells.cancel));
                Some(taken(effects))
            }
            Some(mods) => {
                // An element that takes the wheel comes first.
                if !surface.is_empty() && self.listens(surface, (w.x, w.y), "wheel") {
                    return None;
                }
                let id = self.zone_at(cell, |z| z.wheel.contains(&mods))?;
                self.zones.stream = Some(Stream {
                    id: id.clone(),
                    mods,
                    precise: w.precise,
                    phased: w.phase == ScrollPhase::Begin,
                    dead: false,
                    at: std::time::Instant::now(),
                });
                effects.extend(self.pointer_kind(hotty::POINTER_MOUSE, None));
                effects.extend(self.zone_wheel_step(&id, Some(cell), w));
                Some(taken(effects))
            }
        }
    }

    /// The screen's cell under the wheel, where the terminal says.
    fn zone_wheel_cell(
        &self,
        surface: &str,
        w: &ScrollInput,
        cells: &CellsInput,
    ) -> Option<(i64, i64)> {
        if surface.is_empty() {
            Some(self.zone_cell((w.x, w.y)))
        } else {
            cells.screen.map(|at| self.zone_cell(at))
        }
    }

    /// A step of the touchpad's swipe: its scroll moves the content the
    /// other way (§9.11), and its stop ends it, or cuts it when cancelled.
    /// The momentum after it goes nowhere.
    fn pad_swipe_step(&mut self, w: &ScrollInput, cancel: bool) -> Vec<Effect> {
        let (dx, dy) = self.zone_scroll_css(w);
        if w.phase != ScrollPhase::Momentum
            && let Some(s) = self.zones.swipe.as_mut()
        {
            s.translation = (s.translation.0 - dx, s.translation.1 - dy);
        }
        if w.phase != ScrollPhase::End {
            return Vec::new();
        }
        self.zones.drain_momentum = true;
        if !cancel {
            // The fingers' speed is the content's: a swipe goes against it.
            let speed = [w.velocity.0, w.velocity.1].map(|v| 0.0 - f64::from(v) / 1000.0);
            return self.swipe_ends(speed);
        }
        let e = self.swipe_event(hotty::kind::SWIPE_END, None);
        self.zones.swipe = None;
        vec![e]
    }

    fn zone_scroll_css(&self, w: &ScrollInput) -> (f64, f64) {
        match w.unit {
            ScrollUnit::Pixels | ScrollUnit::Pages => (w.dx, w.dy),
            ScrollUnit::Lines => {
                let (cw, ch) = crate::css_cell(&self.config.metrics);
                (w.dx * f64::from(cw), w.dy * f64::from(ch))
            }
        }
    }

    /// A step of a modified wheel zone `id` took, summed to the next
    /// frame; a different zone, keys or kind of scroll sends what was
    /// summed first.
    fn zone_wheel_step(
        &mut self,
        id: &str,
        cell: Option<(i64, i64)>,
        w: &ScrollInput,
    ) -> Vec<Effect> {
        let (dx, dy) = self.zone_scroll_css(w);
        let mods = w.mods.bits().unwrap_or(0);
        let mut effects = Vec::new();
        if self
            .zones
            .wheel
            .as_ref()
            .is_some_and(|s| s.id != id || s.mods != mods || s.precise != w.precise)
        {
            effects.extend(self.flush_zone_wheel());
        }
        if let Some(s) = self.zones.stream.as_mut() {
            s.at = std::time::Instant::now();
        }
        if dx == 0.0 && dy == 0.0 {
            return effects;
        }
        match self.zones.wheel.as_mut() {
            Some(s) => {
                s.dx += dx;
                s.dy += dy;
                if let Some(cell) = cell {
                    s.cell = cell;
                }
            }
            None => {
                self.zones.wheel = Some(WheelSum {
                    id: id.to_string(),
                    cell: cell.unwrap_or_default(),
                    dx,
                    dy,
                    mods,
                    precise: w.precise,
                })
            }
        }
        effects
    }

    /// The `wheel` summed since the last frame.
    fn flush_zone_wheel(&mut self) -> Vec<Effect> {
        let Some(s) = self.zones.wheel.take() else {
            return Vec::new();
        };
        vec![Host::zone_event(hotty::kind::WHEEL, &s.id, |e| {
            e.wheel = Some(hotty::Wheel {
                dx: s.dx,
                dy: s.dy,
                c: s.cell.0,
                r: s.cell.1,
                x: None,
                y: None,
                precise: s.precise,
            });
            e.mods = u32::from(s.mods);
            e.pointer = hotty::POINTER_MOUSE.to_string();
        })]
    }

    /// Whether the zones owe the next frame an event.
    pub(crate) fn zones_owed(&self) -> bool {
        self.zones.wheel.is_some()
            || self
                .zones
                .swipe
                .as_ref()
                .is_some_and(|s| s.translation != s.told)
            || self.zones.gesture.as_ref().is_some_and(|g| g.owed)
    }

    /// What the zones owe the frame: a swipe's move, a gesture's change and
    /// the wheel summed (SPEC §9.13), each at most once a frame.
    pub(crate) fn take_zones(&mut self) -> Vec<Effect> {
        let mut effects = self.flush_zone_wheel();
        if self
            .zones
            .swipe
            .as_ref()
            .is_some_and(|s| s.translation != s.told)
        {
            effects.push(self.swipe_event(hotty::kind::SWIPE, None));
        }
        if self.zones.gesture.as_ref().is_some_and(|g| g.owed) {
            let told = self.pinch_told();
            let g = self.zones.gesture.as_ref().expect("checked above");
            let gesture = self.pinch_gesture(g.centre, None);
            let id = g.id.clone();
            let g = self.zones.gesture.as_mut().expect("checked above");
            g.owed = false;
            g.told = told;
            effects.push(Host::zone_event(hotty::kind::GESTURE, &id, |e| {
                e.gesture = Some(gesture);
            }));
        }
        effects
    }
}

/// The id of the stream under way.
fn s_id(stream: &Option<Stream>) -> String {
    stream.as_ref().map(|s| s.id.clone()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_counts_from_zero_and_stops_at_the_span() {
        let z = hotty::Zone {
            id: "a".into(),
            c: 2,
            r: 1,
            w: 3,
            h: 1,
            swipe: true,
            gesture: false,
            wheel: Vec::new(),
        };
        assert!(covers(&z, (2, 1)));
        assert!(covers(&z, (4, 1)));
        assert!(!covers(&z, (5, 1)));
        assert!(!covers(&z, (1, 1)));
        assert!(!covers(&z, (2, 2)));
        assert!(!covers(&z, (-1, 1)));
        let huge = hotty::Zone {
            c: (1 << 53) - 1,
            w: (1 << 53) - 1,
            ..z
        };
        assert!(!covers(&huge, (i64::MAX, 1)));
        assert!(covers(&huge, ((1 << 53) - 1, 1)));
    }
}
