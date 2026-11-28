//! A surface's paint in two stages, as a browser's main thread and its
//! raster thread: the surface's thread records what a frame draws (a
//! display list), and a thread of the surface's own turns it into pixels
//! while the next frame is styled and laid out.
//!
//! The list keeps rectangles as rectangles: vello_cpu fills them and clips
//! to them by fast paths that a path loses (a path clip is a layer).

use crate::Rect;
use crate::surface::Renderers;
use anyrender::{
    BoxShadowKind, Filter, Glyph, ImageRenderer, MaskMode, NonUniformRoundedRect, NormalizedCoord,
    Paint, PaintRef, PaintScene, RenderContext,
};
use kurbo::{Affine, BezPath, Shape, Stroke, Vec2};
use peniko::{BlendMode, Color, Fill, FontData, Style, StyleRef};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

/// vello_cpu's, for the shapes it flattens itself.
const TOLERANCE: f64 = 0.1;

enum Geom {
    Rect(kurbo::Rect),
    Rounded(kurbo::RoundedRect),
    Path(BezPath),
}

impl Geom {
    fn of(shape: &impl Shape) -> Geom {
        if let Some(r) = shape.as_rect() {
            Geom::Rect(r)
        } else if let Some(r) = shape.as_rounded_rect() {
            Geom::Rounded(r)
        } else {
            Geom::Path(shape.into_path(TOLERANCE))
        }
    }
}

/// Calls `$f` with the geometry as the shape it was given as.
macro_rules! with_geom {
    ($g:expr, |$s:ident| $f:expr) => {
        match $g {
            Geom::Rect($s) => $f,
            Geom::Rounded($s) => $f,
            Geom::Path($s) => $f,
        }
    };
}

enum Cmd {
    Layer {
        fill: Fill,
        blend: BlendMode,
        alpha: f32,
        transform: Affine,
        clip: Geom,
        filter: Option<Arc<Filter>>,
        backdrop: Option<Arc<Filter>>,
    },
    Clip {
        fill: Fill,
        transform: Affine,
        clip: Geom,
    },
    Mask {
        fill: Fill,
        mode: MaskMode,
        transform: Affine,
        clip: Geom,
    },
    Pop,
    Stroke {
        style: Stroke,
        transform: Affine,
        brush: Paint,
        brush_transform: Option<Affine>,
        shape: Geom,
    },
    Fill {
        fill: Fill,
        transform: Affine,
        brush: Paint,
        brush_transform: Option<Affine>,
        shape: Geom,
    },
    Glyphs {
        font: FontData,
        size: f32,
        hint: bool,
        coords: Range<usize>,
        embolden: Vec2,
        style: Style,
        brush: Paint,
        alpha: f32,
        transform: Affine,
        glyph_transform: Option<Affine>,
        glyphs: Range<usize>,
    },
    Shadow {
        transform: Affine,
        shape: NonUniformRoundedRect,
        offset: Vec2,
        spread: f64,
        std_dev: f64,
        color: Color,
        kind: BoxShadowKind,
    },
}

/// What a frame draws in one rectangle, to be drawn again elsewhere.
#[derive(Default)]
pub(crate) struct Recording {
    cmds: Vec<Cmd>,
    glyphs: Vec<Glyph>,
    coords: Vec<NormalizedCoord>,
}

fn owned(p: PaintRef<'_>) -> Paint {
    match p {
        Paint::Solid(c) => Paint::Solid(c),
        Paint::Gradient(g) => Paint::Gradient(g.clone()),
        Paint::Image(i) => Paint::Image(i.to_owned()),
        Paint::Resource(r) => Paint::Resource(r),
        // A backend's own paint can't be kept; neither Blitz nor this
        // crate paints one.
        Paint::Custom(_) => Paint::Solid(Color::TRANSPARENT),
    }
}

impl Recording {
    pub(crate) fn clear(&mut self) {
        self.cmds.clear();
        self.glyphs.clear();
        self.coords.clear();
    }

    /// Draws what was recorded into `s`.
    pub(crate) fn replay(&self, s: &mut impl PaintScene) {
        for c in &self.cmds {
            match c {
                Cmd::Layer {
                    fill,
                    blend,
                    alpha,
                    transform,
                    clip,
                    filter,
                    backdrop,
                } => with_geom!(clip, |g| s.push_layer(
                    *fill,
                    *blend,
                    *alpha,
                    *transform,
                    g,
                    filter.clone(),
                    backdrop.clone()
                )),
                Cmd::Clip {
                    fill,
                    transform,
                    clip,
                } => with_geom!(clip, |g| s.push_clip_layer(*fill, *transform, g)),
                Cmd::Mask {
                    fill,
                    mode,
                    transform,
                    clip,
                } => with_geom!(clip, |g| s.push_mask_layer(*fill, *mode, *transform, g)),
                Cmd::Pop => s.pop_layer(),
                Cmd::Stroke {
                    style,
                    transform,
                    brush,
                    brush_transform,
                    shape,
                } => with_geom!(shape, |g| s.stroke(
                    style,
                    *transform,
                    brush.as_ref(),
                    *brush_transform,
                    g
                )),
                Cmd::Fill {
                    fill,
                    transform,
                    brush,
                    brush_transform,
                    shape,
                } => with_geom!(shape, |g| s.fill(
                    *fill,
                    *transform,
                    brush.as_ref(),
                    *brush_transform,
                    g
                )),
                Cmd::Glyphs {
                    font,
                    size,
                    hint,
                    coords,
                    embolden,
                    style,
                    brush,
                    alpha,
                    transform,
                    glyph_transform,
                    glyphs,
                } => s.draw_glyphs(
                    font,
                    *size,
                    *hint,
                    &self.coords[coords.clone()],
                    *embolden,
                    style,
                    brush.as_ref(),
                    *alpha,
                    *transform,
                    *glyph_transform,
                    self.glyphs[glyphs.clone()].iter().copied(),
                ),
                Cmd::Shadow {
                    transform,
                    shape,
                    offset,
                    spread,
                    std_dev,
                    color,
                    kind,
                } => {
                    s.draw_box_shadow(*transform, shape, *offset, *spread, *std_dev, *color, *kind)
                }
            }
        }
    }
}

impl RenderContext for Recording {}

impl PaintScene for Recording {
    fn reset(&mut self) {
        self.clear()
    }

    fn push_layer(
        &mut self,
        fill: Fill,
        blend: impl Into<BlendMode>,
        alpha: f32,
        transform: Affine,
        clip: &impl Shape,
        filter: Option<Arc<Filter>>,
        backdrop_filter: Option<Arc<Filter>>,
    ) {
        self.cmds.push(Cmd::Layer {
            fill,
            blend: blend.into(),
            alpha,
            transform,
            clip: Geom::of(clip),
            filter,
            backdrop: backdrop_filter,
        });
    }

    fn push_clip_layer(&mut self, fill: Fill, transform: Affine, clip: &impl Shape) {
        self.cmds.push(Cmd::Clip {
            fill,
            transform,
            clip: Geom::of(clip),
        });
    }

    fn push_mask_layer(
        &mut self,
        fill: Fill,
        mode: MaskMode,
        transform: Affine,
        clip: &impl Shape,
    ) {
        self.cmds.push(Cmd::Mask {
            fill,
            mode,
            transform,
            clip: Geom::of(clip),
        });
    }

    fn pop_layer(&mut self) {
        self.cmds.push(Cmd::Pop);
    }

    fn stroke<'a>(
        &mut self,
        style: &Stroke,
        transform: Affine,
        brush: impl Into<PaintRef<'a>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
    ) {
        self.cmds.push(Cmd::Stroke {
            style: style.clone(),
            transform,
            brush: owned(brush.into()),
            brush_transform,
            shape: Geom::of(shape),
        });
    }

    fn fill<'a>(
        &mut self,
        style: Fill,
        transform: Affine,
        brush: impl Into<PaintRef<'a>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
    ) {
        self.cmds.push(Cmd::Fill {
            fill: style,
            transform,
            brush: owned(brush.into()),
            brush_transform,
            shape: Geom::of(shape),
        });
    }

    fn draw_glyphs<'a, 's: 'a>(
        &'s mut self,
        font: &'a FontData,
        font_size: f32,
        hint: bool,
        normalized_coords: &'a [NormalizedCoord],
        embolden: Vec2,
        style: impl Into<StyleRef<'a>>,
        brush: impl Into<PaintRef<'a>>,
        brush_alpha: f32,
        transform: Affine,
        glyph_transform: Option<Affine>,
        glyphs: impl Iterator<Item = Glyph> + Clone,
    ) {
        let g0 = self.glyphs.len();
        self.glyphs.extend(glyphs);
        let c0 = self.coords.len();
        self.coords.extend_from_slice(normalized_coords);
        self.cmds.push(Cmd::Glyphs {
            font: font.clone(),
            size: font_size,
            hint,
            coords: c0..self.coords.len(),
            embolden,
            style: style.into().to_owned(),
            brush: owned(brush.into()),
            alpha: brush_alpha,
            transform,
            glyph_transform,
            glyphs: g0..self.glyphs.len(),
        });
    }

    fn draw_box_shadow(
        &mut self,
        transform: Affine,
        box_shape: &NonUniformRoundedRect,
        offset: Vec2,
        spread: f64,
        std_dev: f64,
        color: Color,
        kind: BoxShadowKind,
    ) {
        self.cmds.push(Cmd::Shadow {
            transform,
            shape: *box_shape,
            offset,
            spread,
            std_dev,
            color,
            kind,
        });
    }
}

/// A rectangle of a frame: recorded on the surface's thread, rastered on
/// the pipe's into `buf`, `bucket` wide and high.
pub(crate) struct Tile {
    pub r: Rect,
    pub bucket: (u32, u32),
    /// Drawn by a single-threaded renderer: it holds a filter, which
    /// vello_cpu's workers don't draw.
    pub single: bool,
    pub scene: Recording,
    pub buf: Vec<u8>,
}

struct Job {
    tiles: Vec<Tile>,
}

pub(crate) struct Done {
    pub tiles: Vec<Tile>,
    pub ok: bool,
}

/// What a frame recorded is waiting for, to be copied into the frame.
pub(crate) struct Pending {
    pub w: u32,
    pub h: u32,
    pub full: bool,
    pub redeliver: bool,
    pub rects: Vec<Rect>,
    /// When its resolve started and ended, and its recording ended.
    pub times: (std::time::Instant, std::time::Instant, std::time::Instant),
}

// SAFETY: a job is plain data (paths, colours, `Arc`'d font and image
// bytes and filters), and only one thread has it at a time. What keeps it
// from being `Send` is only `Paint`'s image data, behind `Arc`s of `Send +
// Sync` blobs.
struct Sent<T>(T);
unsafe impl<T> Send for Sent<T> {}

/// A surface's raster thread, and the frame it has.
pub(crate) struct Pipe {
    tx: mpsc::Sender<Sent<Job>>,
    rx: mpsc::Receiver<Sent<Done>>,
    done: Arc<AtomicBool>,
    pub pending: Option<Pending>,
    /// Frames sent to raster.
    pub sent: u64,
    /// Recordings and buffers back from the raster thread, to use again.
    pub spare: Vec<Tile>,
    pub ink: crate::paint::Ink,
}

impl Pipe {
    /// A raster thread that calls `wake` after each frame.
    pub(crate) fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Pipe {
        let (tx, jobs) = mpsc::channel::<Sent<Job>>();
        let (back, rx) = mpsc::channel();
        let done = Arc::new(AtomicBool::new(false));
        let flag = done.clone();
        std::thread::Builder::new()
            .name("hotty-raster".into())
            .spawn(move || {
                let mut renderers = Renderers::default();
                while let Ok(job) = jobs.recv() {
                    let mut job = job.0;
                    let t0 = crate::trace::now();
                    let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        for t in &mut job.tiles {
                            t.buf.clear();
                            t.buf.resize((t.bucket.0 * t.bucket.1 * 4) as usize, 0);
                            let (renderer, _) = renderers.get(t.bucket, t.single);
                            renderer.reset();
                            let scene = &t.scene;
                            renderer.render(|s| scene.replay(s), &mut t.buf);
                        }
                    }))
                    .is_ok();
                    if !ok {
                        crate::unwound(&mut renderers);
                    }
                    if crate::trace::on() {
                        let px: u64 = job.tiles.iter().map(|t| t.r.w as u64 * t.r.h as u64).sum();
                        let (w, h) = job.tiles.iter().fold((0, 0), |(w, h), t| {
                            (w.max(t.r.x + t.r.w), h.max(t.r.y + t.r.h))
                        });
                        crate::trace::span(
                            "blitz.paint",
                            t0,
                            &[
                                ("rects", crate::trace::Arg::U(job.tiles.len() as u64)),
                                ("px", crate::trace::Arg::U(px)),
                                ("w", crate::trace::Arg::U(w as u64)),
                                ("h", crate::trace::Arg::U(h as u64)),
                                ("moved", crate::trace::Arg::U(0)),
                                ("piped", crate::trace::Arg::U(1)),
                            ],
                        );
                    }
                    if back
                        .send(Sent(Done {
                            tiles: job.tiles,
                            ok,
                        }))
                        .is_err()
                    {
                        break;
                    }
                    flag.store(true, Ordering::Release);
                    crate::trace::flush();
                    wake();
                }
            })
            .expect("a raster thread");
        Pipe {
            tx,
            rx,
            done,
            pending: None,
            sent: 0,
            spare: Vec::new(),
            ink: crate::paint::Ink::default(),
        }
    }

    /// A tile to record into, from those back if there are.
    pub(crate) fn tile(&mut self, r: Rect, bucket: (u32, u32)) -> Tile {
        match self.spare.pop() {
            Some(mut t) => {
                t.r = r;
                t.bucket = bucket;
                t.single = false;
                t.scene.clear();
                t
            }
            None => Tile {
                r,
                bucket,
                single: false,
                scene: Recording::default(),
                buf: Vec::new(),
            },
        }
    }

    /// Rasters `tiles` on the pipe's thread; false if it is gone.
    pub(crate) fn send(&mut self, tiles: Vec<Tile>, pending: Pending) -> bool {
        self.done.store(false, Ordering::Release);
        if self.tx.send(Sent(Job { tiles })).is_err() {
            return false;
        }
        self.pending = Some(pending);
        self.sent += 1;
        true
    }

    /// Whether the frame pending has been rastered.
    pub(crate) fn done(&self) -> bool {
        self.pending.is_some() && self.done.load(Ordering::Acquire)
    }

    /// Waits for the frame pending: None if there is none, or the raster
    /// thread is gone.
    pub(crate) fn wait(&mut self) -> Option<(Pending, Done)> {
        let p = self.pending.take()?;
        let d = self.rx.recv().ok()?.0;
        Some((p, d))
    }
}
