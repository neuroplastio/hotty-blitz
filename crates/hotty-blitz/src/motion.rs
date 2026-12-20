//! Motion (SPEC §5.6, §9.12): a stage is the one placement a program animates
//! views of its documents in, with no round trip. The views are copies of
//! unplaced documents bound to the stage: they take no focus and hear no
//! input.
//!
//! Each part stands alone: [`plan`] is what the program asked for, this
//! file the pose it has the views in and how that moves, [`input`] what the
//! user does to it, [`render`] when a frame is due and [`paint`] how one is
//! drawn. [`cells`] is native cells in a view, and goes without the others.
//! See docs/motion.md.

pub(crate) mod cells;
mod input;
mod paint;
mod plan;
mod render;

use crate::{Effect, Host, Metrics};
use input::{Drag, Pinch, Wheel};
pub(crate) use plan::Plan;
use plan::{View, bounded, duration};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Left, top, width and height, in CSS pixels.
type Rect4 = [f32; 4];
type Point = [f32; 2];
type Error = (&'static str, String);

/// Where a view whose ends show different things changes from one to the
/// other. Two layouts of one text over each other cannot be read, so it
/// shows one at a time.
const SWITCH: f32 = 0.65;

/// Whether the host has motion at all: `HOTTY_MOTION=0` turns it off, and
/// the capabilities then say nothing of it (docs/motion.md).
pub(crate) fn enabled() -> bool {
    std::env::var_os("HOTTY_MOTION").is_none_or(|v| v != "0")
}

// Both endpoints are in screen CSS pixels. A shared id morphs its box,
// including the clip. Unmatched views travel in opposite directions.
fn blend(a: &[View], b: &[View], p: f32, [dx, dy]: Point) -> Vec<View> {
    if p <= 0. {
        return a.to_vec();
    }
    if p >= 1. {
        return b.to_vec();
    }
    let mut left: BTreeMap<_, _> = a.iter().map(|v| (&v.id, v)).collect();
    let mut next = Vec::new();
    let lerp = |a: f32, b: f32| a + (b - a) * p;
    let rect = |a: Rect4, b: Rect4| std::array::from_fn(|i| lerp(a[i], b[i]));
    for v in b {
        let mut n = v.clone();
        // On the way it shows the cells it left with: those of the plan it
        // goes to are live once it is there, even if they are drawn already.
        n.grid = None;
        if let Some(old) = left.remove(&v.id) {
            if v.src.is_empty() || p < SWITCH {
                n.grid = old.grid;
            }
            n.r = rect(old.r, v.r);
            if old.clip.is_some() || v.clip.is_some() {
                n.clip = Some(rect(old.clip.unwrap_or(old.r), v.clip.unwrap_or(v.r)));
            }
            n.alpha = lerp(old.alpha, v.alpha);
            if old.src != v.src && p < SWITCH {
                n.src.clone_from(&old.src);
            }
        } else {
            n.r[0] -= dx * (1. - p);
            n.r[1] -= dy * (1. - p);
            if let Some(c) = &mut n.clip {
                c[0] -= dx * (1. - p);
                c[1] -= dy * (1. - p);
            }
            if dx == 0. && dy == 0. {
                n.alpha *= p;
            }
        }
        next.push(n);
    }
    let mut out = Vec::new();
    for v in a.iter().filter(|v| left.contains_key(&v.id)) {
        let mut n = v.clone();
        n.r[0] += dx * p;
        n.r[1] += dy * p;
        if let Some(c) = &mut n.clip {
            c[0] += dx * p;
            c[1] += dy * p;
        }
        if dx == 0. && dy == 0. {
            n.alpha *= 1. - p;
        }
        out.push(n);
    }
    out.extend(next);
    out
}

struct Flight {
    start: Instant,
    from: Vec<View>,
    to: Vec<View>,
    shift: Point,
    seconds: f32,
    range: Point,
}
impl Flight {
    fn at(&self, now: Instant) -> (Vec<View>, bool) {
        let t = (now.duration_since(self.start).as_secs_f32() / self.seconds).min(1.);
        let [a, b] = self.range;
        let progress = b + (a - b) * (1. - t).powi(3);
        (blend(&self.from, &self.to, progress, self.shift), t >= 1.)
    }
}

/// A stage's plan, the pose its views are in, and what moves it.
#[derive(Default)]
pub(crate) struct Stage {
    /// Nonzero while the presenter holds a scene of this stage.
    retained: u64,
    plan: Plan,
    pose: Vec<View>,
    flight: Option<Flight>,
    drag: Option<Drag>,
    pinch: Option<Pinch>,
    fingers: BTreeMap<u64, Point>,
    offsets: BTreeMap<String, f32>,
    hover: String,
    due: Option<Instant>,
    pending: String,
    scrubbed: Option<(String, f32)>,
    scale: f32,
    reduced: bool,
    wheel_until: Option<Instant>,
    wheel: Option<Wheel>,
    camera_due: Option<Instant>,
    camera_sent: Option<[f32; 3]>,
    coast: Option<(Instant, Point)>,
    visible: BTreeMap<String, u64>,
}

impl Stage {
    pub(crate) fn rev(&self) -> i64 {
        self.plan.rev
    }
    fn project(&self, views: &[View], camera: Option<[f32; 3]>) -> Vec<View> {
        views
            .iter()
            .map(|v| v.project(camera, &self.offsets))
            .collect()
    }
    fn base(&self) -> Vec<View> {
        self.project(&self.plan.views, self.plan.camera)
    }
    fn wake(&mut self) {
        self.due = Some(Instant::now());
    }
    fn animate(&mut self, to: Vec<View>, shift: Point, ms: u32) {
        self.flight = None;
        if self.pose.is_empty() || ms == 0 || self.reduced {
            self.pose = to;
        } else {
            self.flight = Some(Flight {
                start: Instant::now(),
                from: self.pose.clone(),
                to,
                shift,
                seconds: ms as f32 / 1000.,
                range: [0., 1.],
            });
        }
        self.wake();
    }
    /// A new plan, read and bound, in place of the last (`Plan::rev` is
    /// greater: the caller has seen to it).
    pub(crate) fn install(&mut self, plan: Plan, reduced: bool) {
        self.reduced = reduced;
        self.hover.clear();
        self.drag = None;
        self.pinch = None;
        self.wheel = None;
        self.camera_sent = plan.camera;
        self.camera_due = None;
        self.coast = None;
        self.fingers.clear();
        let confirmed = !self.pending.is_empty() && self.pending == plan.ack;
        self.pending.clear();
        self.scrubbed = None;
        self.plan = plan;
        let to = self.base();
        if confirmed {
            if let Some(f) = &mut self.flight {
                f.to = to;
            } else {
                self.pose = to;
            }
            self.wake();
        } else {
            self.animate(to, self.plan.shift, self.plan.ms);
        }
    }

    fn advance(&mut self, now: Instant, interval: Duration) -> Vec<View> {
        self.due = None;
        if let Some(f) = &self.flight {
            let (pose, done) = f.at(now);
            self.pose = pose;
            if done {
                self.flight = None;
            } else {
                self.due = Some(now + interval);
            }
        }
        self.inertia(now, interval);
        if self.camera_sent != self.plan.camera
            && self.plan.camera.is_some()
            && self.camera_due.is_none()
        {
            self.camera_due = Some(now + Duration::from_millis(120));
        }
        if let Some(t) = self.camera_due {
            self.due = Some(self.due.map_or(t, |u| u.min(t)));
        }
        let mut layers = self.pose.clone();
        if !self.hover.is_empty()
            && let Some(route) = self.plan.routes.get(&self.hover)
        {
            layers.extend(self.project(&route.views, route.camera));
        }
        layers
    }
}

/// The most pixels a stage or a source may have.
const MAX_PIXELS: u128 = 16_777_216;

pub(crate) fn fits(c: u16, r: u16, m: Metrics) -> bool {
    u128::from(c) * u128::from(r) * u128::from(m.cell_w) * u128::from(m.cell_h) <= MAX_PIXELS
}

impl Host {
    /// Whether this session has motion: it asked for 0.13, and nobody
    /// turned motion off.
    pub(crate) fn has_motion(&self) -> bool {
        self.motion && self.v013()
    }

    /// Where the terminal's cursor is, its column and row from 0: a
    /// terminal that says so before each command has the places of stages
    /// and cells checked (SPEC §5.6). [`Host::set_screen`] says which
    /// screen it is on.
    pub fn set_cursor(&mut self, col: u16, row: u16) {
        self.cursor = Some((col, row));
    }

    /// The stage a source names (SPEC §5.6: `a=doc:source=`), by its
    /// document, and the source's size.
    pub(crate) fn motion_source(
        &self,
        cmd: &hotty::Message,
        name: &str,
    ) -> Result<(usize, u16, u16), Error> {
        let bad = |why: &str| ("EINVAL", format!("bad motion source: {why}"));
        let target = cmd.get("source").unwrap_or("");
        let owner = self
            .surfaces
            .get(target)
            .filter(|s| s.source_for.is_none() && !s.detached())
            .ok_or_else(|| bad("no such stage"))?;
        let (c, r) = fixed_size(cmd).ok_or_else(|| bad("c and r are 1 to 1000"))?;
        if name == target {
            return Err(bad("it is its own stage"));
        }
        if self.surfaces.get(name).is_some_and(|s| s.placed) {
            return Err(bad("it is placed"));
        }
        if !fits(c, r, self.config.metrics) {
            return Err(bad("too large"));
        }
        Ok((owner.doc_id(), c, r))
    }

    /// Reads and checks `a=place:motion=1` for surface `name` (SPEC §5.6),
    /// changing nothing: the plan to install, bound to its cells.
    pub(crate) fn motion_plan(&self, cmd: &hotty::Message, name: &str) -> Result<Plan, Error> {
        let bad = |why: &str| ("EINVAL", format!("bad motion stage: {why}"));
        let s = self
            .surfaces
            .get(name)
            .ok_or(("ENOENT", format!("no surface {name}")))?;
        let (c, r) = fixed_size(cmd).ok_or_else(|| bad("c and r are 1 to 1000"))?;
        if !fits(c, r, self.config.metrics) {
            return Err(bad("too large"));
        }
        if s.detached() || s.source_for.is_some() {
            return Err(bad("the surface is detached or a source"));
        }
        if cmd.get("C") != Some("1")
            || cmd.get("b") == Some("1")
            || ["x", "y", "w", "h"].iter().any(|k| cmd.get(k).is_some())
        {
            return Err(bad("it is placed whole, with C=1"));
        }
        if let Some(at) = self.cursor
            && (at != (0, 0) || !self.menu.on_alt)
        {
            return Err(bad("it is not at the home of the alternate screen"));
        }
        if self
            .surfaces
            .iter()
            .any(|(n, s)| n != name && s.placed && s.motion.is_some())
        {
            return Err(bad("another stage is placed"));
        }
        let mut plan = Plan::read(&cmd.payload)?;
        if s.motion.as_ref().is_some_and(|m| plan.rev <= m.rev()) {
            return Err(bad("rev is not greater than the last"));
        }
        let id = s.doc_id();
        if let Some(n) = plan.sources().find(|n| !self.is_source(id, n)) {
            return Err(bad(&format!("no source {n}")));
        }
        self.bind_cells(&mut plan, (c, r))?;
        Ok(plan)
    }

    fn is_source(&self, owner: usize, name: &str) -> bool {
        self.surfaces
            .get(name)
            .is_some_and(|s| s.source_for == Some(owner) && !s.placed)
    }

    /// Every stage is an ordinary placement again: the session has no
    /// motion any more.
    pub(crate) fn end_motion(&mut self) {
        for s in self.surfaces.values_mut() {
            if s.motion.take().is_some() {
                s.set_dirty();
            }
        }
        self.cells.clear();
    }

    /// The stage placed as surface `name`, ready for input.
    pub(crate) fn motion_stage(&mut self, name: &str) -> Option<&mut Stage> {
        let s = self.surfaces.get_mut(name).filter(|s| s.placed)?;
        let stage = s.motion.as_deref_mut()?;
        stage.scale = self.config.metrics.scale.max(0.01);
        stage.reduced = self.reduced_motion;
        Some(stage)
    }
}

/// The size a command gives, both ways, from 1 to 1000 cells.
fn fixed_size(cmd: &hotty::Message) -> Option<(u16, u16)> {
    let size = |k| {
        cmd.get(k)
            .and_then(|n| n.parse::<u16>().ok())
            .filter(|n| (1..=1000).contains(n))
    };
    Some((size("c")?, size("r")?))
}

#[cfg(test)]
mod tests;
