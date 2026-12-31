//! Motion (SPEC §5.6, §9.12): a stage is the one placement a program animates
//! views of its documents in, with no round trip. The views are copies of
//! unplaced documents bound to the stage: they take no focus and hear no
//! input.
//!
//! Each part stands alone: [`plan`] is what the program asked for, this
//! file the pose it has the views in and how that moves, [`input`] what the
//! user does to it, [`handover`] how its pictures give way to what is
//! live, [`render`] when a frame is due and [`paint`] how one is
//! drawn. [`cells`] is native cells in a view, and goes without the others.
//! See docs/motion.md.

pub(crate) mod cells;
mod handover;
mod input;
mod paint;
mod plan;
mod render;

use crate::input::Event;
use crate::{Effect, Host, Metrics};
use handover::Layer;
use input::{Dead, Drag, Had, Momentum, Pinch, Wheel};
pub(crate) use plan::Plan;
pub(crate) use plan::{Ease, ease_valid};
use plan::{View, bounded, duration, eased};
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

// Both endpoints are in the stage's CSS pixels. A shared id morphs its box,
// including the clip. Unmatched views travel in opposite directions.
fn blend(a: &[View], b: &[View], p: f32, [dx, dy]: Point) -> Vec<View> {
    if p <= 0. {
        return a.to_vec();
    }
    let mut left: BTreeMap<_, _> = a.iter().map(|v| (&v.id, v)).collect();
    let mut next = Vec::new();
    for v in b {
        let mut n = v.clone();
        let q = v.progress(p);
        let lerp = |a: f32, b: f32| if q >= 1. { b } else { a + (b - a) * q };
        let rect = |a: Rect4, b: Rect4| std::array::from_fn(|i| lerp(a[i], b[i]));
        if let Some(old) = left.remove(&v.id) {
            // It shows what it left with, unless its end prepared something.
            n.grid = None;
            n.held.clear();
            if v.src.is_empty() || p < SWITCH {
                n.grid = old.grid;
                n.held.clone_from(&old.held);
                n.pic = old.pic;
                n.src.clone_from(&old.src);
            }
            n.r = rect(old.r, v.r);
            if old.clip.is_some() || v.clip.is_some() {
                n.clip = Some(rect(old.clip.unwrap_or(old.r), v.clip.unwrap_or(v.r)));
            }
            n.alpha = lerp(old.alpha, v.alpha);
        } else {
            // What is there now can come along only as a part (`parts`).
            if !v.src.is_empty() || (v.part.is_none() && v.held.is_empty()) {
                n.grid = None;
                n.held.clear();
            }
            if let Some(f) = &v.from {
                let start = f.r.unwrap_or(v.r);
                n.r = rect(start, v.r);
                if f.clip.is_some() || v.clip.is_some() {
                    let clip = f.clip.or(v.clip).unwrap_or(start);
                    n.clip = Some(rect(clip, v.clip.unwrap_or(v.r)));
                }
                n.alpha = lerp(f.alpha.unwrap_or(v.alpha), v.alpha);
                next.push(n);
                continue;
            }
            n.r[0] -= dx * (1. - q);
            n.r[1] -= dy * (1. - q);
            if let Some(c) = &mut n.clip {
                c[0] -= dx * (1. - q);
                c[1] -= dy * (1. - q);
            }
            if dx == 0. && dy == 0. {
                n.alpha *= q;
            }
        }
        next.push(n);
    }
    if p >= 1. {
        return next;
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

/// `t`, moved as far as `to` is from `from`, either way.
fn moved(t: Instant, from: Instant, to: Instant) -> Instant {
    if to >= from {
        t + (to - from)
    } else {
        t.checked_sub(from - to).unwrap_or(t)
    }
}

struct Flight {
    start: Instant,
    /// False until the first frame of a plan's or a scrub's move
    /// (`parts`), which it starts with.
    begun: bool,
    from: Vec<View>,
    to: Vec<View>,
    shift: Point,
    seconds: f32,
    range: Point,
    ease: Option<Ease>,
    /// The pose it lands in, where that is not its last frame's: live
    /// again, for a move that no answer is awaited for.
    land: Option<Vec<View>>,
    /// Its first frame is not on the screen yet.
    hold: Option<Hold>,
}

/// A move begins with the first frame that is shown. It goes on for the time
/// that a frame usually takes to the screen, and then waits for it: what
/// holds that frame up, such as a texture that waits for the GPU, makes the
/// move late, and takes nothing off it.
struct Hold {
    /// The scene that has the first frame.
    sequence: u64,
    /// The time that scene's pose was made for.
    pose: Instant,
    /// Where the move's clock stands meanwhile: at that pose for a
    /// terminal that says when the scene is shown, so that nothing runs
    /// ahead of a first frame that is not out, and `AHEAD` frames on for
    /// one that says only that it is.
    at: Instant,
    /// A window that is not drawn shows no frame at all.
    end: Instant,
}

/// How many frames a move goes on before its first is shown.
const AHEAD: u32 = 2;
/// How long it waits for that at most.
const HOLD_MAX: Duration = Duration::from_secs(1);

impl Flight {
    fn progress(&self, now: Instant) -> (f32, bool) {
        if !self.begun {
            return (self.range[0], false);
        }
        let now = self.hold.as_ref().map_or(now, |h| now.min(h.at));
        let t = (now.duration_since(self.start).as_secs_f32() / self.seconds).min(1.);
        let [a, b] = self.range;
        let p = if t >= 1. {
            b
        } else {
            a + (b - a) * eased(self.ease, t)
        };
        (p, t >= 1.)
    }

    /// The first frame is on the screen, or nobody waits for it any more.
    fn go(&mut self, now: Instant) {
        if let Some(h) = self.hold.take() {
            self.start += now.saturating_duration_since(h.at);
        }
    }

    /// The first frame is on the screen at `shown`, or was: its pose is
    /// the pose of that time, so the move's start moves by what lies
    /// between that and the time the pose was made for, either way (SPEC
    /// §9.14: the move begins when that frame is on the screen, and a late
    /// one takes nothing off it). The time of the last pose made, moved
    /// the same way: where the frames to come count on from.
    fn shown(&mut self, shown: Instant, last: Instant) -> Option<Instant> {
        let h = self.hold.take()?;
        self.start = moved(self.start, h.pose, shown);
        Some(moved(last.min(h.at), h.pose, shown))
    }

    /// The pose on its way, and whether that is over.
    fn at(&self, now: Instant) -> (Vec<View>, bool) {
        let (p, done) = self.progress(now);
        (blend(&self.from, &self.to, p, self.shift), done)
    }
}

/// A route that the program moves itself (`a=scrub`).
struct Steer {
    route: String,
    from: Vec<View>,
    /// It left from rest, so its start is the plan's own pose.
    rested: bool,
    at: f32,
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
    /// The time of the last pose that a clock made (a move, the camera's
    /// coast), and so where the display's grid of frames stands for the
    /// next one (`frame_time`). None at rest.
    grid: Option<Instant>,
    /// The time the host named for the frame to come (`frame_at`).
    named: Option<Instant>,
    /// How far ahead of its making the host last said a frame is shown: a
    /// pose that no call named is of `now` and this, so that those made
    /// before the host's clock runs are in the same time as those after.
    pub(crate) lead: Duration,
    /// The last pose was of a time the host named.
    ticked: bool,
    /// The first scene of the move under way and the time it counts as
    /// shown at, once the terminal said one (`first_shown`).
    shown: Option<(u64, Instant)>,
    /// The frame being made is the first of a move (`parts`).
    first: bool,
    pending: String,
    scrubbed: Option<(String, f32)>,
    scale: f32,
    reduced: bool,
    wheel_until: Option<Instant>,
    wheel: Option<Wheel>,
    camera_due: Option<Instant>,
    /// The program is to hear that the move is over.
    tells: bool,
    /// The time that a move's last pose is of, where it was made ahead of
    /// it: the move is over then, and `landed` waits for it.
    lands: Option<Instant>,
    camera_sent: Option<[f32; 3]>,
    coast: Option<(Instant, Point)>,
    visible: BTreeMap<String, u64>,
    steer: Option<Steer>,
    /// What held views show while they move, by `View::pic`: the part of
    /// the surface as it was last presented.
    pictures: BTreeMap<u64, Picture>,
    /// The `View::pic` of the cells that begin to move now: the terminal's
    /// frame as it was last presented. 0 until a frame needs it.
    shot: u64,
    /// The views that show what is live there and not their pictures, by
    /// id: since this plan came, and once the terminal shows the cells as
    /// they were at that mark (`Host::cells_mark`).
    ready: BTreeMap<String, u64>,
    /// The last mark that this stage waits for, until when at most, and the
    /// one that the terminal shows.
    wants: u64,
    wants_until: Option<Instant>,
    painted: u64,
    /// The mark of the plan that is shown now. Until the terminal shows the
    /// cells of it, a presenter that can swaps a scene in together with them.
    arrives: u64,
    /// What the plan found on the screen was presented once more, with
    /// pictures in place of what is live. The move's first scene follows
    /// (`again`).
    stilled: bool,
    again: bool,
    /// Where the stage is and its size, in cells.
    area: [u16; 4],
    /// What has the camera, as the program was last told (`phase`, SPEC
    /// §9.12), and the reports of a change that wait for the call or the
    /// render that made them to hand them over (`effects`).
    told: Had,
    said: Vec<Event>,
    /// A wheel's notch moved the camera since the last report. Nobody can
    /// tell its stop, so the next report leaves `phase` out.
    notched: bool,
    /// What was down when a plan or an action ended the input.
    dead: Dead,
    /// A touchpad's direct scroll is between its begin and its end.
    scrolling: bool,
    /// Fingers that took the camera are down. It is held until the last of
    /// them is up, whatever the others did meanwhile.
    touching: bool,
    /// The platform's momentum after a direct scroll.
    momentum: Option<Momentum>,
    /// The terminal tells a touchpad's scroll's begin and stop
    /// (`Host::set_zones`): it holds the camera between them. Any other
    /// scroll is a wheel's.
    pub(crate) stops: bool,
    /// The platform sends momentum after a direct scroll (AppKit), so a
    /// scroll's end waits a moment for it: `coast` or `rest`, never both.
    pub(crate) flings: bool,
}

/// The part `grid` of the surface `name`, taken for the moves since `shot`.
struct Picture {
    name: String,
    grid: [u16; 4],
    shot: u64,
    frame: crate::Frame,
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
    /// The plan's own pose, with nothing left of a move.
    fn rest(&self) -> Vec<View> {
        let mut views = self.base();
        views.iter_mut().for_each(|v| v.pic = 0);
        views
    }
    fn wake(&mut self) {
        self.due = Some(Instant::now());
    }
    /// Whether a clock moves it: a plan's move that has begun, a scrub's, a
    /// release that settles, or the camera's coast.
    pub(crate) fn moves(&self) -> bool {
        self.flight.as_ref().is_some_and(|f| f.begun) || self.coast.is_some()
    }
    /// Its first scene `sequence`, or a later one, is on the screen at
    /// `shown`: the pose it has is of that time, and the next frame's is
    /// made when it is named, or due by the grid from there.
    ///
    /// The terminal may say it again for the same scene with a better
    /// time (what it predicted at the swap, and then what the display
    /// did): the last word counts. The move's start and the time of the
    /// last pose made move by the difference, so that a guess that was a
    /// frame off costs neither a pose that stands nor one that jumps.
    pub(crate) fn first_shown(&mut self, sequence: u64, shown: Instant) {
        let Some(f) = self.flight.as_mut() else {
            return;
        };
        if f.hold.as_ref().is_some_and(|h| sequence >= h.sequence) {
            let last = self.grid.unwrap_or(shown);
            if let Some(last) = f.shown(shown, last) {
                (self.grid, self.ticked) = (Some(last), false);
                self.shown = Some((sequence, shown));
            }
        } else if f.hold.is_none()
            && let Some((first, was)) = self.shown.filter(|s| s.0 == sequence)
        {
            f.start = moved(f.start, was, shown);
            self.grid = self.grid.map(|g| moved(g, was, shown));
            self.shown = Some((first, shown));
        }
    }
    /// The host's frame to come is shown at `at`: a stage that a clock
    /// moves is due now, and its pose will be the one of that time. A time
    /// within `slack` of the pose it has asks for nothing (a second render
    /// in one frame of the display), and neither does a first scene that
    /// stands still until it is shown. Whether a clock moves it. One that
    /// no clock moves takes the time as its `lead`: how long a pose that
    /// no call names waits for its frame.
    pub(crate) fn frame_at(&mut self, now: Instant, at: Instant, slack: Duration) -> bool {
        if !self.moves() {
            self.lead = at.saturating_duration_since(now);
            return false;
        }
        let stands = self
            .flight
            .as_ref()
            .and_then(|f| f.hold.as_ref())
            .is_some_and(|h| self.grid.is_some_and(|g| g >= h.at));
        if !stands && self.grid.is_none_or(|g| at > g + slack) {
            self.named = Some(at);
            self.due = Some(self.due.map_or(now, |t| t.min(now)));
        }
        true
    }
    /// The time that the pose made at `now` is of. A host that named when
    /// its frame is shown gets the pose of that time. Otherwise the poses
    /// stand on a grid of the display's frames, as a surface's animations
    /// do (`on_grid`), `lead` ahead: the next grid time for a host that
    /// comes within half an interval of it, so that neither a timer armed
    /// in whole milliseconds nor a clock that comes a little early or late
    /// moves a pose or the one after it; the pose it has for one that
    /// comes sooner (a frame for something else); and its own time, with
    /// the grid anchored there, for one that lost a frame or more: it
    /// skips to its time and never runs slow. A stage at rest has no grid.
    fn frame_time(&mut self, now: Instant, interval: Duration) -> Instant {
        // A name that no render used (the host was busy, the stage went
        // unseen) is of a frame long shown: it counts for nothing.
        let named = self.named.take().filter(|t| *t + interval >= now);
        if self.flight.is_none() && self.coast.is_none() {
            (self.grid, self.ticked) = (None, false);
            return now;
        }
        let ahead = now + self.lead;
        let (at, ticked) = match (named, self.grid) {
            (Some(t), Some(g)) => (t.max(g), true),
            (Some(t), None) => (t, true),
            (None, None) => (ahead, false),
            (None, Some(g)) => {
                let next = g + interval;
                if ahead + interval / 2 < next {
                    (g, self.ticked)
                } else if ahead < next + interval / 2 {
                    (next, false)
                } else {
                    (ahead, false)
                }
            }
        };
        (self.grid, self.ticked) = (Some(at), ticked);
        at
    }
    /// When the pose after the one of `at` is due. On the grid that is half
    /// an interval before its time: a host that comes then, or up to an
    /// interval late, makes that pose. A host that names its frames comes
    /// by its own clock (`frame_at`); should that stop, as in a window
    /// nobody draws, the move goes on by the grid a little later, and
    /// still lands.
    fn frame_due(&self, now: Instant, at: Instant, interval: Duration) -> Instant {
        if self.ticked {
            at.max(now) + (interval * 4).max(Duration::from_millis(50))
        } else {
            // The half that `frame_time` counts back from the next point.
            let due = at + (interval - interval / 2);
            due.checked_sub(self.lead).unwrap_or(due)
        }
    }
    /// Goes to `to` from where the views are. With `land` that is where it
    /// ends, and otherwise it stays for the program's answer.
    fn animate(&mut self, to: Vec<View>, shift: Point, ms: u32, land: Option<Vec<View>>) {
        self.fly(self.pose.clone(), to, shift, ms, [0., 1.], None, land);
    }

    #[allow(clippy::too_many_arguments)]
    fn fly(
        &mut self,
        from: Vec<View>,
        to: Vec<View>,
        shift: Point,
        ms: u32,
        range: Point,
        ease: Option<Ease>,
        land: Option<Vec<View>>,
    ) {
        self.flight = None;
        if from.is_empty() || ms == 0 || self.reduced {
            if let Some(land) = land {
                self.pose = land;
            } else {
                self.pose = blend(&from, &to, 1., shift);
            }
        } else {
            // Its first pose is of its own first frame, and the grid of
            // the frames after it stands from there.
            (self.grid, self.named, self.shown) = (None, None, None);
            self.flight = Some(Flight {
                start: Instant::now(),
                begun: true,
                from,
                to,
                shift,
                seconds: ms as f32 / 1000.,
                range,
                ease,
                land,
                hold: None,
            });
        }
        self.wake();
    }

    /// Puts a route of the plan at `at` of its progress, in `ms`
    /// (`a=scrub`). False where the plan has no such route.
    pub(crate) fn steer(&mut self, route: &str, at: f32, ms: u32, ease: Option<Ease>) -> bool {
        let Some(r) = self.plan.routes.get(route) else {
            return false;
        };
        if self.by_hand() {
            return true;
        }
        self.tells = ms > 0;
        if self.reduced {
            self.wake();
            return true;
        }
        let to = self.project(&r.views, r.camera);
        let shift = r.shift;
        let mut s = match self.steer.take() {
            Some(mut s) if s.route == route => {
                if let Some(f) = &self.flight {
                    s.at = f.progress(Instant::now()).0;
                }
                s
            }
            _ => {
                let rested = self.landed();
                self.settle_views();
                self.shot = 0;
                Steer {
                    route: route.to_string(),
                    from: if rested {
                        self.base()
                    } else {
                        self.pose.clone()
                    },
                    rested,
                    at: 0.,
                }
            }
        };
        self.hover.clear();
        self.coast = None;
        self.scrubbed = None;
        let home = (at <= 0.).then(|| self.rest());
        if let Some(base) = &home
            && !s.rested
        {
            // It began in the middle of another move: straight home, and
            // from there anew.
            s.route.clear();
            self.animate(base.clone(), [0.; 2], ms, home);
        } else if ms > 0 {
            self.fly(s.from.clone(), to, shift, ms, [s.at, at], ease, home);
        } else {
            self.flight = None;
            if let Some(home) = home {
                self.pose = home;
            } else {
                self.pose = blend(&s.from, &to, at, shift);
            }
            self.wake();
        }
        if let Some(f) = &mut self.flight {
            f.begun = false;
        }
        if at > 0. || self.flight.is_some() {
            self.steer = Some(Steer { at, ..s });
        } else {
            self.thaw();
        }
        true
    }

    /// The cells are another size, or the screen is: a move is over, and
    /// what it shows is where it was going.
    pub(crate) fn land(&mut self) {
        self.ready.clear();
        let to = self.flight.take().map(|f| f.land.unwrap_or(f.to));
        if self.steer.take().is_some() {
            self.pose = self.rest();
        } else if let Some(to) = to {
            self.pose = to;
        }
        self.wake();
    }
    /// A new plan, read and bound, in place of the last (`Plan::rev` is
    /// greater: the caller has seen to it), for a stage on `area`.
    /// Whether the stage's place or size is another than before.
    pub(crate) fn install(&mut self, plan: Plan, reduced: bool, area: [u16; 4]) -> bool {
        let moved = std::mem::replace(&mut self.area, area) != area;
        self.settle_views();
        self.reduced = reduced;
        self.hover.clear();
        self.kill();
        self.wheel = None;
        self.camera_sent = plan.camera;
        self.camera_due = None;
        self.tells = plan.ms > 0 && (plan.uses_parts() || self.steer.is_some());
        self.shot = 0;
        let confirmed = !self.pending.is_empty() && self.pending == plan.ack;
        let answered = !self.pending.is_empty();
        self.pending.clear();
        self.scrubbed = None;
        // A route that the program moved, or never began, goes on to its
        // end and lands in the new pose.
        let route = self.steer.take().filter(|s| s.route == plan.ack);
        let route = match self.plan.routes.get(&plan.ack) {
            Some(r) if !answered && (route.is_some() || plan.uses_parts()) => {
                let to = self.project(&r.views, r.camera);
                let (from, at) = match route {
                    Some(s) => {
                        let at = self.flight.as_ref().map(|f| f.progress(Instant::now()).0);
                        (s.from, at.unwrap_or(s.at))
                    }
                    None => (self.pose.clone(), 0.),
                };
                Some((from, to, r.shift, at))
            }
            _ => None,
        };
        self.plan = plan;
        let to = self.base();
        let (ms, ease) = (self.plan.ms, self.plan.ease);
        if moved {
            self.flight = None;
            self.pose = to;
            self.wake();
        } else if confirmed {
            if let Some(f) = &mut self.flight {
                if self.plan.uses_parts() {
                    f.land = Some(to);
                } else {
                    f.land = Some(to.clone());
                    f.to = to;
                }
            } else {
                self.pose = to;
            }
            self.wake();
        } else if let Some((from, end, shift, at)) = route {
            self.fly(from, end, shift, ms, [at, 1.], ease, Some(to));
        } else {
            let (end, shift) = match &self.plan.via {
                Some(via) => (self.project(&via.views, via.camera), via.shift),
                None => (to.clone(), self.plan.shift),
            };
            self.fly(self.pose.clone(), end, shift, ms, [0., 1.], ease, Some(to));
        }
        if self.plan.uses_parts()
            && let Some(f) = &mut self.flight
        {
            f.begun = false;
        }
        moved
    }

    /// A plan came with the cells of this mark: it shows parts of them, or
    /// the stage's place or size changed with it. A presenter that can
    /// shows its scene no sooner than those cells (`needs`), so the world is
    /// not seen laid out for the new place at the old one.
    pub(crate) fn arrive(&mut self, mark: u64, tells: bool) {
        // Until the last plan's are shown, what stands there does.
        self.stilled &= self.painted < self.arrives;
        self.arrives = mark;
        self.want_cells(mark, tells);
    }

    /// The mark of the cells that a scene made now belongs to, 0 for those
    /// on the screen.
    fn needs(&self) -> u64 {
        if self.painted < self.arrives {
            self.arrives
        } else {
            0
        }
    }

    /// It is to show live cells, with all that the program wrote before
    /// `mark`: the terminal draws them on its own time, and `tells` when.
    pub(crate) fn want_cells(&mut self, mark: u64, tells: bool) {
        // The wait ends HOLD_MAX after the oldest mark that is still to be
        // shown: marks that follow one another don't put its end off, and
        // no scene waits for cells that never come (a window nobody sees,
        // an update left open).
        let until = self.wants_until.filter(|_| self.painted < self.wants);
        self.wants = mark;
        self.wants_until = tells.then(|| until.unwrap_or_else(|| Instant::now() + HOLD_MAX));
        if !tells {
            self.painted = mark;
        }
    }

    /// `swaps`: the presenter shows a scene no sooner than its cells.
    fn advance(&mut self, now: Instant, interval: Duration, swaps: bool) -> Vec<Layer> {
        self.due = None;
        // What waits for something goes by `now`, and what moves by `at`.
        let at = self.frame_time(now, interval);
        if self.wants_until.is_some_and(|t| now >= t) {
            self.painted = self.wants;
        }
        if self.painted >= self.wants {
            self.wants_until = None;
        }
        // The first frame may come late, after all that the program sent
        // with the plan is drawn. The move begins with it, and not before
        // the terminal shows the cells and the surfaces that came with it.
        let mut waits = self.wants_until.is_some();
        if let Some(t) = self.wants_until {
            self.due = Some(t);
        }
        if waits && swaps && self.flight.as_ref().is_some_and(|f| !f.begun) {
            waits = !std::mem::replace(&mut self.stilled, true);
            self.again = waits;
        }
        if let Some(f) = self.flight.as_mut().filter(|f| !f.begun && !waits) {
            f.begun = true;
            f.start = f.start.max(at.checked_sub(interval).unwrap_or(at));
            self.first = true;
        }
        if let Some(f) = &mut self.flight
            && f.hold.as_ref().is_some_and(|h| now >= h.end)
        {
            f.go(at);
        }
        if let Some(f) = &self.flight {
            let (pose, done) = f.at(at);
            self.pose = pose;
            // It lands on cells that the terminal shows.
            if done && self.wants_until.is_none() {
                self.lands = (at > now).then_some(at);
                if let Some(land) = self.flight.take().and_then(|f| f.land) {
                    self.steer = None;
                    self.pose = land;
                    if self.live() {
                        self.thaw();
                    }
                }
            } else {
                self.due = Some(self.frame_due(now, at, interval));
            }
        }
        let next = self.frame_due(now, at, interval);
        self.inertia(now, at, next);
        self.tell(false);
        if self.camera_sent != self.plan.camera
            && self.plan.camera.is_some()
            && self.camera_due.is_none()
        {
            self.camera_due = Some(now + Duration::from_millis(120));
        }
        if let Some(t) = self.camera_due {
            self.due = Some(self.due.map_or(t, |u| u.min(t)));
        }
        let mut layers = self.layers();
        if let Some(f) = self.flight.as_ref().filter(|f| !f.begun)
            && f.range[0] == 0.
        {
            // Until then nothing has come yet.
            layers.retain(|l| f.from.iter().any(|v| v.id == l.view.id));
        }
        if !self.hover.is_empty()
            && let Some(route) = self.plan.routes.get(&self.hover)
        {
            let hole = self.live();
            let views = self.project(&route.views, route.camera);
            layers.extend(views.into_iter().map(|view| Layer {
                hole: hole && view.grid.is_some(),
                view,
            }));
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

    /// Whether the presenter tells of the scenes it shows (`scene_shown`),
    /// and of the cells (`cells_shown`).
    /// Whether the terminal says when a stage's scene is on the screen
    /// (`scene_shown_in`), and not only that it is. A move then stands in
    /// its first pose until that is said, so that no pose runs ahead of a
    /// frame that is not out; else it goes on for two frames and waits.
    pub fn set_tells_shown_time(&mut self, on: bool) {
        self.tells_time = on;
    }

    pub fn set_tells_shown(&mut self, on: bool) {
        self.tells_shown = on;
        if !on {
            let now = Instant::now();
            for stage in self.surfaces.values_mut().filter_map(|s| s.motion.as_mut()) {
                if let Some(f) = &mut stage.flight {
                    f.go(now);
                }
                stage.painted = stage.wants;
            }
        }
    }

    /// A frame of the display begins, and what the next render makes is
    /// shown `ahead` from now. A stage that a clock moves (`stage_moves`)
    /// is due at once, and its pose in that render is the one of that
    /// time: one pose for each frame that is shown, whatever the host's
    /// own timer does. Naming the same frame again asks for nothing. A
    /// host that never calls it gets its poses on a grid of the display's
    /// frames (`set_refresh_rate`), and [`Host::next_frame`] says when.
    /// Whether a stage moves: call it at every frame of the display while
    /// it does.
    ///
    /// While no stage moves the call names no frame. `ahead` is then how
    /// long a pose that no call names waits for its frame: a move's first
    /// poses, made before the display's clock runs, and a new plan's in
    /// the middle of a move. A name says when the frame after the one in
    /// the making is shown, which is later than that, so a name during a
    /// move leaves it alone: with the name's own lead such poses were a
    /// frame ahead, the names that followed fell behind them and asked
    /// for nothing, and the grid made every pose to the move's end.
    pub fn frame_shown_in(&mut self, ahead: Duration) -> bool {
        // No display shows a frame a second after it is made.
        let ahead = ahead.min(Duration::from_secs(1));
        let now = Instant::now();
        // Two calls in one frame of the display name the same time, give
        // or take what passed between them; a millisecond tells them from
        // the next frame's whatever rate the terminal told.
        let slack = (self.frame_interval() / 4).min(Duration::from_millis(1));
        let mut moves = false;
        for s in self.surfaces.values_mut().filter(|s| s.placed && !s.unseen) {
            if let Some(stage) = s.motion.as_deref_mut() {
                moves |= stage.frame_at(now, now + ahead, slack);
            }
        }
        if !moves {
            self.lead = ahead;
        }
        moves
    }

    /// Whether a clock moves a stage that is placed and seen: a plan's
    /// move that has begun, a scrub's, a release that settles, or the
    /// camera's coast.
    pub fn stage_moves(&self) -> bool {
        self.surfaces
            .values()
            .filter(|s| s.placed && !s.unseen)
            .any(|s| s.motion.as_deref().is_some_and(Stage::moves))
    }

    /// The scene `sequence` of the stage `name`, or a later one, is on the
    /// screen `us` microseconds from now, or was that long ago (negative):
    /// [`Host::scene_shown`] with the time. A move whose first scene it is
    /// goes on from there, and that scene's pose is the pose of that time:
    /// the frame after it shows the pose one frame of the display on,
    /// however long the first took to the screen.
    ///
    /// It may come again for the same scene with a better time, and for
    /// scenes that are no move's first, where it says nothing.
    pub fn scene_shown_in(&mut self, name: &str, generation: u64, sequence: u64, us: i64) {
        // No display shows a frame a second after it is made.
        let off = Duration::from_micros(us.unsigned_abs().min(1_000_000));
        let now = Instant::now();
        let shown = if us >= 0 {
            now + off
        } else {
            now.checked_sub(off).unwrap_or(now)
        };
        if let Some(stage) = self.surfaces.get_mut(name).and_then(|s| s.motion.as_mut())
            && stage.retained == generation
        {
            stage.first_shown(sequence, shown);
        }
    }

    /// The scene `sequence` of the stage `name`, or a later one, is on the
    /// screen.
    pub fn scene_shown(&mut self, name: &str, generation: u64, sequence: u64) {
        if let Some(stage) = self.surfaces.get_mut(name).and_then(|s| s.motion.as_mut())
            && stage.retained == generation
            && let Some(f) = &mut stage.flight
            && f.hold.as_ref().is_some_and(|h| sequence >= h.sequence)
        {
            f.go(Instant::now());
        }
    }

    /// The terminal draws several parts of its cells in a stage at once
    /// (`parts`), and its screen has this size. `None`: it does not.
    pub fn set_parts(&mut self, screen: Option<(u16, u16)>) -> Vec<Effect> {
        let was = std::mem::replace(&mut self.screen, screen);
        if was == screen {
            return Vec::new();
        }
        if was.is_some() {
            for stage in self.surfaces.values_mut().filter_map(|s| s.motion.as_mut()) {
                stage.land();
            }
        }
        if was.is_some() == screen.is_some() {
            return Vec::new();
        }
        self.caps_changed()
    }

    /// `a=live`: what a view of a stage shows live is ready.
    pub(crate) fn live_ready(&mut self, cmd: &hotty::Message, name: &str) -> Result<(), Error> {
        let s = self
            .surfaces
            .get_mut(name)
            .ok_or(("ENOENT", format!("no surface {name}")))?;
        let stage = s.motion.as_deref_mut().filter(|_| s.placed);
        let mark = self.cells_mark + 1;
        let Some(stage) = stage.filter(|m| m.rev() != 0) else {
            return Err(("EINVAL", "bad live: not a stage".to_owned()));
        };
        stage.want_cells(mark, self.tells_shown);
        stage.ready(cmd.get("t").unwrap_or_default(), mark);
        self.mark_cells();
        Ok(())
    }

    /// A stage is to show the cells with all that the program wrote up to
    /// here. A surface that is still to be drawn, as a slow one on its own
    /// thread, comes to them later (`catch_up`).
    pub(crate) fn mark_cells(&mut self) {
        self.cells_mark += 1;
        let (mark, now) = (self.cells_mark, Instant::now());
        let behind = self
            .surfaces
            .iter()
            .filter(|(_, s)| s.placed && s.motion.is_none())
            .filter(|(n, s)| !s.drew(mark) || self.ready.iter().any(|(r, _)| r == *n))
            .map(|(n, _)| n);
        let behind = behind.chain(self.away.keys()).cloned();
        self.cells_behind.extend(behind.map(|n| (n, mark, now)));
    }

    /// In a render: the frames that came with it are in the terminal's
    /// picture after it.
    pub(crate) fn catch_up(&mut self) {
        let now = Instant::now();
        self.cells_behind.retain(|(name, mark, since)| {
            now.duration_since(*since) < HOLD_MAX
                && (self.away.contains_key(name)
                    || self
                        .surfaces
                        .get(name)
                        .is_some_and(|s| s.placed && s.motion.is_none() && !s.drew(*mark)))
        });
    }

    /// Counts what makes a stage show live cells, up to the last whose
    /// surfaces are drawn too. The terminal reads it with the cells that it
    /// is about to draw, and says when those are on the screen
    /// (`cells_shown`).
    pub fn cells_mark(&self) -> u64 {
        let behind = self.cells_behind.iter().map(|(_, mark, _)| mark - 1);
        behind.min().unwrap_or(self.cells_mark)
    }

    /// The cells on the screen are those of this mark, or later ones.
    pub fn cells_shown(&mut self, mark: u64) {
        for stage in self.surfaces.values_mut().filter_map(|s| s.motion.as_mut()) {
            let waited = stage.painted < stage.wants;
            stage.painted = stage.painted.max(mark);
            if waited && stage.painted >= stage.wants && stage.flight.is_some() {
                stage.wake();
            }
        }
    }

    /// Whether a synchronized update (DEC mode 2026) is open. The terminal
    /// says it before each paint: until it ends a stage keeps what it
    /// showed, for a move that the update may start.
    pub fn set_updating(&mut self, open: bool) {
        self.updating = open;
    }

    pub(crate) fn has_parts(&self) -> bool {
        self.screen.is_some() && self.has_cells()
    }

    /// `a=scrub`: the program puts a route of its stage at a point.
    pub(crate) fn scrub_route(&mut self, cmd: &hotty::Message, name: &str) -> Result<(), Error> {
        #[derive(serde::Deserialize)]
        struct Scrub {
            at: f32,
            #[serde(default)]
            ms: u32,
            #[serde(default)]
            ease: Option<Ease>,
        }
        let bad = |why: &str| ("EINVAL", format!("bad scrub: {why}"));
        let s = self
            .surfaces
            .get_mut(name)
            .ok_or(("ENOENT", format!("no surface {name}")))?;
        let stage = s
            .motion
            .as_deref_mut()
            .filter(|_| s.placed)
            .ok_or_else(|| bad("not a stage"))?;
        let b: Scrub = rmp_serde::from_slice(&cmd.payload).map_err(|e| bad(&e.to_string()))?;
        if !(0.0..=1.).contains(&b.at) || b.ms > 2000 || !ease_valid(b.ease) {
            return Err(bad("a field out of range"));
        }
        stage.reduced = self.reduced_motion;
        if !stage.steer(cmd.get("t").unwrap_or_default(), b.at, b.ms, b.ease) {
            return Err(bad("no such route"));
        }
        Ok(())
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
    pub(crate) fn motion_plan(&mut self, cmd: &hotty::Message, name: &str) -> Result<Plan, Error> {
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
        if let Some(at) = self.cursor {
            let on_screen = match self.screen.filter(|_| self.has_parts()) {
                Some((cols, rows)) => {
                    u32::from(at.0) + u32::from(c) <= cols.into()
                        && u32::from(at.1) + u32::from(r) <= rows.into()
                }
                None => at == (0, 0),
            };
            if !on_screen || !self.menu.on_alt {
                return Err(bad("it is not on the alternate screen, or not at its home"));
            }
        }
        if self
            .surfaces
            .iter()
            .any(|(n, s)| n != name && s.placed && s.motion.is_some())
        {
            return Err(bad("another stage is placed"));
        }
        let mut plan = Plan::read(&cmd.payload, self.has_parts())?;
        if s.motion.as_ref().is_some_and(|m| plan.rev <= m.rev()) {
            return Err(bad("rev is not greater than the last"));
        }
        let id = s.doc_id();
        // One that renders on a thread of its own is out of `surfaces`: the
        // move's first frame needs its pixels, so this waits for them.
        for name in plan.held() {
            self.home(name);
        }
        if let Some(n) = plan.sources().find(|n| !self.is_source(id, n)) {
            return Err(bad(&format!("no source {n}")));
        }
        // A bad z is refused where the placement reads it.
        let z = cmd.get("z").and_then(|z| z.parse().ok()).unwrap_or(0);
        self.bind_cells(&mut plan, (c, r), z)?;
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
        stage.stops = self.zones.pad_stops;
        stage.flings = cfg!(target_os = "macos");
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
