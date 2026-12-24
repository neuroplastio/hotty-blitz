//! A surface's paint in two stages, as a browser's main thread and its
//! raster thread: the surface's thread records what a frame draws (a
//! display list), and a thread of the surface's own turns it into pixels
//! while the next frame is styled and laid out.
//!
//! The list keeps rectangles as rectangles: vello_cpu fills them and clips
//! to them by fast paths that a path loses (a path clip is a layer).

use crate::Rect;
use crate::surface::Renderers;
use crate::trace;
use anyrender::{
    BoxShadowKind, Filter, Glyph, ImageRenderer, MaskMode, NonUniformRoundedRect, NormalizedCoord,
    Paint, PaintRef, PaintScene, RenderContext,
};
use blitz_dom::NodeId;
use kurbo::{Affine, BezPath, PathEl, Shape, Stroke, Vec2};
use peniko::{BlendMode, Color, Fill, FontData, Style, StyleRef};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

/// vello_cpu's, for the shapes it flattens itself.
const TOLERANCE: f64 = 0.1;

#[derive(PartialEq)]
enum Geom {
    Rect(kurbo::Rect),
    Rounded(kurbo::RoundedRect),
    Path(BezPath),
}

impl Geom {
    fn bbox(&self) -> kurbo::Rect {
        match self {
            Geom::Rect(r) => *r,
            Geom::Rounded(r) => r.rect(),
            Geom::Path(p) => p.bounding_box(),
        }
    }

    fn of(shape: &impl Shape) -> Geom {
        if let Some(r) = shape.as_rect() {
            Geom::Rect(r)
        } else if let Some(r) = shape.as_rounded_rect() {
            Geom::Rounded(r)
        } else {
            Geom::Path(shape.into_path(TOLERANCE))
        }
    }

    fn rect(&self) -> Option<kurbo::Rect> {
        match self {
            Self::Rect(rect) => Some(*rect),
            Self::Rounded(_) => None,
            Self::Path(path) => {
                let [
                    PathEl::MoveTo(a),
                    PathEl::LineTo(b),
                    PathEl::LineTo(c),
                    PathEl::LineTo(d),
                    tail @ ..,
                ] = path.elements()
                else {
                    return None;
                };
                // Blitz's overflow clip can be an implicitly closed polygon.
                if !matches!(tail, [] | [PathEl::ClosePath]) {
                    return None;
                }
                let horizontal = a.y == b.y && b.x == c.x && c.y == d.y && d.x == a.x;
                let vertical = a.x == b.x && b.y == c.y && c.x == d.x && d.y == a.y;
                (horizontal || vertical).then(|| kurbo::Rect::from_points(*a, *c))
            }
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

#[derive(PartialEq)]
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
    Glyphs(GlyphPaint, Range<usize>, Range<usize>),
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

#[derive(PartialEq)]
struct GlyphPaint {
    font: FontData,
    size: f32,
    hint: bool,
    embolden: Vec2,
    style: Style,
    brush: Paint,
    alpha: f32,
    transform: Affine,
    glyph_transform: Option<Affine>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Run {
    Below,
    Moving,
    Above,
}

/// One contiguous stacking context and the fixed clips that enclose it.
pub(crate) struct Partition {
    recording: Recording,
    moving: Range<usize>,
    fixed_clips: Vec<usize>,
    pub(crate) clip: kurbo::Rect,
    owners: HashMap<NodeId, u8>,
    inert: HashSet<NodeId>,
}

/// What a frame draws in one rectangle, to be drawn again elsewhere.
#[derive(Default)]
pub(crate) struct Recording {
    cmds: Vec<Cmd>,
    /// Where each command can draw, in the recording's pixels: a layer's
    /// clip, a draw's shape grown by what paints past it (a stroke's
    /// width, a shadow's blur, a glyph's extent). What a culled replay
    /// (`replay_in`) tests against its view.
    bounds: Vec<kurbo::Rect>,
    /// For a layer, the index past its `Pop`: where a replay goes on when
    /// the layer's clip misses its view.
    ends: Vec<usize>,
    /// Layers not yet popped.
    open: Vec<usize>,
    glyphs: Vec<Glyph>,
    coords: Vec<NormalizedCoord>,
    /// Optional attribution when tracing a promotion decision.
    command_owners: Option<Vec<Option<NodeId>>>,
    owner: Option<NodeId>,
}

/// Whether two rectangles share any area.
fn overlaps(a: kurbo::Rect, b: kurbo::Rect) -> bool {
    a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1
}

/// `r` grown by `pad` on every side, then through `t`, then by a pixel of
/// anti-aliasing.
fn reach(t: Affine, r: kurbo::Rect, pad: f64) -> kurbo::Rect {
    t.transform_rect_bbox(r.inflate(pad, pad)).inflate(1.0, 1.0)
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
    pub(crate) fn for_partition() -> Self {
        Self {
            command_owners: Some(Vec::new()),
            ..Self::default()
        }
    }

    pub(crate) fn set_paint_node(&mut self, node: Option<NodeId>) {
        self.owner = node;
    }

    fn decline_partition(
        &self,
        reason: &str,
        at: Option<usize>,
        clip: kurbo::Rect,
    ) -> Option<Partition> {
        if trace::on() {
            let node = at
                .and_then(|i| self.command_owners.as_ref()?.get(i).copied().flatten())
                .map_or_else(|| "-".to_owned(), |id| id.to_string());
            let command = match at.and_then(|i| self.cmds.get(i)) {
                Some(Cmd::Layer { .. }) => "layer",
                Some(Cmd::Clip { .. }) => "clip",
                Some(Cmd::Mask { .. }) => "mask",
                Some(Cmd::Pop) => "pop",
                Some(Cmd::Stroke { .. }) => "stroke",
                Some(Cmd::Fill { .. }) => "fill",
                Some(Cmd::Glyphs(..)) => "glyphs",
                Some(Cmd::Shadow { .. }) => "shadow",
                None => "-",
            };
            trace::instant(
                "blitz.feedback.partition_decline",
                &[
                    ("reason", trace::Arg::S(reason)),
                    ("node", trace::Arg::S(&node)),
                    ("command", trace::Arg::S(command)),
                    ("clip", trace::Arg::S(&format!("{clip:?}"))),
                    ("index", trace::Arg::U(at.unwrap_or(0) as u64)),
                ],
            );
        }
        None
    }

    pub(crate) fn command_count(&self) -> usize {
        self.cmds.len()
    }

    pub(crate) fn into_partition(
        self,
        moving: Range<usize>,
        viewport: kurbo::Rect,
        inert_node: impl Fn(NodeId) -> bool,
    ) -> Option<Partition> {
        if !self.open.is_empty() || moving.end > self.cmds.len() {
            return self.decline_partition("unbalanced", self.open.first().copied(), viewport);
        }
        let mut clip = viewport;
        let mut fixed_clips = Vec::new();
        let mut isolated_until = 0;
        for (i, cmd) in self.cmds.iter().enumerate() {
            if !self.bounds[i].is_finite() {
                return self.decline_partition("nonfinite-bounds", Some(i), self.bounds[i]);
            }
            let end = self.ends[i];
            if i < moving.start && end > moving.start {
                // Only hard rectangular clips can cross the partition.
                // Replaying an opacity/filter group or an antialiased clip
                // independently in two runs would change the composite.
                let Cmd::Clip {
                    transform,
                    clip: shape,
                    ..
                } = cmd
                else {
                    return self.decline_partition("shared-effect", Some(i), clip);
                };
                let [_, b, c, _, _, _] = transform.as_coeffs();
                if end <= moving.end || b != 0.0 || c != 0.0 {
                    return self.decline_partition("transformed-clip", Some(i), clip);
                }
                let Some(rect) = shape.rect() else {
                    return self.decline_partition(
                        "nonrectangular-clip",
                        Some(i),
                        transform.transform_rect_bbox(shape.bbox()),
                    );
                };
                let fixed = transform.transform_rect_bbox(rect);
                if !fixed.is_finite() {
                    return self.decline_partition("nonfinite-clip", Some(i), fixed);
                }
                clip = clip.intersect(fixed);
                fixed_clips.push(i);
            }
            if let Cmd::Layer {
                blend, backdrop, ..
            } = cmd
            {
                if backdrop.is_some() {
                    return self.decline_partition("backdrop-filter", Some(i), self.bounds[i]);
                }
                if blend.is_destructive() && (i >= isolated_until || moving.contains(&i)) {
                    return self.decline_partition("destructive-blend", Some(i), self.bounds[i]);
                }
                if *blend != BlendMode::default() && i >= isolated_until {
                    return self.decline_partition("backdrop-blend", Some(i), self.bounds[i]);
                }
                // An explicit normal layer has a private destination, even
                // at full opacity. SVG emits one around every masked group.
                // An ancestor layer crossing the fence has already declined.
                if *blend == BlendMode::default() {
                    isolated_until = isolated_until.max(end);
                }
            }
            if matches!(cmd, Cmd::Mask { .. }) && (i >= isolated_until || moving.contains(&i)) {
                return self.decline_partition("mask", Some(i), self.bounds[i]);
            }
        }
        let edges = [clip.x0, clip.y0, clip.x1, clip.y1];
        if edges.iter().any(|v| (v - v.round()).abs() >= 1e-5) {
            return self.decline_partition("fractional-clip", fixed_clips.last().copied(), clip);
        }
        let [x0, y0, x1, y1] = edges.map(f64::round);
        let clip = kurbo::Rect::new(x0, y0, x1, y1);
        if clip.is_zero_area() {
            return self.decline_partition("empty-clip", fixed_clips.last().copied(), clip);
        }
        let mut owners = HashMap::new();
        let mut inert = HashSet::new();
        const ABOVE: u8 = 4;
        for (i, owner) in self.command_owners.iter().flatten().enumerate() {
            if let Some(node) = owner {
                let bit = if i < moving.start {
                    1
                } else if i < moving.end {
                    2
                } else {
                    ABOVE
                };
                let runs = owners.entry(*node).or_insert(0);
                if bit == ABOVE && *runs & ABOVE == 0 && inert_node(*node) {
                    inert.insert(*node);
                }
                *runs |= bit;
            }
        }
        Some(Partition {
            recording: self,
            moving,
            fixed_clips,
            clip,
            owners,
            inert,
        })
    }

    pub(crate) fn clear(&mut self) {
        self.cmds.clear();
        self.bounds.clear();
        self.ends.clear();
        self.open.clear();
        self.glyphs.clear();
        self.coords.clear();
        if let Some(owners) = &mut self.command_owners {
            owners.clear();
        }
    }

    fn push(&mut self, cmd: Cmd, bound: kurbo::Rect) {
        let layer = matches!(cmd, Cmd::Layer { .. } | Cmd::Clip { .. } | Cmd::Mask { .. });
        let pop = matches!(cmd, Cmd::Pop);
        let at = self.cmds.len();
        self.cmds.push(cmd);
        if let Some(owners) = &mut self.command_owners {
            owners.push(self.owner);
        }
        self.bounds.push(bound);
        self.ends.push(0);
        if layer {
            self.open.push(at);
        } else if pop && let Some(start) = self.open.pop() {
            self.ends[start] = at + 1;
            self.bounds[at] = self.bounds[start];
        }
    }

    /// Whether a layer with a filter shows in `view`: such a layer is drawn
    /// by a renderer of one thread, since vello_cpu's workers don't draw
    /// filters.
    pub(crate) fn filtered_in(&self, view: kurbo::Rect) -> bool {
        self.cmds.iter().zip(&self.bounds).any(|(c, b)| {
            matches!(c, Cmd::Layer { filter, backdrop, .. } if filter.is_some() || backdrop.is_some())
                && overlaps(*b, view)
        })
    }

    /// Draws what was recorded into `s`.
    pub(crate) fn replay(&self, s: &mut impl PaintScene) {
        let all = kurbo::Rect::new(
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::INFINITY,
        );
        self.replay_in(s, all, Affine::IDENTITY);
    }

    /// Draws into `s` what was recorded that shows in `view` (the
    /// recording's pixels), moved by `shift`. A layer whose clip misses
    /// `view` is left out whole; inside a layer with a filter, which may
    /// move what it holds, nothing is left out.
    pub(crate) fn replay_in(&self, s: &mut impl PaintScene, view: kurbo::Rect, shift: Affine) {
        self.replay_where(s, |b| overlaps(b, view), shift)
    }

    /// Draws into `s` what was recorded that shows in any of `views`.
    pub(crate) fn replay_any(&self, s: &mut impl PaintScene, views: &[kurbo::Rect], shift: Affine) {
        self.replay_where(s, |b| views.iter().any(|v| overlaps(b, *v)), shift)
    }

    fn replay_where(
        &self,
        s: &mut impl PaintScene,
        shows_in: impl Fn(kurbo::Rect) -> bool,
        shift: Affine,
    ) {
        for i in self.visible_commands(0..self.cmds.len(), shows_in) {
            self.emit(&self.cmds[i], s, shift);
        }
    }

    fn visible_commands(
        &self,
        range: Range<usize>,
        shows_in: impl Fn(kurbo::Rect) -> bool,
    ) -> impl Iterator<Item = usize> {
        // Per open layer: whether it holds a filter.
        let mut stack: Vec<bool> = Vec::new();
        let mut unculled = 0usize;
        let mut i = range.start;
        std::iter::from_fn(move || {
            while i < range.end {
                let at = i;
                i += 1;
                let shows = unculled > 0 || shows_in(self.bounds[at]);
                match &self.cmds[at] {
                    Cmd::Layer { .. } | Cmd::Clip { .. } | Cmd::Mask { .. } if !shows => {
                        // An unbalanced layer runs to the end.
                        i = match self.ends[at] {
                            0 => range.end,
                            end => end,
                        };
                        continue;
                    }
                    Cmd::Layer {
                        filter, backdrop, ..
                    } => {
                        let f = filter.is_some() || backdrop.is_some();
                        stack.push(f);
                        unculled += f as usize;
                    }
                    Cmd::Clip { .. } | Cmd::Mask { .. } => stack.push(false),
                    Cmd::Pop => {
                        if stack.pop() == Some(true) {
                            unculled -= 1;
                        }
                    }
                    _ if !shows => continue,
                    _ => {}
                }
                return Some(at);
            }
            None
        })
    }

    fn command_eq(&self, a: usize, other: &Self, b: usize) -> bool {
        match (&self.cmds[a], &other.cmds[b]) {
            (Cmd::Glyphs(a, ag, ac), Cmd::Glyphs(b, bg, bc)) => {
                a == b
                    && self.glyphs[ag.clone()] == other.glyphs[bg.clone()]
                    && self.coords[ac.clone()] == other.coords[bc.clone()]
            }
            (a, b) => a == b,
        }
    }

    fn emit(&self, c: &Cmd, s: &mut impl PaintScene, shift: Affine) {
        {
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
                    shift * *transform,
                    g,
                    filter.clone(),
                    backdrop.clone()
                )),
                Cmd::Clip {
                    fill,
                    transform,
                    clip,
                } => with_geom!(clip, |g| s.push_clip_layer(*fill, shift * *transform, g)),
                Cmd::Mask {
                    fill,
                    mode,
                    transform,
                    clip,
                } => with_geom!(clip, |g| s.push_mask_layer(
                    *fill,
                    *mode,
                    shift * *transform,
                    g
                )),
                Cmd::Pop => s.pop_layer(),
                Cmd::Stroke {
                    style,
                    transform,
                    brush,
                    brush_transform,
                    shape,
                } => with_geom!(shape, |g| s.stroke(
                    style,
                    shift * *transform,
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
                    shift * *transform,
                    brush.as_ref(),
                    *brush_transform,
                    g
                )),
                Cmd::Glyphs(paint, glyphs, coords) => s.draw_glyphs(
                    &paint.font,
                    paint.size,
                    paint.hint,
                    &self.coords[coords.clone()],
                    paint.embolden,
                    &paint.style,
                    paint.brush.as_ref(),
                    paint.alpha,
                    shift * paint.transform,
                    paint.glyph_transform,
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
                } => s.draw_box_shadow(
                    shift * *transform,
                    shape,
                    *offset,
                    *spread,
                    *std_dev,
                    *color,
                    *kind,
                ),
            }
        }
    }
}

impl Partition {
    pub(crate) fn camera_safe(&self) -> bool {
        self.recording.cmds.len() <= 65_536
            && self.recording.glyphs.len() <= 262_144
            && !self.filtered(Run::Moving)
    }

    /// Find a complete row-major repeating gradient on a uniform backdrop.
    /// No reliance on DOM names, CSS text, or the number of visible tiles.
    pub(crate) fn camera_repeat(&self) -> Option<kurbo::Rect> {
        let below = &self.recording.cmds[self.range(Run::Below)];
        let start = below.iter().position(|c| {
            matches!(
                c,
                Cmd::Fill {
                    brush: Paint::Gradient(_),
                    ..
                }
            )
        })?;
        let Cmd::Fill {
            brush,
            transform,
            shape,
            fill,
            brush_transform,
        } = &below[start]
        else {
            return None;
        };
        let rect = |t: &Affine, g: &Geom| {
            let [a, b, c, d, _, _] = t.as_coeffs();
            if b != 0. || c != 0. || a <= 0. || d <= 0. {
                return None;
            }
            Some(t.transform_rect_bbox(g.rect()?))
        };
        let first = rect(transform, shape)?;
        let (w, h) = (first.width(), first.height());
        if w < 1. || h < 1. || first.x0 > 0. || first.y0 > 0. || first.x1 <= 0. || first.y1 <= 0. {
            return None;
        }
        let cols = ((self.clip.x1 - first.x0) / w).ceil() as usize;
        let rows = ((self.clip.y1 - first.y0) / h).ceil() as usize;
        let end = start.checked_add(cols.checked_mul(rows)?)?;
        if end > below.len() || rows < 5 || cols < 5 {
            return None;
        }
        for cmd in below[..start].iter().chain(&below[end..]) {
            match cmd {
                Cmd::Pop => (),
                Cmd::Clip {
                    transform, clip, ..
                } if rect(transform, clip)?.contains_rect(self.clip) => (),
                Cmd::Fill {
                    transform,
                    shape,
                    brush: Paint::Solid(_),
                    ..
                } if rect(transform, shape)?.is_zero_area()
                    || rect(transform, shape)?.contains_rect(self.clip) => {}
                _ => return None,
            }
        }
        for (i, c) in below[start..end].iter().enumerate() {
            let Cmd::Fill {
                brush: b,
                transform: t,
                shape: s,
                fill: f,
                brush_transform: bt,
            } = c
            else {
                return None;
            };
            if b != brush || s != shape || f != fill || bt != brush_transform {
                return None;
            }
            let delta = kurbo::Vec2::new((i % cols) as f64 * w, (i / cols) as f64 * h);
            if t.as_coeffs()
                .into_iter()
                .zip(transform.then_translate(delta).as_coeffs())
                .any(|(x, y)| !x.is_finite() || (x - y).abs() > 1e-5)
            {
                return None;
            }
        }
        // Sample an interior block. Bound the number of quads even for
        // sub-pixel patterns. No partially clipped tile enters the texture.
        let nx = ((cols.div_ceil(8)).min(cols - 2)) as f64;
        let ny = ((rows.div_ceil(8)).min(rows - 2)) as f64;
        Some(kurbo::Rect::new(
            first.x1,
            first.y1,
            first.x1 + nx * w,
            first.y1 + ny * h,
        ))
    }

    // Both runs have independently passed camera_repeat. The solid
    // backdrop, gradient, and tile size must survive a phase change.
    pub(crate) fn same_pattern(&self, other: &Self) -> bool {
        let below = |p: &Self| p.range(Run::Below);
        let mut a = self.recording.cmds[below(self)].iter();
        let mut b = other.recording.cmds[below(other)].iter();
        loop {
            match (a.next(), b.next()) {
                (
                    Some(Cmd::Fill {
                        brush: Paint::Gradient(g),
                        transform: t,
                        shape: s,
                        brush_transform: bt,
                        fill: f,
                    }),
                    Some(Cmd::Fill {
                        brush: Paint::Gradient(h),
                        transform: u,
                        shape: r,
                        brush_transform: bu,
                        fill: k,
                    }),
                ) => {
                    return g == h
                        && s == r
                        && f == k
                        && bt == bu
                        && t.as_coeffs()[..4] == u.as_coeffs()[..4]
                        && a.filter(|cmd| {
                            !matches!(
                                cmd,
                                Cmd::Fill {
                                    brush: Paint::Gradient(_),
                                    ..
                                }
                            )
                        })
                        .eq(b.filter(|cmd| {
                            !matches!(
                                cmd,
                                Cmd::Fill {
                                    brush: Paint::Gradient(_),
                                    ..
                                }
                            )
                        }));
                }
                (Some(x), Some(y)) if x == y => (),
                _ => return false,
            }
        }
    }

    /// The fixed chrome may sit on opposite edges with nothing between.
    pub(crate) fn camera_chrome(&self) -> [kurbo::Rect; 2] {
        let r = self.clip;
        if self.filtered(Run::Above) {
            return [r, kurbo::Rect::ZERO];
        }
        let mid = r.center().y.floor();
        [
            kurbo::Rect::new(r.x0, r.y0, r.x1, mid),
            kurbo::Rect::new(r.x0, mid, r.x1, r.y1),
        ]
        .map(|band| {
            self.range(Run::Above)
                .filter_map(|i| match self.recording.cmds[i] {
                    Cmd::Clip { .. } | Cmd::Pop | Cmd::Mask { .. } | Cmd::Layer { .. } => None,
                    _ => Some(self.recording.bounds[i].expand().intersect(band))
                        .filter(|b| !b.is_zero_area()),
                })
                .reduce(|a, b| a.union(b))
                .unwrap_or_default()
        })
    }
    fn range(&self, run: Run) -> Range<usize> {
        match run {
            Run::Below => 0..self.moving.start,
            Run::Moving => self.moving.clone(),
            Run::Above => self.moving.end..self.recording.cmds.len(),
        }
    }

    /// Reopen the fixed clips above the mover and balance them below it.
    /// The moving run's fixed clip is applied only at presentation.
    /// Stationary runs are replayed into the entire viewport.
    pub(crate) fn replay(
        &self,
        run: Run,
        scene: &mut impl PaintScene,
        view: kurbo::Rect,
        shift: Affine,
    ) {
        let rec = &self.recording;
        if matches!(run, Run::Above) {
            for &i in &self.fixed_clips {
                rec.emit(&rec.cmds[i], scene, shift);
            }
        }
        if matches!(run, Run::Moving) {
            for i in rec.visible_commands(self.range(run), |b| overlaps(b, view)) {
                rec.emit(&rec.cmds[i], scene, shift);
            }
        } else {
            // A stationary mask or destructive blend can erase local paint
            // outside its own bounds. Replay its whole isolated group.
            for i in self.range(run) {
                rec.emit(&rec.cmds[i], scene, shift);
            }
        }
        if matches!(run, Run::Below) {
            for _ in &self.fixed_clips {
                scene.pop_layer();
            }
        }
    }

    pub(crate) fn has_ink(&self, run: Run, view: kurbo::Rect) -> bool {
        let rec = &self.recording;
        let visible_brush =
            |brush: &Paint| !matches!(brush, Paint::Solid(color) if color.components[3] == 0.0);
        rec.visible_commands(self.range(run), |b| overlaps(b, view))
            .any(|i| match &rec.cmds[i] {
                Cmd::Fill { brush, .. } | Cmd::Stroke { brush, .. } => visible_brush(brush),
                Cmd::Glyphs(paint, glyphs, _) => {
                    !glyphs.is_empty() && paint.alpha != 0.0 && visible_brush(&paint.brush)
                }
                Cmd::Shadow { color, .. } => color.components[3] != 0.0,
                Cmd::Layer { filter, .. } => filter.is_some(),
                Cmd::Clip { .. } | Cmd::Mask { .. } | Cmd::Pop => false,
            })
    }

    pub(crate) fn filtered(&self, run: Run) -> bool {
        self.recording.cmds[self.range(run)].iter().any(|c| {
            matches!(
                c,
                Cmd::Layer {
                    filter: Some(_),
                    ..
                }
            )
        })
    }

    /// Two passes over the same scene must agree on every command.
    /// No intervening paint may be lost when we use just three textures.
    pub(crate) fn followed_by(&self, next: &Self) -> bool {
        // Bound the command list kept between frames as well as the
        // texture budget enforced by the presenter.
        self.recording.cmds.len() <= 65_536
            && self.recording.glyphs.len() <= 262_144
            && self.moving.end == next.moving.start
            && self.same_fixed_clip(next)
            && self.recording.cmds.len() == next.recording.cmds.len()
            && (0..self.recording.cmds.len())
                .all(|i| self.recording.command_eq(i, &next.recording, i))
    }

    pub(crate) fn same_fixed_clip(&self, other: &Self) -> bool {
        self.clip == other.clip
            && self.fixed_clips.len() == other.fixed_clips.len()
            && self
                .fixed_clips
                .iter()
                .zip(&other.fixed_clips)
                .all(|(&a, &b)| self.recording.command_eq(a, &other.recording, b))
    }

    pub(crate) fn has_crossing(&self, other: &Self) -> bool {
        self.owners
            .iter()
            .any(|(node, bits)| other.owners.get(node).is_some_and(|new| bits != new))
    }

    pub(crate) fn same_run(&self, other: &Self, run: Run) -> bool {
        let a = self.range(run);
        let b = other.range(run);
        a.len() == b.len()
            && a.zip(b)
                .all(|(a, b)| self.recording.command_eq(a, &other.recording, b))
    }

    pub(crate) fn changes(&self, other: &Self, run: Run) -> (Range<usize>, Range<usize>) {
        let same = |a, b| self.recording.command_eq(a, &other.recording, b);
        let a = self.range(run);
        let b = other.range(run);
        let prefix = a
            .clone()
            .zip(b.clone())
            .take_while(|&(a, b)| same(a, b))
            .count();
        let a = a.start + prefix..a.end;
        let b = b.start + prefix..b.end;
        let suffix = a
            .clone()
            .rev()
            .zip(b.clone().rev())
            .take_while(|&(a, b)| same(a, b))
            .count();
        (a.start..a.end - suffix, b.start..b.end - suffix)
    }

    pub(crate) fn inert_changes(
        &self,
        other: &Self,
        changes: &(Range<usize>, Range<usize>),
    ) -> bool {
        let inert = |part: &Self, mut run: Range<usize>| {
            let owners = part.recording.command_owners.as_ref().unwrap();
            run.all(|i| owners[i].is_some_and(|node| part.inert.contains(&node)))
        };
        inert(self, changes.0.clone()) && inert(other, changes.1.clone())
    }

    pub(crate) fn stationary_change_bounds(&self, changes: Range<usize>) -> Vec<kurbo::Rect> {
        let rec = &self.recording;
        let mut bounds = Vec::new();
        // A mask or destructive blend can change an isolated destination
        // outside the individual command's bounds. Include the enclosing
        // private group for any change there. A fixed enclosing clip does
        // not extend the ink of any command in the changed run.
        let mut private = Vec::new();
        for i in self.moving.end..changes.end {
            if private.last().is_some_and(|&(end, _)| end == i) {
                private.pop();
            }
            if matches!(&rec.cmds[i], Cmd::Layer { blend, .. } if *blend == BlendMode::default()) {
                private.push((rec.ends[i], rec.bounds[i]));
            }
            if changes.contains(&i) {
                bounds.push(rec.bounds[i]);
                if let Some(&(_, group)) = private.last() {
                    bounds.push(group);
                }
            }
        }
        bounds
    }

    pub(crate) fn tile_changed(
        &self,
        other: &Self,
        changes: &(Range<usize>, Range<usize>),
        view: kurbo::Rect,
    ) -> bool {
        let may_change =
            |rec: &Recording, mut range: Range<usize>| range.any(|i| overlaps(rec.bounds[i], view));
        if !may_change(&self.recording, changes.0.clone())
            && !may_change(&other.recording, changes.1.clone())
        {
            return false;
        }
        let mut a = self
            .recording
            .visible_commands(self.moving.clone(), |b| overlaps(b, view));
        let mut b = other
            .recording
            .visible_commands(other.moving.clone(), |b| overlaps(b, view));
        loop {
            match (a.next(), b.next()) {
                (Some(a), Some(b)) if self.recording.command_eq(a, &other.recording, b) => {}
                (None, None) => return false,
                _ => return true,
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
        let clip = Geom::of(clip);
        let bound = reach(transform, clip.bbox(), 0.0);
        self.push(
            Cmd::Layer {
                fill,
                blend: blend.into(),
                alpha,
                transform,
                clip,
                filter,
                backdrop: backdrop_filter,
            },
            bound,
        );
    }

    fn push_clip_layer(&mut self, fill: Fill, transform: Affine, clip: &impl Shape) {
        let clip = Geom::of(clip);
        let bound = reach(transform, clip.bbox(), 0.0);
        self.push(
            Cmd::Clip {
                fill,
                transform,
                clip,
            },
            bound,
        );
    }

    fn push_mask_layer(
        &mut self,
        fill: Fill,
        mode: MaskMode,
        transform: Affine,
        clip: &impl Shape,
    ) {
        let clip = Geom::of(clip);
        let bound = reach(transform, clip.bbox(), 0.0);
        self.push(
            Cmd::Mask {
                fill,
                mode,
                transform,
                clip,
            },
            bound,
        );
    }

    fn pop_layer(&mut self) {
        self.push(Cmd::Pop, kurbo::Rect::ZERO);
    }

    fn stroke<'a>(
        &mut self,
        style: &Stroke,
        transform: Affine,
        brush: impl Into<PaintRef<'a>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
    ) {
        let shape = Geom::of(shape);
        // A miter reaches past the shape by up to its limit times half the
        // width.
        let pad = style.width * style.miter_limit.max(1.0) / 2.0;
        let bound = reach(transform, shape.bbox(), pad);
        self.push(
            Cmd::Stroke {
                style: style.clone(),
                transform,
                brush: owned(brush.into()),
                brush_transform,
                shape,
            },
            bound,
        );
    }

    fn fill<'a>(
        &mut self,
        style: Fill,
        transform: Affine,
        brush: impl Into<PaintRef<'a>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
    ) {
        let shape = Geom::of(shape);
        let bound = reach(transform, shape.bbox(), 0.0);
        self.push(
            Cmd::Fill {
                fill: style,
                transform,
                brush: owned(brush.into()),
                brush_transform,
                shape,
            },
            bound,
        );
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
        // The run's origins, grown by two ems: a glyph's ink, a slant
        // (`glyph_transform`) and emboldening stay within it.
        let origins = self.glyphs[g0..]
            .iter()
            .fold(None::<kurbo::Rect>, |b, g| {
                let p = kurbo::Rect::new(g.x as f64, g.y as f64, g.x as f64, g.y as f64);
                Some(b.map_or(p, |b| b.union(p)))
            })
            .unwrap_or(kurbo::Rect::ZERO);
        let em = font_size as f64 * 2.0 + embolden.x.abs().max(embolden.y.abs());
        let bound = reach(transform, origins, em);
        self.push(
            Cmd::Glyphs(
                GlyphPaint {
                    font: font.clone(),
                    size: font_size,
                    hint,
                    embolden,
                    style: style.into().to_owned(),
                    brush: owned(brush.into()),
                    alpha: brush_alpha,
                    transform,
                    glyph_transform,
                },
                g0..self.glyphs.len(),
                c0..self.coords.len(),
            ),
            bound,
        );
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
        // An outset shadow reaches its spread and blur past the box, moved
        // by its offset; an inset one stays inside the box.
        let bound = match kind {
            BoxShadowKind::Inset => reach(transform, box_shape.rect, 0.0),
            _ => reach(
                transform,
                box_shape.rect + offset,
                spread.max(0.0) + 3.0 * std_dev.abs() + 1.0,
            ),
        };
        self.push(
            Cmd::Shadow {
                transform,
                shape: *box_shape,
                offset,
                spread,
                std_dev,
                color,
                kind,
            },
            bound,
        );
    }
}

/// Draws what `rec` holds in `views` (its pixels) into `buf`, a surface
/// the size of `renderer` that the recording was made at `origin` of, in
/// one render clipped to their union: the recording is culled to them, and
/// the render's workers raster only inside the clip. The surface's size,
/// not their bounds, which change every frame: its context is the one a
/// whole paint of the surface keeps.
pub(crate) fn render_union(
    rec: &Recording,
    renderer: &mut impl anyrender::ImageRenderer,
    views: &[kurbo::Rect],
    origin: (u32, u32),
    buf: &mut [u8],
) {
    let shift = Affine::translate((origin.0 as f64, origin.1 as f64));
    let mut clip = BezPath::new();
    for v in views {
        clip.extend(v.path_elements(0.1));
    }
    renderer.reset();
    renderer.render(
        |s| {
            s.push_clip_layer(Fill::NonZero, shift, &clip);
            rec.replay_any(s, views, shift);
            s.pop_layer();
        },
        buf,
    );
}

/// Copies rectangle `src` of `from`, `from_w` pixels wide, to `(x, y)` of
/// `to`, `to_w` wide.
pub(crate) fn copy_rect(
    from: &[u8],
    from_w: u32,
    src: Rect,
    to: &mut [u8],
    to_w: u32,
    (x, y): (u32, u32),
) {
    let row = (src.w * 4) as usize;
    for i in 0..src.h as usize {
        let s = ((src.y as usize + i) * from_w as usize + src.x as usize) * 4;
        let d = ((y as usize + i) * to_w as usize + x as usize) * 4;
        to[d..d + row].copy_from_slice(&from[s..s + row]);
    }
}

impl Shared {
    /// What of the recording frame rectangle `r` shows, and the move that
    /// puts it at the origin.
    pub(crate) fn view(&self, r: Rect) -> (kurbo::Rect, Affine) {
        let dx = r.x as f64 - self.origin.0 as f64;
        let dy = r.y as f64 - self.origin.1 as f64;
        (
            kurbo::Rect::new(dx, dy, dx + r.w as f64, dy + r.h as f64),
            Affine::translate((-dx, -dy)),
        )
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

/// One recording a frame's tiles are all drawn from, culled, and the
/// corner of the frame it was recorded from.
pub(crate) struct Shared {
    pub scene: Recording,
    pub origin: (u32, u32),
    /// Drawn in one render of the tiles' bounds (`render_union`), each
    /// tile copied out of `buf`, instead of a render a tile.
    pub union: bool,
    pub buf: Vec<u8>,
    /// The surface's size, which `buf` is drawn at.
    pub size: (u32, u32),
}

struct Job {
    tiles: Vec<Tile>,
    shared: Option<Shared>,
}

pub(crate) struct Done {
    pub tiles: Vec<Tile>,
    pub shared: Option<Shared>,
    pub ok: bool,
}

/// What a frame recorded is waiting for, to be copied into the frame.
pub(crate) struct Pending {
    pub w: u32,
    pub h: u32,
    pub full: bool,
    pub redeliver: bool,
    pub rects: Vec<Rect>,
    /// `Surface::asked` of the render that recorded it.
    pub asked: u64,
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
    pub spare_shared: Option<Shared>,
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
                        if let Some(sh) = job.shared.as_mut().filter(|sh| sh.union) {
                            let bucket = (sh.size.0.div_ceil(64) * 64, sh.size.1.div_ceil(64) * 64);
                            let views: Vec<kurbo::Rect> =
                                job.tiles.iter().map(|t| sh.view(t.r).0).collect();
                            let single = job.tiles.iter().any(|t| t.single);
                            sh.buf.clear();
                            sh.buf.resize((bucket.0 * bucket.1 * 4) as usize, 0);
                            let (renderer, _) = renderers.get(bucket, single);
                            render_union(&sh.scene, renderer, &views, sh.origin, &mut sh.buf);
                            for t in &mut job.tiles {
                                t.buf.clear();
                                t.buf.resize((t.bucket.0 * t.bucket.1 * 4) as usize, 0);
                                copy_rect(&sh.buf, bucket.0, t.r, &mut t.buf, t.bucket.0, (0, 0));
                            }
                            return;
                        }
                        for t in &mut job.tiles {
                            t.buf.clear();
                            t.buf.resize((t.bucket.0 * t.bucket.1 * 4) as usize, 0);
                            let (renderer, _) = renderers.get(t.bucket, t.single);
                            renderer.reset();
                            match &job.shared {
                                Some(sh) => {
                                    let (view, shift) = sh.view(t.r);
                                    renderer
                                        .render(|s| sh.scene.replay_in(s, view, shift), &mut t.buf);
                                }
                                None => {
                                    let scene = &t.scene;
                                    renderer.render(|s| scene.replay(s), &mut t.buf);
                                }
                            }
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
                            shared: job.shared,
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
            spare_shared: None,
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

    /// Rasters `tiles` on the pipe's thread, from `shared` when given;
    /// false if it is gone.
    pub(crate) fn send(
        &mut self,
        tiles: Vec<Tile>,
        shared: Option<Shared>,
        pending: Pending,
    ) -> bool {
        self.done.store(false, Ordering::Release);
        if self.tx.send(Sent(Job { tiles, shared })).is_err() {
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
