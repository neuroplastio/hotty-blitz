//! Back a translating stacking context with three independent rasters.

use anyrender::ImageRenderer;
use blitz_dom::{BaseDocument, CopyStyleGetters as _, NodeId};
use kurbo::{Affine, Rect as KRect};
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};

use crate::Rect;
use crate::paint::Inked;
use crate::rec::{Partition, Recording, Run, copy_rect};
use crate::surface::{Frame, Renderers};
use crate::trace;

const TILE: u32 = 64;
/// Bound the extra RGBA backing held for one promoted surface.
const MAX_BACKING_BYTES: u64 = 128 << 20;
/// Bound the workers that can outlive a scene during rapid replacement.
/// Not in tests: they run at once, and each that holds a raster at its
/// gate keeps a worker. One that got none would paint at the gate itself.
const MAX_WORKERS: usize = if cfg!(test) { usize::MAX } else { 4 };
static WORKERS: AtomicUsize = AtomicUsize::new(0);

pub(super) struct Backing {
    pub(super) below: Frame,
    pub(super) moving: Frame,
    pub(super) above: Frame,
    /// The moving run's fixed clip in surface device pixels.
    pub(super) clip: Rect,
    /// Where the moving backing's first pixel lies at the recorded pose.
    pub(super) origin: (i32, i32),
    /// The sampleable region, including when the moving run has no ink yet.
    pub(super) moving_size: (u32, u32),
    viewport_size: (u32, u32),
    commands: Partition,
}

pub(super) fn viewport((w, h): (u32, u32)) -> KRect {
    KRect::new(0.0, 0.0, f64::from(w), f64::from(h))
}

pub(super) fn record(
    doc: &BaseDocument,
    renderers: &mut Renderers,
    mover: NodeId,
    scale: f64,
    size: (u32, u32),
    margin: u32,
) -> Option<Partition> {
    let mut recording = Recording::for_partition();
    let mut scene = Inked::new(&mut recording, renderers.ink());
    let moving = blitz_paint::paint_scene_partition(
        &mut scene,
        doc,
        scale,
        size,
        mover,
        margin,
        blitz_paint::PaintPartitionHooks {
            command_count: |s| s.inner.command_count(),
            paint_node: Some(|s, node| s.inner.set_paint_node(node)),
        },
    );
    let Some(moving) = moving else {
        return paint_decline("traversal", mover, size);
    };
    recording.into_partition(moving, viewport(size), |id| {
        doc.get_node(id)
            .and_then(|n| n.primary_styles())
            .is_some_and(|s| {
                s.clone_pointer_events() == style::computed_values::pointer_events::T::None
            })
    })
}

fn paint_decline<T>(reason: &str, mover: NodeId, (w, h): (u32, u32)) -> Option<T> {
    if trace::on() {
        trace::instant(
            "blitz.feedback.paint_decline",
            &[
                ("reason", trace::Arg::S(reason)),
                ("node", trace::Arg::S(&mover.to_string())),
                ("w", trace::Arg::U(w.into())),
                ("h", trace::Arg::U(h.into())),
            ],
        );
    }
    None
}

fn dimensions(view: KRect) -> (u32, u32) {
    (view.width() as u32, view.height() as u32)
}

fn origin(view: KRect) -> (i32, i32) {
    (view.x0 as i32, view.y0 as i32)
}

fn empty_frame((width, height): (u32, u32)) -> Frame {
    Frame {
        width,
        height,
        rgba: vec![0; width as usize * height as usize * 4],
        generation: 1,
        timings: Default::default(),
    }
}

fn raster_run(
    renderers: &mut Renderers,
    commands: &Partition,
    run: Run,
    view: KRect,
    filtered: bool,
    frame: &mut Frame,
) {
    let (renderer, _) = renderers.get(dimensions(view), filtered);
    renderer.reset();
    let shift = Affine::translate((-view.x0, -view.y0));
    renderer.render(
        |scene| commands.replay(run, scene, view, shift),
        &mut frame.rgba,
    );
}

pub(super) fn block(rs: &mut Renderers, p: &Partition, r: KRect) -> Frame {
    let size = (r.width().round() as u32, r.height().round() as u32);
    let mut frame = empty_frame(size);
    let (renderer, _) = rs.get(size, false);
    renderer.reset();
    let shift = Affine::scale_non_uniform(
        f64::from(size.0) / r.width(),
        f64::from(size.1) / r.height(),
    ) * Affine::translate((-r.x0, -r.y0));
    renderer.render(
        |scene| p.replay(Run::Below, scene, r, shift),
        &mut frame.rgba,
    );
    frame
}

pub(super) fn backing_frame(
    renderers: &mut Renderers,
    commands: &Partition,
    run: Run,
    view: KRect,
) -> Frame {
    if !commands.has_ink(run, view) {
        return empty_frame((0, 0));
    }
    let mut frame = empty_frame(dimensions(view));
    raster_run(
        renderers,
        commands,
        run,
        view,
        commands.filtered(run),
        &mut frame,
    );
    frame
}

pub(super) fn raster(
    doc: &BaseDocument,
    renderers: &mut Renderers,
    mover: NodeId,
    scale: f64,
    size: (u32, u32),
    margin: u32,
) -> Option<Backing> {
    let w = size.0.checked_add(margin.checked_mul(2)?)?;
    let h = size.1.checked_add(margin.checked_mul(2)?)?;
    // Vello's raster dimensions are u16.
    if w > u16::MAX.into() || h > u16::MAX.into() {
        return paint_decline("raster-size", mover, size);
    }
    let commands = record(doc, renderers, mover, scale, size, margin)?;
    let view = viewport(size);
    let moving_view = commands.clip.inflate(f64::from(margin), f64::from(margin));
    let pixels = |(w, h): (u32, u32)| u64::from(w) * u64::from(h);
    if (2 * pixels(size) + pixels(dimensions(moving_view))) * 4 > MAX_BACKING_BYTES {
        return paint_decline("backing-budget", mover, size);
    }
    // The paint at the edge of a filtered moving backing can depend on
    // source samples past that edge, including when those samples are
    // outside the presenter sampling footprint.
    if commands.filtered(Run::Moving) {
        return paint_decline("moving-filter", mover, size);
    }
    let fixed = commands.clip;
    let clip = Rect {
        x: fixed.x0 as u32,
        y: fixed.y0 as u32,
        w: fixed.width() as u32,
        h: fixed.height() as u32,
    };
    Some(Backing {
        below: backing_frame(renderers, &commands, Run::Below, view),
        moving: backing_frame(renderers, &commands, Run::Moving, moving_view),
        above: backing_frame(renderers, &commands, Run::Above, view),
        clip,
        origin: origin(moving_view),
        moving_size: dimensions(moving_view),
        viewport_size: size,
        commands,
    })
}

/// Damage is local to each texture. An empty list marks a whole run
/// replacement, and an absent list leaves that run intact.
pub(super) type RunDamage = [Option<Vec<Rect>>; 3];

/// The damage of two applications in a row, as one publication.
pub(super) fn join(first: RunDamage, then: RunDamage) -> RunDamage {
    let mut first = first.into_iter();
    then.map(|then| match (first.next().flatten(), then) {
        (None, run) | (run, None) => run,
        // An empty list is the whole run.
        (Some(a), Some(b)) if a.is_empty() || b.is_empty() => Some(Vec::new()),
        (Some(mut a), Some(b)) => {
            a.extend(b);
            Some(a)
        }
    })
}

const RUNS: [Run; 3] = [Run::Below, Run::Moving, Run::Above];

enum Work {
    Whole,
    Tiles(Vec<Rect>),
}

pub(super) struct Plan {
    commands: Partition,
    views: [KRect; 3],
    work: [Option<Work>; 3],
    pub(super) inert_above: bool,
    #[cfg(test)]
    pub(super) gate: Option<RasterGate>,
}

/// The longest that a raster waits at a test's gate: a test that never
/// lets it go fails, and doesn't wait for ever.
#[cfg(test)]
const GATE_MAX: std::time::Duration = std::time::Duration::from_secs(20);

#[cfg(test)]
thread_local! {
    /// The scenes of this thread's host get no worker, as at the bound.
    static NO_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// While it lives, the scenes of this thread's host get no worker.
#[cfg(test)]
pub(super) struct NoWorker;

#[cfg(test)]
impl NoWorker {
    pub(super) fn new() -> Self {
        NO_WORKER.set(true);
        Self
    }
}

#[cfg(test)]
impl Drop for NoWorker {
    fn drop(&mut self) {
        NO_WORKER.set(false);
    }
}

#[cfg(test)]
pub(super) struct RasterGate {
    pub(super) started: mpsc::Sender<()>,
    pub(super) resume: mpsc::Receiver<()>,
    pub(super) finished: mpsc::Sender<()>,
}

enum Pixels {
    Whole(Frame),
    Tiles(Vec<(Rect, Frame)>),
}

pub(super) struct Rendered {
    commands: Partition,
    pixels: [Option<Pixels>; 3],
}

fn tile_view(tile: Rect, view: KRect) -> KRect {
    KRect::from_origin_size(
        (view.x0 + f64::from(tile.x), view.y0 + f64::from(tile.y)),
        (f64::from(tile.w), f64::from(tile.h)),
    )
}

fn tiles(view: KRect, changed: impl Fn(KRect) -> bool) -> Vec<Rect> {
    let (w, h) = dimensions(view);
    let mut damage = Vec::new();
    for y in (0..h).step_by(TILE as usize) {
        for x in (0..w).step_by(TILE as usize) {
            let tile = Rect {
                x,
                y,
                w: TILE.min(w - x),
                h: TILE.min(h - y),
            };
            if changed(tile_view(tile, view)) {
                damage.push(tile);
            }
        }
    }
    damage
}

/// Merge adjacent tiles into horizontal spans, then extend spans whose
/// columns match on consecutive rows. The covered pixels stay identical.
fn join_tiles(tiles: Vec<Rect>) -> Vec<Rect> {
    let mut spans: Vec<Rect> = Vec::new();
    for tile in tiles {
        if let Some(row) = spans.last_mut()
            && row.y == tile.y
            && row.x + row.w == tile.x
        {
            row.w += tile.w;
        } else {
            spans.push(tile);
        }
    }
    let mut last = HashMap::new();
    let mut joined: Vec<Rect> = Vec::new();
    for span in spans {
        let index = last.entry((span.x, span.w)).or_insert(joined.len());
        if let Some(rect) = joined.get_mut(*index)
            && rect.y + rect.h == span.y
        {
            rect.h += span.h;
        } else {
            *index = joined.len();
            joined.push(span);
        }
    }
    joined
}

impl Backing {
    /// Record the resolved document at the original pose and identify the
    /// old and new ink of runs eligible for an in-place update.
    pub(super) fn plan(
        &self,
        doc: &BaseDocument,
        renderers: &mut Renderers,
        mover: NodeId,
        scale: f64,
        size: (u32, u32),
        margin: u32,
    ) -> Option<Plan> {
        if self.viewport_size != size {
            return None;
        }
        let next = record(doc, renderers, mover, scale, size, margin)?;
        let moving_view = next.clip.inflate(f64::from(margin), f64::from(margin));
        if origin(moving_view) != self.origin
            || dimensions(moving_view) != self.moving_size
            || !self.commands.same_fixed_clip(&next)
            || self.commands.has_crossing(&next)
            || !self.commands.same_run(&next, Run::Below)
        {
            return None;
        }

        let views = [viewport(size), moving_view, viewport(size)];
        let old_frames = [&self.below, &self.moving, &self.above];
        let mut work = [None, None, None];
        let mut inert_above = false;
        for i in [1, 2] {
            let run = RUNS[i];
            let changes = self.commands.changes(&next, run);
            if changes.0.is_empty() && changes.1.is_empty() {
                continue;
            }
            // Filters can sample across tile boundaries.
            if self.commands.filtered(run) || next.filtered(run) {
                return None;
            }
            if run == Run::Above {
                inert_above = self.commands.inert_changes(&next, &changes);
            }
            let has_ink = next.has_ink(run, views[i]);
            if has_ink == old_frames[i].rgba.is_empty() {
                work[i] = Some(Work::Whole);
                continue;
            }
            if !has_ink {
                continue;
            }
            let damage = if run == Run::Moving {
                tiles(views[i], |view| {
                    self.commands.tile_changed(&next, &changes, view)
                })
            } else {
                let a = self.commands.stationary_change_bounds(changes.0);
                let b = next.stationary_change_bounds(changes.1);
                tiles(views[i], |view| {
                    a.iter().chain(&b).any(|ink| ink.overlaps(view))
                })
            };
            if !damage.is_empty() {
                work[i] = Some(Work::Tiles(damage));
            }
        }
        Some(Plan {
            commands: next,
            views,
            inert_above: inert_above && work[1].is_none() && work[2].is_some(),
            work,
            #[cfg(test)]
            gate: None,
        })
    }

    pub(super) fn apply(&mut self, rendered: Rendered) -> RunDamage {
        let mut damage: RunDamage = Default::default();
        for (i, (frame, patch)) in [&mut self.below, &mut self.moving, &mut self.above]
            .into_iter()
            .zip(rendered.pixels)
            .enumerate()
        {
            let Some(patch) = patch else { continue };
            let generation = frame.generation + 1;
            damage[i] = Some(match patch {
                Pixels::Whole(next) => {
                    *frame = next;
                    Vec::new()
                }
                Pixels::Tiles(tiles) => tiles
                    .into_iter()
                    .map(|(tile, pixels)| {
                        copy_rect(
                            &pixels.rgba,
                            pixels.width,
                            pixels.full(),
                            &mut frame.rgba,
                            frame.width,
                            (tile.x, tile.y),
                        );
                        tile
                    })
                    .collect(),
            });
            frame.generation = generation;
        }
        self.commands = rendered.commands;
        damage
    }
}

impl Plan {
    pub(super) fn raster(self, renderers: &mut Renderers) -> Rendered {
        #[cfg(test)]
        let finished = self.gate.map(|gate| {
            let _ = gate.started.send(());
            let _ = gate.resume.recv_timeout(GATE_MAX);
            gate.finished
        });
        let mut pixels = [None, None, None];
        for (i, work) in self.work.into_iter().enumerate() {
            let Some(work) = work else { continue };
            let (run, view) = (RUNS[i], self.views[i]);
            pixels[i] = Some(match work {
                Work::Whole => Pixels::Whole(backing_frame(renderers, &self.commands, run, view)),
                Work::Tiles(tiles) => {
                    // Above replays every isolated stationary group for each
                    // window. Merge adjacent damage before that work.
                    let tiles = if run == Run::Above {
                        join_tiles(tiles)
                    } else {
                        tiles
                    };
                    let rendered = tiles
                        .into_iter()
                        .map(|tile| {
                            let mut pixels = empty_frame((tile.w, tile.h));
                            raster_run(
                                renderers,
                                &self.commands,
                                run,
                                tile_view(tile, view),
                                false,
                                &mut pixels,
                            );
                            (tile, pixels)
                        })
                        .collect();
                    Pixels::Tiles(rendered)
                }
            });
        }
        #[cfg(test)]
        if let Some(finished) = finished {
            let _ = finished.send(());
        }
        Rendered {
            commands: self.commands,
            pixels,
        }
    }
}

struct Job {
    revision: u64,
    plan: Plan,
}

pub(super) struct Done {
    pub(super) revision: u64,
    pub(super) result: Option<Rendered>,
}

// SAFETY: As with the ordinary raster pipe in rec.rs, the recording and
// its pixels have one owner. Commands hold owned shapes and shared font
// and image bytes. Neither a DOM nor a renderer crosses the channel.
unsafe impl Send for Job {}
unsafe impl Send for Done {}

pub(super) struct Worker {
    jobs: mpsc::Sender<Job>,
    results: mpsc::Receiver<Done>,
    ready: Arc<AtomicBool>,
    pub(super) pending: Option<u64>,
}

struct WorkerSlot;

impl WorkerSlot {
    fn acquire() -> Option<Self> {
        #[cfg(test)]
        if NO_WORKER.get() {
            return None;
        }
        WORKERS
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < MAX_WORKERS).then_some(n + 1)
            })
            .ok()?;
        Some(Self)
    }
}

impl Drop for WorkerSlot {
    fn drop(&mut self) {
        WORKERS.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Worker {
    pub(super) fn new(store: Arc<crate::net::Store>) -> Option<Self> {
        let slot = WorkerSlot::acquire()?;
        let (jobs, input) = mpsc::channel::<Job>();
        let (output, results) = mpsc::channel();
        let ready = Arc::new(AtomicBool::new(false));
        let finished = ready.clone();
        std::thread::Builder::new()
            .name("hotty-feedback-raster".into())
            .spawn(move || {
                let _slot = slot;
                let mut renderers = Renderers::default();
                while let Ok(job) = input.recv() {
                    let t0 = trace::now();
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        job.plan.raster(&mut renderers)
                    }))
                    .ok();
                    if result.is_none() {
                        crate::unwound(&mut renderers);
                    }
                    trace::span("blitz.feedback.run_raster", t0, &[]);
                    if output
                        .send(Done {
                            revision: job.revision,
                            result,
                        })
                        .is_err()
                    {
                        break;
                    }
                    finished.store(true, Ordering::Release);
                    trace::flush();
                    store.wake();
                }
            })
            .ok()?;
        Some(Self {
            jobs,
            results,
            ready,
            pending: None,
        })
    }

    pub(super) fn submit(&mut self, revision: u64, plan: Plan) -> Result<(), Box<Plan>> {
        debug_assert!(self.pending.is_none());
        self.jobs
            .send(Job { revision, plan })
            .map_err(|e| Box::new(e.0.plan))?;
        self.pending = Some(revision);
        Ok(())
    }

    pub(super) fn done(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub(super) fn take(&mut self) -> Option<Done> {
        if !self.ready.swap(false, Ordering::AcqRel) {
            return None;
        }
        self.pending = None;
        self.results.try_recv().ok()
    }
}
