//! Back a translating stacking context with three independent rasters.

use anyrender::ImageRenderer;
use blitz_dom::{BaseDocument, NodeId};
use kurbo::{Affine, Rect as KRect};

use crate::Rect;
use crate::paint::Inked;
use crate::rec::{Partition, Recording, Run, copy_rect};
use crate::surface::{Frame, Renderers};
use crate::trace;

const TILE: u32 = 64;
/// Bound the extra RGBA backing held for one promoted surface.
const MAX_BACKING_BYTES: u64 = 128 << 20;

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

fn viewport((w, h): (u32, u32)) -> KRect {
    KRect::new(0.0, 0.0, f64::from(w), f64::from(h))
}

fn record(
    doc: &BaseDocument,
    renderers: &mut Renderers,
    mover: NodeId,
    scale: f64,
    size: (u32, u32),
    margin: u32,
) -> Option<Partition> {
    let trace_paint = trace::on();
    let mut recording = Recording::for_partition(trace_paint);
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
            paint_node: if trace_paint {
                Some(|s, node| s.inner.set_paint_node(node))
            } else {
                None
            },
        },
    );
    let Some(moving) = moving else {
        return paint_decline("traversal", mover, size);
    };
    recording.into_partition(moving, viewport(size))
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

fn backing_frame(renderers: &mut Renderers, commands: &Partition, run: Run, view: KRect) -> Frame {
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

impl Backing {
    /// Record the resolved document at the backing's original pose. If the
    /// fixed runs still match, update only tiles whose paint commands changed.
    /// Returned damage is in moving texture coordinates, including overscan.
    pub(super) fn repaint(
        &mut self,
        doc: &BaseDocument,
        renderers: &mut Renderers,
        mover: NodeId,
        scale: f64,
        size: (u32, u32),
        margin: u32,
    ) -> Option<Vec<Rect>> {
        if self.viewport_size != size {
            return None;
        }
        let next = record(doc, renderers, mover, scale, size, margin)?;
        let moving_view = next.clip.inflate(f64::from(margin), f64::from(margin));
        if origin(moving_view) != self.origin
            || dimensions(moving_view) != self.moving_size
            || !self.commands.same_stationary(&next)
        {
            return None;
        }

        let changes = self.commands.moving_changes(&next);
        if changes.0.is_empty() && changes.1.is_empty() {
            return Some(Vec::new());
        }
        // Filters can sample across tile boundaries.
        if self.commands.filtered(Run::Moving) || next.filtered(Run::Moving) {
            return None;
        }
        let has_ink = next.has_ink(Run::Moving, moving_view);
        let (w, h) = self.moving_size;
        let tile_view = |tile: Rect| {
            KRect::from_origin_size(
                (
                    moving_view.x0 + f64::from(tile.x),
                    moving_view.y0 + f64::from(tile.y),
                ),
                (f64::from(tile.w), f64::from(tile.h)),
            )
        };
        let mut damage = Vec::new();
        for y in (0..h).step_by(TILE as usize) {
            for x in (0..w).step_by(TILE as usize) {
                let tile = Rect {
                    x,
                    y,
                    w: TILE.min(w - x),
                    h: TILE.min(h - y),
                };
                if self.commands.tile_changed(&next, &changes, tile_view(tile)) {
                    damage.push(tile);
                }
            }
        }

        if damage.is_empty() {
            self.commands = next;
            return Some(damage);
        }
        let generation = self.moving.generation + 1;
        if !has_ink {
            self.moving = empty_frame((0, 0));
        } else {
            if self.moving.rgba.is_empty() {
                self.moving = empty_frame(self.moving_size);
            }
            let mut frame = empty_frame((0, 0));
            for &tile in &damage {
                frame.width = tile.w;
                frame.height = tile.h;
                frame.rgba.resize(tile.w as usize * tile.h as usize * 4, 0);
                frame.rgba.fill(0);
                raster_run(
                    renderers,
                    &next,
                    Run::Moving,
                    tile_view(tile),
                    false,
                    &mut frame,
                );
                copy_rect(
                    &frame.rgba,
                    frame.width,
                    frame.full(),
                    &mut self.moving.rgba,
                    w,
                    (tile.x, tile.y),
                );
            }
        }
        self.moving.generation = generation;
        self.commands = next;
        Some(damage)
    }
}
