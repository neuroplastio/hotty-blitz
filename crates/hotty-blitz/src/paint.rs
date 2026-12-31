//! Painting only what changed.
//!
//! A delta's cost must scale with what it changes, not with the surface. So a
//! surface keeps its frame, works out from layout (not by diffing pixels)
//! which rectangles a batch of changes touched, and repaints only those,
//! each into a render target the size of the rectangle.
//!
//! Blitz's `paint_scene` offset shifts content for embedding rather than
//! selecting a window, so [`Window`] wraps the scene painter and translates
//! everything by the rectangle's origin: vello_cpu then rasterises only the
//! rectangle's pixels.

use crate::Rect;
use anyrender::{PaintRef, PaintScene, RenderContext};
use kurbo::{Affine, Shape, Stroke};
use peniko::{BlendMode, Color, Fill, FontData, StyleRef};

/// A scene painter that shows the document through a `w`×`h` window at
/// (x, y). Drawing that falls entirely outside the window is dropped here,
/// before the rasteriser sees it: Blitz culls against the whole viewport, so
/// without this every window would cost as much as the full frame.
pub struct Window<'a, S: PaintScene> {
    pub inner: &'a mut S,
    pub shift: Affine,
    bounds: kurbo::Rect,
    /// Draw calls kept and dropped, for the benchmark.
    pub kept: u32,
    pub dropped: u32,
}

impl<'a, S: PaintScene> Window<'a, S> {
    pub fn new(inner: &'a mut S, x: u32, y: u32, w: u32, h: u32) -> Self {
        Window {
            inner,
            shift: Affine::translate((-(x as f64), -(y as f64))),
            bounds: kurbo::Rect::new(0.0, 0.0, w as f64, h as f64),
            kept: 0,
            dropped: 0,
        }
    }

    /// Whether a box (in window coordinates) can touch the window.
    fn visible(&mut self, bbox: kurbo::Rect) -> bool {
        let hit = bbox.x1 >= self.bounds.x0
            && bbox.x0 <= self.bounds.x1
            && bbox.y1 >= self.bounds.y0
            && bbox.y0 <= self.bounds.y1;
        if hit {
            self.kept += 1;
        } else {
            self.dropped += 1;
        }
        hit
    }
}

impl<S: PaintScene> RenderContext for Window<'_, S> {
    fn try_register_custom_resource(
        &mut self,
        resource: Box<dyn std::any::Any>,
    ) -> Result<anyrender::ResourceId, anyrender::RegisterResourceError> {
        self.inner.try_register_custom_resource(resource)
    }

    fn unregister_resource(&mut self, resource_id: anyrender::ResourceId) {
        self.inner.unregister_resource(resource_id)
    }

    fn renderer_specific_context(&self) -> Option<Box<dyn std::any::Any>> {
        self.inner.renderer_specific_context()
    }
}

impl<S: PaintScene> PaintScene for Window<'_, S> {
    fn reset(&mut self) {
        self.inner.reset()
    }

    fn push_layer(
        &mut self,
        fill: Fill,
        blend: impl Into<BlendMode>,
        alpha: f32,
        transform: Affine,
        clip: &impl Shape,
        filter: Option<std::sync::Arc<anyrender::Filter>>,
        backdrop_filter: Option<std::sync::Arc<anyrender::Filter>>,
    ) {
        self.inner.push_layer(
            fill,
            blend,
            alpha,
            self.shift * transform,
            clip,
            filter,
            backdrop_filter,
        )
    }

    fn push_clip_layer(&mut self, fill: Fill, transform: Affine, clip: &impl Shape) {
        self.inner
            .push_clip_layer(fill, self.shift * transform, clip)
    }

    fn push_mask_layer(
        &mut self,
        fill: Fill,
        mode: anyrender::MaskMode,
        transform: Affine,
        clip: &impl Shape,
    ) {
        self.inner
            .push_mask_layer(fill, mode, self.shift * transform, clip)
    }

    fn pop_layer(&mut self) {
        self.inner.pop_layer()
    }

    fn stroke<'b>(
        &mut self,
        style: &Stroke,
        transform: Affine,
        brush: impl Into<PaintRef<'b>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
    ) {
        let t = self.shift * transform;
        let bbox = t
            .transform_rect_bbox(shape.bounding_box())
            .inflate(style.width, style.width);
        if self.visible(bbox) {
            self.inner.stroke(style, t, brush, brush_transform, shape)
        }
    }

    fn fill<'b>(
        &mut self,
        style: Fill,
        transform: Affine,
        brush: impl Into<PaintRef<'b>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
    ) {
        let t = self.shift * transform;
        let bbox = t
            .transform_rect_bbox(shape.bounding_box())
            .inflate(1.0, 1.0);
        if self.visible(bbox) {
            self.inner.fill(style, t, brush, brush_transform, shape)
        }
    }

    fn draw_glyphs<'b, 's: 'b>(
        &'s mut self,
        font: &'b FontData,
        font_size: f32,
        hint: bool,
        normalized_coords: &'b [anyrender::NormalizedCoord],
        embolden: kurbo::Vec2,
        style: impl Into<StyleRef<'b>>,
        brush: impl Into<PaintRef<'b>>,
        brush_alpha: f32,
        transform: Affine,
        glyph_transform: Option<Affine>,
        glyphs: impl Iterator<Item = anyrender::Glyph> + Clone,
    ) {
        let t = self.shift * transform;
        // Glyph origins bound the run; a font size of slack on every side
        // covers ascenders, descenders and advance.
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for g in glyphs.clone() {
            x0 = x0.min(g.x as f64);
            x1 = x1.max(g.x as f64);
            y0 = y0.min(g.y as f64);
            y1 = y1.max(g.y as f64);
        }
        if x0 > x1 {
            return;
        }
        let pad = font_size as f64 * 1.5;
        let run = kurbo::Rect::new(x0 - pad, y0 - pad, x1 + pad, y1 + pad);
        let run = match glyph_transform {
            Some(gt) => gt.transform_rect_bbox(run),
            None => run,
        };
        if !self.visible(t.transform_rect_bbox(run)) {
            return;
        }
        self.inner.draw_glyphs(
            font,
            font_size,
            hint,
            normalized_coords,
            embolden,
            style,
            brush,
            brush_alpha,
            t,
            glyph_transform,
            glyphs,
        )
    }

    fn draw_box_shadow(
        &mut self,
        transform: Affine,
        shape: &anyrender::NonUniformRoundedRect,
        offset: kurbo::Vec2,
        spread: f64,
        std_dev: f64,
        color: Color,
        kind: anyrender::BoxShadowKind,
    ) {
        let t = self.shift * transform;
        let geometry = anyrender::BoxShadowGeometry::new(shape, offset, spread, std_dev, kind);
        if self.visible(
            t.transform_rect_bbox(geometry.area.bounding_box())
                .inflate(1.0, 1.0),
        ) {
            self.inner
                .draw_box_shadow(t, shape, offset, spread, std_dev, color, kind)
        }
    }
}

/// Which glyphs draw something, by font face and glyph: a space's outline
/// is empty. Kept by the host, across frames and surfaces, since a face's
/// glyphs do not change (a face is its blob and index; one source cache
/// serves every surface, fonts.rs). Per face, a byte per glyph id: 0 not
/// yet known, 1 nothing, 2 something. A paint asks about every glyph run,
/// so this is an index, not a hash.
#[derive(Default)]
pub struct Ink(Vec<((u64, u32), Vec<u8>)>);

impl Ink {
    /// Faces past which the table starts over (their glyphs in use, found
    /// again).
    const FACES: usize = 64;

    /// Whether glyph `id` of `font` draws anything, as vello_cpu draws
    /// glyphs (glifo): a colour glyph, a bitmap, or an outline with a
    /// segment. A face that cannot be read counts as drawing.
    #[inline]
    fn of(&mut self, font: &FontData, id: u32) -> bool {
        let key = (font.data.id(), font.index);
        let face = match self.0.iter().position(|(k, _)| *k == key) {
            Some(i) => i,
            None => {
                if self.0.len() >= Self::FACES {
                    self.0.clear();
                }
                self.0.push((key, Vec::new()));
                self.0.len() - 1
            }
        };
        let glyphs = &mut self.0[face].1;
        let g = id as usize;
        // OpenType glyph ids fit in 16 bits.
        if g > u16::MAX as usize {
            return inked(font, id);
        }
        if g >= glyphs.len() {
            glyphs.resize(g + 1, 0);
        }
        match glyphs[g] {
            0 => {
                let ink = inked(font, id);
                glyphs[g] = 1 + u8::from(ink);
                ink
            }
            known => known == 2,
        }
    }
}

fn inked(font: &FontData, id: u32) -> bool {
    use skrifa::MetadataProvider;
    use skrifa::outline::{DrawSettings, OutlinePen};
    let Ok(face) = skrifa::FontRef::from_index(font.data.data(), font.index) else {
        return true;
    };
    let gid = skrifa::GlyphId::new(id);
    // Bitmaps are looked up by size, so a face with any is left alone.
    if face.color_glyphs().get(gid).is_some() || !face.bitmap_strikes().is_empty() {
        return true;
    }
    let Some(outline) = face.outline_glyphs().get(gid) else {
        return false;
    };
    struct Segments(bool);
    impl OutlinePen for Segments {
        fn move_to(&mut self, _: f32, _: f32) {}
        fn line_to(&mut self, _: f32, _: f32) {
            self.0 = true;
        }
        fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {
            self.0 = true;
        }
        fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {
            self.0 = true;
        }
        fn close(&mut self) {}
    }
    // A glyph's segments are the same at every location of a variable font
    // (gvar and CFF2 blends move points; they add none).
    let mut pen = Segments(false);
    let settings = DrawSettings::unhinted(
        skrifa::instance::Size::unscaled(),
        skrifa::instance::LocationRef::default(),
    );
    outline.draw(settings, &mut pen).map_or(true, |_| pen.0)
}

/// A scene painter that leaves out glyph runs that draw nothing (a run of
/// spaces), forwarding everything else as it is. Preparing a run costs
/// vello_cpu a fixed amount (its font's tables looked up again), which a
/// document of one-space cells (a box drawn cell by cell) pays per cell.
pub struct Inked<'a, S: PaintScene> {
    pub inner: &'a mut S,
    ink: &'a mut Ink,
    /// The fill rule the inner painter was last given: a layer's clip
    /// takes it (vello_cpu), so a run is left out only when its rule is
    /// that one already. A reset painter starts at non-zero.
    rule: Option<Fill>,
    /// Runs left out, for the tests.
    pub left_out: u32,
    /// A filter was sent to this scene, including one from SVG or text.
    pub filtered: bool,
}

impl<'a, S: PaintScene> Inked<'a, S> {
    pub fn new(inner: &'a mut S, ink: &'a mut Ink) -> Self {
        Inked {
            inner,
            ink,
            rule: Some(Fill::NonZero),
            left_out: 0,
            filtered: false,
        }
    }
}

impl<S: PaintScene> RenderContext for Inked<'_, S> {
    #[inline]
    fn try_register_custom_resource(
        &mut self,
        resource: Box<dyn std::any::Any>,
    ) -> Result<anyrender::ResourceId, anyrender::RegisterResourceError> {
        self.inner.try_register_custom_resource(resource)
    }

    #[inline]
    fn unregister_resource(&mut self, resource_id: anyrender::ResourceId) {
        self.inner.unregister_resource(resource_id)
    }

    #[inline]
    fn renderer_specific_context(&self) -> Option<Box<dyn std::any::Any>> {
        self.inner.renderer_specific_context()
    }
}

impl<S: PaintScene> PaintScene for Inked<'_, S> {
    #[inline]
    fn reset(&mut self) {
        self.rule = Some(Fill::NonZero);
        self.filtered = false;
        self.inner.reset()
    }

    #[inline]
    fn push_layer(
        &mut self,
        fill: Fill,
        blend: impl Into<BlendMode>,
        alpha: f32,
        transform: Affine,
        clip: &impl Shape,
        filter: Option<std::sync::Arc<anyrender::Filter>>,
        backdrop_filter: Option<std::sync::Arc<anyrender::Filter>>,
    ) {
        self.filtered |= filter.is_some();
        self.inner
            .push_layer(fill, blend, alpha, transform, clip, filter, backdrop_filter)
    }

    #[inline]
    fn push_clip_layer(&mut self, fill: Fill, transform: Affine, clip: &impl Shape) {
        self.inner.push_clip_layer(fill, transform, clip)
    }

    #[inline]
    fn push_mask_layer(
        &mut self,
        fill: Fill,
        mode: anyrender::MaskMode,
        transform: Affine,
        clip: &impl Shape,
    ) {
        self.inner.push_mask_layer(fill, mode, transform, clip)
    }

    #[inline]
    fn pop_layer(&mut self) {
        self.inner.pop_layer()
    }

    #[inline]
    fn stroke<'b>(
        &mut self,
        style: &Stroke,
        transform: Affine,
        brush: impl Into<PaintRef<'b>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
    ) {
        self.inner
            .stroke(style, transform, brush, brush_transform, shape)
    }

    #[inline]
    fn fill<'b>(
        &mut self,
        style: Fill,
        transform: Affine,
        brush: impl Into<PaintRef<'b>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
    ) {
        self.rule = Some(style);
        self.inner
            .fill(style, transform, brush, brush_transform, shape)
    }

    #[inline]
    fn draw_glyphs<'b, 's: 'b>(
        &'s mut self,
        font: &'b FontData,
        font_size: f32,
        hint: bool,
        normalized_coords: &'b [anyrender::NormalizedCoord],
        embolden: kurbo::Vec2,
        style: impl Into<StyleRef<'b>>,
        brush: impl Into<PaintRef<'b>>,
        brush_alpha: f32,
        transform: Affine,
        glyph_transform: Option<Affine>,
        glyphs: impl Iterator<Item = anyrender::Glyph> + Clone,
    ) {
        let style = style.into();
        let rule = match &style {
            StyleRef::Fill(rule) => Some(*rule),
            StyleRef::Stroke(_) => None,
        };
        let same_rule = rule.is_none() || rule == self.rule;
        let ink = &mut *self.ink;
        if same_rule && !glyphs.clone().any(|g| ink.of(font, g.id)) {
            self.left_out += 1;
            return;
        }
        if rule.is_some() {
            self.rule = rule;
        }
        self.inner.draw_glyphs(
            font,
            font_size,
            hint,
            normalized_coords,
            embolden,
            style,
            brush,
            brush_alpha,
            transform,
            glyph_transform,
            glyphs,
        )
    }

    #[inline]
    fn draw_box_shadow(
        &mut self,
        transform: Affine,
        shape: &anyrender::NonUniformRoundedRect,
        offset: kurbo::Vec2,
        spread: f64,
        std_dev: f64,
        color: Color,
        kind: anyrender::BoxShadowKind,
    ) {
        self.inner
            .draw_box_shadow(transform, shape, offset, spread, std_dev, color, kind)
    }
}

/// A rectangle in device pixels, as floats while it is being built.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DevRect {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl DevRect {
    pub fn union(self, o: DevRect) -> DevRect {
        DevRect {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }

    /// Grown by `m` on every side, snapped outward to whole pixels and
    /// clamped to a `w`×`h` surface. `None` if nothing is left.
    pub fn to_rect(self, m: f64, w: u32, h: u32) -> Option<Rect> {
        let x0 = (self.x0 - m).floor().max(0.0) as u32;
        let y0 = (self.y0 - m).floor().max(0.0) as u32;
        let x1 = ((self.x1 + m).ceil().max(0.0) as u32).min(w);
        let y1 = ((self.y1 + m).ceil().max(0.0) as u32).min(h);
        (x1 > x0 && y1 > y0).then(|| Rect {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        })
    }
}

/// Merges overlapping (or nearly touching) rectangles whose union adds at
/// most `waste` pixels to theirs, then, while there are more than `max`,
/// the pair whose union adds the least area. The result covers the input
/// and stays close to its area, so paint cost keeps tracking what changed:
/// without `waste`, near rectangles scattered over a surface (a game's
/// sprites) chained into boxes that grew until they held it all.
/// Quadratic in the number of rectangles past `max`, which a frame keeps
/// small.
pub fn merge(mut rects: Vec<Rect>, slack: u32, max: usize, waste: u64) -> Vec<Rect> {
    let union = |a: Rect, b: Rect| {
        let x = a.x.min(b.x);
        let y = a.y.min(b.y);
        Rect {
            x,
            y,
            w: (a.x + a.w).max(b.x + b.w) - x,
            h: (a.y + a.h).max(b.y + b.h) - y,
        }
    };
    let area = |r: Rect| r.w as u64 * r.h as u64;
    let near = |a: &Rect, b: &Rect| {
        a.x <= b.x + b.w + slack
            && b.x <= a.x + a.w + slack
            && a.y <= b.y + b.h + slack
            && b.y <= a.y + a.h + slack
    };
    let cheap = |a: &Rect, b: &Rect| {
        near(a, b) && area(union(*a, *b)) <= (area(*a) + area(*b)).saturating_add(waste)
    };
    // Past this many, the pairs cost more than they could save: the damage
    // is their bounds, which a frame of scattered changes paints whole.
    if rects.len() > MERGE_LIMIT {
        let b = rects.iter().copied().reduce(union).unwrap();
        return vec![b];
    }
    // Each rectangle absorbs the ones it is near whose union wastes little,
    // until no two are: by x, so that only those whose columns come within
    // `slack` are compared. A rectangle keeps its left edge as it absorbs
    // those after it; grown, it may become near one passed over or before
    // it, which the next pass finds.
    loop {
        rects.sort_unstable_by_key(|r| r.x);
        let mut alive = vec![true; rects.len()];
        let mut merged = false;
        for i in 0..rects.len() {
            if !alive[i] {
                continue;
            }
            let mut j = i + 1;
            while j < rects.len() && rects[j].x <= rects[i].x + rects[i].w + slack {
                if alive[j] && cheap(&rects[i], &rects[j]) {
                    rects[i] = union(rects[i], rects[j]);
                    alive[j] = false;
                    merged = true;
                }
                j += 1;
            }
        }
        let mut k = 0;
        rects.retain(|_| {
            k += 1;
            alive[k - 1]
        });
        if !merged {
            break;
        }
    }
    if rects.len() <= max {
        return rects;
    }
    // Then the pair whose union adds least, again and again: each
    // rectangle keeps its best partner, found again only when that partner
    // went or grew, so it is O(n²) rather than a scan of every pair each
    // time. Kept rectangles can overlap, so what a union adds is signed.
    let cost = |a: Rect, b: Rect| area(union(a, b)) as i64 - area(a) as i64 - area(b) as i64;
    let n = rects.len();
    let mut alive = vec![true; n];
    let partner = |i: usize, rects: &[Rect], alive: &[bool]| {
        let mut best = (i64::MAX, usize::MAX);
        for j in (0..rects.len()).filter(|&j| j != i && alive[j]) {
            let c = cost(rects[i], rects[j]);
            if c < best.0 {
                best = (c, j);
            }
        }
        best
    };
    let mut best: Vec<(i64, usize)> = (0..n).map(|i| partner(i, &rects, &alive)).collect();
    let mut count = n;
    while count > max {
        let i = (0..n)
            .filter(|&i| alive[i])
            .min_by_key(|&i| best[i].0)
            .unwrap();
        let j = best[i].1;
        rects[i] = union(rects[i], rects[j]);
        alive[j] = false;
        count -= 1;
        best[i] = partner(i, &rects, &alive);
        for k in (0..n).filter(|&k| alive[k] && k != i) {
            if best[k].1 == i || best[k].1 == j {
                best[k] = partner(k, &rects, &alive);
            } else {
                let c = cost(rects[k], rects[i]);
                if c < best[k].0 {
                    best[k] = (c, i);
                }
            }
        }
    }
    rects
        .into_iter()
        .zip(alive)
        .filter_map(|(r, a)| a.then_some(r))
        .collect()
}

/// How many rectangles `merge` takes before it gives their bounds.
const MERGE_LIMIT: usize = 512;

/// Whether a node's position can be computed now: every containing block
/// up its chain still exists. Between a morph and the next layout, a node's
/// cached layout can point at a box the morph removed (an anonymous block,
/// a positioned ancestor), and Blitz's position walk unwraps it.
pub fn intact(doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId) -> bool {
    let Some(mut node) = doc.get_node(id) else {
        return false;
    };
    for _ in 0..4096 {
        match node.containing_block() {
            None => return true,
            Some(c) => match doc.get_node(c) {
                Some(p) => node = p,
                None => return false,
            },
        }
    }
    false
}

/// Where a node paints, in device pixels: its border box plus its overflow.
/// Text nodes paint inside their parent element's box. None if it has no
/// box, or its position cannot be computed now (`intact`).
pub fn extent(doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId, scale: f64) -> Option<DevRect> {
    extent_inked(doc, id, scale, Past::default())
}

/// How far an element painted past its box with a style it had.
#[derive(Clone, Copy, Default)]
struct Past {
    /// Past its border box: its shadows and its outline ([`ink_outset`]).
    ink: kurbo::Insets,
    /// Past its extent: its filter ([`filter_reach`]).
    reach: kurbo::Insets,
}

impl Past {
    fn of(style: &style::properties::ComputedValues, scale: f64) -> Past {
        Past {
            ink: ink_outset(style, scale),
            reach: filter_reach(style, scale),
        }
    }
}

fn widest(a: kurbo::Insets, b: kurbo::Insets) -> kurbo::Insets {
    kurbo::Insets {
        x0: a.x0.max(b.x0),
        y0: a.y0.max(b.y0),
        x1: a.x1.max(b.x1),
        y1: a.y1.max(b.y1),
    }
}

/// [`extent`], with the box painting at least `was` past its border box
/// and its extent as well: the shadows, the outline and the filter of the
/// style it had.
fn extent_inked(
    doc: &blitz_dom::BaseDocument,
    id: blitz_dom::NodeId,
    scale: f64,
    was: Past,
) -> Option<DevRect> {
    let node = doc.get_node(id)?;
    if !node.is_element() {
        return extent_inked(doc, node.parent?, scale, was);
    }
    let mut d = layout_extent(doc, id, scale)?;
    // What it paints past its box: shadows and an outline. Overflow
    // leaves them out, and a box that moves leaves them behind.
    if let Some(style) = node.primary_styles() {
        // A filter paints past the whole extent: Blitz paints the element
        // and what is in it as one layer, as large as the extent and the
        // filter's reach around it.
        let reach = widest(filter_reach(&style, scale), was.reach);
        d = DevRect {
            x0: d.x0 - reach.x0,
            y0: d.y0 - reach.y0,
            x1: d.x1 + reach.x1,
            y1: d.y1 + reach.y1,
        };
        let was = was.ink;
        let ink = ink_outset(&style, scale);
        let ink = kurbo::Insets {
            x0: ink.x0.max(was.x0),
            y0: ink.y0.max(was.y0),
            x1: ink.x1.max(was.x1),
            y1: ink.y1.max(was.y1),
        };
        let r = doc.get_client_bounding_rect(id)?;
        let (x, y) = (r.x * scale, r.y * scale);
        d = d.union(DevRect {
            x0: x - ink.x0,
            y0: y - ink.y0,
            x1: x + r.width * scale + ink.x1,
            y1: y + r.height * scale + ink.y1,
        });
        // And an inline <svg> whose overflow is visible, its drawing.
        if let Some(svg) = node.svg_ink() {
            d = d.union(DevRect {
                x0: x + svg.x0 * scale,
                y0: y + svg.y0 * scale,
                x1: x + svg.x1 * scale,
                y1: y + svg.y1 * scale,
            });
        }
    }
    transformed(doc, id, scale, d)
}

/// How far past its border box an element paints, in device pixels, as
/// blitz-paint measures it to cull: its outer box-shadows (spread, offset
/// and three standard deviations of blur) and its outline.
pub(crate) fn ink_outset(style: &style::properties::ComputedValues, scale: f64) -> kurbo::Insets {
    let mut out = kurbo::Insets::ZERO;
    for shadow in style.get_effects().box_shadow.0.iter().filter(|s| !s.inset) {
        let (dx, dy) = (
            shadow.base.horizontal.px() as f64,
            shadow.base.vertical.px() as f64,
        );
        let blur = shadow.base.blur.px() as f64 * std::f64::consts::FRAC_1_SQRT_2;
        let reach = shadow.spread.px() as f64 + 3.0 * blur;
        out.x0 = out.x0.max(reach - dx);
        out.y0 = out.y0.max(reach - dy);
        out.x1 = out.x1.max(reach + dx);
        out.y1 = out.y1.max(reach + dy);
    }
    // An outline paints only in a border style: its width is `medium`
    // (3px) whatever the style, `none` included.
    let outline = style.get_outline();
    let drawn = matches!(
        outline.outline_style,
        style::values::computed::OutlineStyle::BorderStyle(b)
            if !matches!(b, style::values::computed::BorderStyle::None | style::values::computed::BorderStyle::Hidden)
    );
    let ring = if drawn {
        (outline.outline_width.0.to_f64_px() + outline.outline_offset.to_f64_px()).max(0.0)
    } else {
        0.0
    };
    kurbo::Insets {
        x0: out.x0.max(ring).max(0.0) * scale,
        y0: out.y0.max(ring).max(0.0) * scale,
        x1: out.x1.max(ring).max(0.0) * scale,
        y1: out.y1.max(ring).max(0.0) * scale,
    }
}

/// How far past its extent an element paints with its `filter`, in device
/// pixels, as AnyRender measures it: three standard deviations of a blur,
/// and a drop shadow's blur and offset. The filters of a list add up.
pub(crate) fn filter_reach(style: &style::properties::ComputedValues, scale: f64) -> kurbo::Insets {
    use style::computed_values::filter::single_value::T as Filter;
    let mut out = kurbo::Insets::ZERO;
    for filter in style.get_effects().filter.0.iter() {
        let (blur, dx, dy) = match filter {
            Filter::Blur(radius) => (radius.px() as f64, 0.0, 0.0),
            Filter::DropShadow(shadow) => (
                shadow.blur.px() as f64,
                shadow.horizontal.px() as f64,
                shadow.vertical.px() as f64,
            ),
            _ => continue,
        };
        let blur = 3.0 * blur;
        out.x0 += blur + (-dx).max(0.0);
        out.y0 += blur + (-dy).max(0.0);
        out.x1 += blur + dx.max(0.0);
        out.y1 += blur + dy.max(0.0);
    }
    kurbo::Insets {
        x0: out.x0 * scale,
        y0: out.y0 * scale,
        x1: out.x1 * scale,
        y1: out.y1 * scale,
    }
}

/// Whether the two styles make another picture of what is IN their
/// element: its opacity, its filter, how it blends and where it is
/// clipped apply to the whole subtree, which Blitz then paints as one
/// layer no larger than the element's extent (and a filter's reach).
fn groups_otherwise(
    a: &style::properties::ComputedValues,
    b: &style::properties::ComputedValues,
) -> bool {
    let (ea, eb) = (a.get_effects(), b.get_effects());
    ea.opacity != eb.opacity
        || ea.filter != eb.filter
        || ea.mix_blend_mode != eb.mix_blend_mode
        || a.get_svg().clip_path != b.get_svg().clip_path
}

/// Where the elements in `id` paint, their shadows and outlines included:
/// what a change of `id`'s opacity, filter or stacking changes besides its
/// own extent. Overflow leaves a descendant's shadow out, so the extent of
/// `id` does not hold it.
///
/// The walk is of everything in `id`, so it ends as soon as it can add
/// nothing: before it begins where `id`'s own extent, which is damaged
/// with it, covers the surface of `w` by `h`, and once what it has
/// gathered does.
fn ink_within(
    doc: &blitz_dom::BaseDocument,
    id: blitz_dom::NodeId,
    scale: f64,
    (w, h): (u32, u32),
) -> Option<DevRect> {
    let covers = |r: DevRect| r.x0 <= 0.0 && r.y0 <= 0.0 && r.x1 >= w as f64 && r.y1 >= h as f64;
    if extent(doc, id, scale).is_some_and(covers) {
        return None;
    }
    let mut all: Option<DevRect> = None;
    let mut next: Vec<blitz_dom::NodeId> = Vec::new();
    let push = |next: &mut Vec<blitz_dom::NodeId>, n: &blitz_dom::Node| {
        next.extend(n.children.iter().copied());
        next.extend(n.before());
        next.extend(n.after());
    };
    push(&mut next, doc.get_node(id)?);
    while let Some(n) = next.pop() {
        let Some(node) = doc.get_node(n) else {
            continue;
        };
        if !node.is_element() && !node.is_anonymous() {
            continue;
        }
        // One without a box of its own, and nothing painted past it (a
        // shape in an <svg>, a table's row), paints nowhere that its
        // place tells: that place is no damage.
        if let Some(r) = extent(doc, n, scale)
            && r.x1 - r.x0 >= 0.5
            && r.y1 - r.y0 >= 0.5
        {
            let gathered = all.map_or(r, |a| a.union(r));
            all = Some(gathered);
            if covers(gathered) {
                break;
            }
        }
        push(&mut next, node);
    }
    all
}

/// What `extent` measures before any CSS transform maps it: where layout
/// put the node's box and its overflow. A transform that moves only
/// changes where it paints, not this.
pub fn layout_extent(
    doc: &blitz_dom::BaseDocument,
    id: blitz_dom::NodeId,
    scale: f64,
) -> Option<DevRect> {
    let node = doc.get_node(id)?;
    if !node.is_element() {
        return layout_extent(doc, node.parent?, scale);
    }
    if !intact(doc, id) {
        return None;
    }
    let r = doc.get_client_bounding_rect(id)?;
    let (x, y) = (r.x * scale, r.y * scale);
    let mut d = DevRect {
        x0: x,
        y0: y,
        x1: x + r.width * scale,
        y1: y + r.height * scale,
    };
    let ov = node.scrollable_overflow();
    if ov.width() > 0.0 && ov.height() > 0.0 {
        d = d.union(DevRect {
            x0: x + ov.x0,
            y0: y + ov.y0,
            x1: x + ov.x1,
            y1: y + ov.y1,
        });
    }
    Some(d)
}

/// Client bounds are layout bounds: Blitz applies CSS transforms later,
/// while painting. Maps `d` through the same transforms, from the node
/// outwards, around each ancestor's untransformed border-box origin.
fn transformed(
    doc: &blitz_dom::BaseDocument,
    id: blitz_dom::NodeId,
    scale: f64,
    mut d: DevRect,
) -> Option<DevRect> {
    let mut cur = Some(id);
    while let Some(n) = cur {
        let node = doc.get_node(n)?;
        if let Some(transform) = node.transform().as_deref() {
            let bounds = doc.get_client_bounding_rect(n)?;
            let origin = (bounds.x * scale, bounds.y * scale);
            let map =
                Affine::translate(origin) * *transform * Affine::translate((-origin.0, -origin.1));
            let r = map.transform_rect_bbox(kurbo::Rect::new(d.x0, d.y0, d.x1, d.y1));
            d = DevRect {
                x0: r.x0,
                y0: r.y0,
                x1: r.x1,
                y1: r.y1,
            };
        }
        cur = node.parent;
    }
    Some(d)
}

/// A single-line text input's line: its height and baseline, which its
/// own baseline follows.
fn line_metrics(doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId) -> Option<(f32, f32)> {
    doc.get_node(id)?
        .element_data()?
        .text_input_data()?
        .line_metrics()
}

/// The box whose layout places a node: its layout parent, which is not
/// always its DOM parent (a table cell's is the table, not the row), or the
/// DOM parent for inline content, which has no layout parent.
fn container(doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId) -> Option<blitz_dom::NodeId> {
    let node = doc.get_node(id)?;
    node.layout_parent.get().or(node.parent)
}

/// What changed since the last render, worked out from layout.
///
/// `touch` records a node's extent (and its ancestors') as last painted,
/// before anything moves. After the next layout, `take` returns the touched
/// nodes' old and new extents; wherever a node's box changed, siblings may
/// have moved too, so the extent of the box that lays them out is taken as
/// well, and so on up only as far as boxes keep changing. The cost is the
/// size of the change times the depth of the tree, never the size of the
/// surface.
///
/// A text input's baseline is its text's: an edit that makes its line
/// taller (a fallback font) moves what is aligned with it, and not its own
/// box. So a touched input whose line changed counts as moved; an input is
/// touched before its text changes.
/// Where a node painted, where layout put it, and the box that lays it
/// out.
type Recorded = (Option<DevRect>, Option<DevRect>, Option<blitz_dom::NodeId>);

#[derive(Default)]
pub struct Tracker {
    /// Repaint everything (first frame, resize, new stylesheet, clicks).
    pub full: bool,
    touched: Vec<blitz_dom::NodeId>,
    /// Rectangles damaged whatever the layout: the root's scrollbars.
    rects: Vec<DevRect>,
    /// A touched node and its ancestors as last painted: where they
    /// painted, where layout put them, and the box that lays them out.
    old: std::collections::HashMap<blitz_dom::NodeId, Recorded>,
    /// A touched text input's line as it was (`line_metrics`).
    lines: std::collections::HashMap<blitz_dom::NodeId, (f32, f32)>,
    /// The touched nodes something besides an animation changed (`touch`,
    /// not only `touch_animated`).
    changed: std::collections::HashSet<blitz_dom::NodeId>,
    /// What the last `take` damaged for those nodes and the rectangles:
    /// the damage of the frame's other causes, without its animations'.
    taken_changed: Vec<Rect>,
    /// The nodes the last `take` found changed by those causes.
    taken_nodes: Vec<blitz_dom::NodeId>,
    /// Whether everything recorded since the last `take` is `touch_pan`s
    /// of one node.
    pan: Pan,
    /// How many times `take` or `clear` emptied it.
    epoch: u64,
    /// The nodes `touch_hover` recorded since the last `take`.
    hovered: Vec<blitz_dom::NodeId>,
    /// The nodes touched for what may change their style and nothing else
    /// of them (`touch_style`).
    styled: std::collections::HashSet<blitz_dom::NodeId>,
    /// The nodes touched for anything else.
    hard: std::collections::HashSet<blitz_dom::NodeId>,
    /// The elements the resolves since the last `take` restyled with
    /// damage (`restyled`): Stylo's damage, and the style each had.
    restyles: std::collections::HashMap<blitz_dom::NodeId, Restyle>,
    /// Whether a resolve said what it restyled since the last `take`.
    heard: bool,
}

/// What a resolve said of an element it restyled.
#[derive(Clone)]
struct Restyle {
    /// Stylo's damage, of every resolve that restyled it.
    bits: u16,
    /// The style it had before the first of them.
    before: style::servo_arc::Arc<style::properties::ComputedValues>,
}

impl Restyle {
    /// Whether the picture of what is in `n` changed with its style, and
    /// not only its own: the style groups its subtree otherwise
    /// ([`groups_otherwise`]), or its stacking context was built again
    /// (it may paint over its neighbours in another order).
    fn regroups(&self, doc: &blitz_dom::BaseDocument, n: blitz_dom::NodeId) -> bool {
        self.bits & REBUILDS_STACKING != 0
            || doc
                .get_node(n)
                .and_then(|x| x.primary_styles())
                .is_none_or(|now| groups_otherwise(&self.before, &now))
    }
}

/// Stylo's damage bit for a stacking context that is built again.
const REBUILDS_STACKING: u16 = 0b0010;

/// Stylo's damage for a style that paints otherwise in the box it had:
/// `REPAINT` and the stacking context's bit. Any other bit says its
/// overflow or its layout may have changed.
const PAINTS_IN_PLACE: u16 = 0b0011;

/// What the touches since the last `take` were, as `Tracker::pan` asks.
#[derive(Clone, Copy, Default, PartialEq)]
enum Pan {
    #[default]
    Nothing,
    /// Only `touch_pan`s of this node.
    One(blitz_dom::NodeId),
    /// Anything else.
    Mixed,
}

impl Tracker {
    /// A tracker that starts by repainting everything.
    pub fn full() -> Tracker {
        Tracker {
            full: true,
            ..Tracker::default()
        }
    }

    pub fn touch(&mut self, doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId, scale: f64) {
        self.pan = Pan::Mixed;
        self.hard.insert(id);
        self.touch_changed(doc, id, scale);
    }

    /// As `touch`, for a node of which only the style may change: an
    /// attribute that reaches paint through the cascade alone, a custom
    /// property. Whether it did, the resolve says (`restyled`): a node
    /// whose style came out as it was, where layout had it, is not
    /// damaged.
    pub fn touch_style(
        &mut self,
        doc: &blitz_dom::BaseDocument,
        id: blitz_dom::NodeId,
        scale: f64,
    ) {
        self.pan = Pan::Mixed;
        self.styled.insert(id);
        self.touch_changed(doc, id, scale);
    }

    /// What a resolve restyled with damage
    /// (`BaseDocument::take_restyled_nodes`): after `take`, these are
    /// damaged, touched or not, and a node touched for its style alone
    /// that is not among them is not.
    pub fn restyled(&mut self, list: &[blitz_dom::Restyled]) {
        self.heard = true;
        if self.full {
            return;
        }
        for r in list {
            let entry = self.restyles.entry(r.node).or_insert_with(|| Restyle {
                bits: 0,
                before: r.before.clone(),
            });
            entry.bits |= r.damage.bits();
        }
    }

    /// As `touch`, for a node whose host translation alone changed (SPEC
    /// §9.11): while nothing else is recorded, `pan` names it.
    pub fn touch_pan(&mut self, doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId, scale: f64) {
        self.pan = match self.pan {
            Pan::Nothing => Pan::One(id),
            Pan::One(n) if n == id => Pan::One(n),
            _ => Pan::Mixed,
        };
        self.hard.insert(id);
        self.touch_changed(doc, id, scale);
    }

    /// As `touch`, for a node the pointer moved onto or off: it leaves
    /// `pan` as it was, and is among `hovered`.
    pub fn touch_hover(
        &mut self,
        doc: &blitz_dom::BaseDocument,
        id: blitz_dom::NodeId,
        scale: f64,
    ) {
        self.hovered.push(id);
        self.hard.insert(id);
        self.touch_changed(doc, id, scale);
    }

    /// The nodes `touch_hover` recorded since the last `take`.
    pub fn hovered(&self) -> &[blitz_dom::NodeId] {
        &self.hovered
    }

    fn touch_changed(&mut self, doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId, scale: f64) {
        if !self.full {
            self.changed.insert(id);
        }
        self.record(doc, id, scale);
    }

    /// The nodes touched since the last `take`, in order, each as often
    /// as it was.
    pub fn touched(&self) -> &[blitz_dom::NodeId] {
        &self.touched
    }

    /// Whether rectangles were damaged whatever the layout.
    pub fn has_rects(&self) -> bool {
        !self.rects.is_empty()
    }

    /// Where a touched node, or an ancestor of one, painted when it was
    /// first touched: none if it was not recorded.
    pub fn recorded(&self, id: blitz_dom::NodeId) -> Option<Option<DevRect>> {
        self.old.get(&id).map(|r| r.0)
    }

    /// Where touched node `id` painted and paints, when that is all
    /// `take` would damage for it: its box stayed where layout had it (or
    /// is out of flow), it has a box, and a text input's line did not
    /// change. None otherwise, or if it was not recorded.
    pub fn own_damage(
        &self,
        doc: &blitz_dom::BaseDocument,
        id: blitz_dom::NodeId,
        scale: f64,
    ) -> Option<(Option<DevRect>, Option<DevRect>)> {
        let (old, old_layout, _) = self.old.get(&id).copied()?;
        let new = extent(doc, id, scale);
        let moved = match (old_layout, layout_extent(doc, id, scale)) {
            (Some(a), Some(b)) => {
                (a.x0 - b.x0).abs() > 0.5
                    || (a.y0 - b.y0).abs() > 0.5
                    || (a.x1 - b.x1).abs() > 0.5
                    || (a.y1 - b.y1).abs() > 0.5
            }
            (None, None) => false,
            _ => true,
        };
        let boxless = new.is_some_and(|r| r.x1 - r.x0 < 0.5 || r.y1 - r.y0 < 0.5);
        let relined = self
            .lines
            .get(&id)
            .is_some_and(|line| line_metrics(doc, id) != Some(*line));
        let out_of_flow = doc.get_node(id).is_some_and(|x| x.is_out_of_flow());
        (!((moved && !out_of_flow) || boxless || relined)).then_some((old, new))
    }

    /// Counts the times it was emptied: what was recorded since is told
    /// apart from what came before.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The node `touch_pan` named, when nothing else was recorded since
    /// the last `take`.
    pub fn pan(&self) -> Option<blitz_dom::NodeId> {
        match self.pan {
            Pan::One(n) if !self.full && self.rects.is_empty() => Some(n),
            _ => None,
        }
    }

    /// As `touch`, for a node only an animation moved: its damage is not
    /// among `taken_changed`.
    pub fn touch_animated(
        &mut self,
        doc: &blitz_dom::BaseDocument,
        id: blitz_dom::NodeId,
        scale: f64,
    ) {
        self.pan = Pan::Mixed;
        self.hard.insert(id);
        self.record(doc, id, scale);
    }

    fn record(&mut self, doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId, scale: f64) {
        if self.full {
            return;
        }
        self.touched.push(id);
        if let Some(line) = line_metrics(doc, id) {
            self.lines.entry(id).or_insert(line);
        }
        let mut cur = Some(id);
        while let Some(n) = cur {
            if self.old.contains_key(&n) {
                break; // its ancestors are recorded too
            }
            if doc.get_node(n).is_some_and(|node| node.is_element()) && !intact(doc, n) {
                // Where it painted is unknown (a morph removed a box its
                // layout points at): repaint everything.
                self.full = true;
                return;
            }
            let parent = container(doc, n);
            self.old.insert(
                n,
                (extent(doc, n, scale), layout_extent(doc, n, scale), parent),
            );
            cur = parent;
        }
    }

    /// Damages rectangle `r` of the surface, in device pixels.
    pub fn add(&mut self, r: DevRect) {
        self.pan = Pan::Mixed;
        if !self.full {
            self.rects.push(r);
        }
    }

    pub fn is_empty(&self) -> bool {
        !self.full && self.touched.is_empty() && self.rects.is_empty()
    }

    /// The root scrolled by (`dx`, `dy`) device pixels: what was recorded
    /// (the touched nodes' old extents, the rectangles) moves with the
    /// pixels it stands for, which the next render shifts rather than
    /// paints again (`Surface::render`).
    pub fn shift(&mut self, dx: f64, dy: f64) {
        if self.full || (dx == 0.0 && dy == 0.0) {
            return;
        }
        let by = |r: &mut DevRect| {
            r.x0 -= dx;
            r.x1 -= dx;
            r.y0 -= dy;
            r.y1 -= dy;
        };
        self.rects.iter_mut().for_each(by);
        for (old, layout, _) in self.old.values_mut() {
            for r in [old, layout].into_iter().flatten() {
                by(r);
            }
        }
    }

    /// Damage after layout, grown by `margin` (shadows, outlines,
    /// antialiasing), clamped to the surface, merged.
    pub fn take(
        &mut self,
        doc: &blitz_dom::BaseDocument,
        scale: f64,
        w: u32,
        h: u32,
        margin: f64,
    ) -> Vec<Rect> {
        let mut out: Vec<Rect> = std::mem::take(&mut self.rects)
            .into_iter()
            .filter_map(|r| r.to_rect(margin, w, h))
            .collect();
        let mut changed = out.clone();
        let mut done = std::collections::HashSet::new();
        let mut touched = std::mem::take(&mut self.touched);
        let restyles = std::mem::take(&mut self.restyles);
        let heard = std::mem::take(&mut self.heard);
        // What a restyle changed besides the touched nodes: another
        // element a selector reads the change through (a sibling, a
        // descendant, an ancestor), one that inherits it.
        let mut whole = false;
        let asked: std::collections::HashSet<blitz_dom::NodeId> = touched.iter().copied().collect();
        let mut others: Vec<(blitz_dom::NodeId, &Restyle)> = restyles
            .iter()
            .filter(|(n, _)| !asked.contains(n))
            .map(|(n, r)| (*n, r))
            .collect();
        others.sort_unstable_by_key(|(n, _)| *n);
        for (n, restyle) in others {
            let bits = restyle.bits;
            if self.old.contains_key(&n) {
                // Over a touched node: where it painted is recorded.
                self.hard.insert(n);
                self.changed.insert(n);
                touched.push(n);
            } else if bits & !PAINTS_IN_PLACE == 0 {
                // It paints otherwise in the box it has: that box, with
                // what it painted past it and paints past it now.
                let was = Past::of(&restyle.before, scale);
                let r = extent_inked(doc, n, scale, was).and_then(|r| r.to_rect(margin, w, h));
                out.extend(r);
                changed.extend(r);
                // And what is in it, where its style groups that otherwise:
                // a child's shadow past the element, which an opacity cuts.
                if restyle.regroups(doc, n) {
                    let r = ink_within(doc, n, scale, (w, h)).and_then(|r| r.to_rect(margin, w, h));
                    out.extend(r);
                    changed.extend(r);
                }
            } else {
                // Where it painted is not known. Under a touched node,
                // that node stands for it, as it did before a resolve
                // said what it restyled; under none, everything does.
                let mut up = doc.get_node(n).and_then(|x| x.parent);
                while let Some(p) = up.filter(|p| !asked.contains(p)) {
                    up = doc.get_node(p).and_then(|x| x.parent);
                }
                match up {
                    Some(p) => {
                        self.hard.insert(p);
                    }
                    None => whole = true,
                }
            }
        }
        if whole && w > 0 && h > 0 {
            out.push(Rect { x: 0, y: 0, w, h });
            changed.clone_from(&out);
        }
        // Changed nodes first: a walk stops at what another walked, and the
        // part it would have added must count as theirs.
        touched.sort_by_key(|t| !self.changed.contains(t));
        for t in touched {
            // Touched for its style alone, which came out as it was: not
            // damaged, unless something else moved its box.
            if heard
                && !whole
                && self.styled.contains(&t)
                && !self.hard.contains(&t)
                && !restyles.contains_key(&t)
                && self.own_damage(doc, t, scale).is_some()
            {
                self.changed.remove(&t);
                continue;
            }
            let from = out.len();
            // Restyled so that what is in it is grouped otherwise: their
            // ink too, which its extent leaves out.
            if restyles.get(&t).is_some_and(|r| r.regroups(doc, t)) {
                out.extend(ink_within(doc, t, scale, (w, h)).and_then(|r| r.to_rect(margin, w, h)));
            }
            let mut n = t;
            let mut first = true;
            loop {
                if !done.insert(n) && !first {
                    break;
                }
                let (old, old_layout, parent) =
                    self.old.get(&n).copied().unwrap_or((None, None, None));
                let new = extent(doc, n, scale);
                for r in [old, new].into_iter().flatten() {
                    out.extend(r.to_rect(margin, w, h));
                }
                // Only a box that layout moved can move others: one a
                // transform carries paints elsewhere, with its siblings
                // where they were (a spinner turning).
                let moved = match (old_layout, layout_extent(doc, n, scale)) {
                    (Some(a), Some(b)) => {
                        (a.x0 - b.x0).abs() > 0.5
                            || (a.y0 - b.y0).abs() > 0.5
                            || (a.x1 - b.x1).abs() > 0.5
                            || (a.y1 - b.y1).abs() > 0.5
                    }
                    (None, None) => false,
                    _ => true,
                };
                // A node without a box of its own (a table row, which Blitz
                // lays out as part of the table's grid) bounds nothing.
                let boxless = new.is_some_and(|r| r.x1 - r.x0 < 0.5 || r.y1 - r.y0 < 0.5);
                let relined = first
                    && self
                        .lines
                        .get(&n)
                        .is_some_and(|line| line_metrics(doc, n) != Some(*line));
                // An absolutely positioned box moves nothing else: its old and
                // new extents are all the damage (a game's sprites).
                let out_of_flow = doc.get_node(n).is_some_and(|x| x.is_out_of_flow());
                first = false;
                match (
                    (moved && !out_of_flow) || boxless || relined,
                    parent.or_else(|| container(doc, n)),
                ) {
                    (true, Some(p)) => n = p,
                    _ => break,
                }
            }
            if self.changed.contains(&t) {
                changed.extend_from_slice(&out[from..]);
            }
        }
        self.old.clear();
        self.lines.clear();
        self.styled.clear();
        self.hard.clear();
        self.taken_nodes = self.changed.drain().collect();
        self.full = false;
        self.pan = Pan::Nothing;
        self.hovered.clear();
        self.epoch += 1;
        let waste = crate::surface::SHARED_RECT_PX;
        self.taken_changed = merge(changed, 16, 64, waste);
        merge(out, 16, 64, waste)
    }

    /// The damage the last `take` found for causes besides animation:
    /// mutated, restyled or hovered nodes, and the scrollbars.
    pub fn taken_changed(&self) -> &[Rect] {
        &self.taken_changed
    }

    /// The nodes behind [`Tracker::taken_changed`]: mutated, restyled or
    /// hovered.
    pub fn taken_nodes(&self) -> &[blitz_dom::NodeId] {
        &self.taken_nodes
    }

    pub fn clear(&mut self) {
        self.touched.clear();
        self.rects.clear();
        self.old.clear();
        self.lines.clear();
        self.changed.clear();
        self.styled.clear();
        self.hard.clear();
        self.restyles.clear();
        self.heard = false;
        self.taken_changed.clear();
        self.taken_nodes.clear();
        self.full = false;
        self.pan = Pan::Nothing;
        self.hovered.clear();
        self.epoch += 1;
    }
}

/// The root's overlay scrollbars (scroll.rs, `RootBar`), drawn over the
/// document as Blitz draws an element's. Worked out before a paint, which
/// moves the root's scroll to select a rectangle.
pub(crate) struct RootBars {
    shapes: Vec<Thumb>,
    scale: f64,
    /// Ink (SPEC §9.11), drawn under the bars.
    ink: Vec<crate::feedback::Stroke>,
}

/// A thumb, its colour, the track behind it (with `scrollbar-color`), and
/// the colour of its contrast edge (without).
struct Thumb {
    shape: kurbo::RoundedRect,
    color: Color,
    track: Option<(kurbo::Rect, Color)>,
    edge: Option<Color>,
}

impl RootBars {
    pub(crate) fn new(
        doc: &blitz_dom::BaseDocument,
        axes: u8,
        bar: &crate::scroll::RootBar,
        opacity: f32,
    ) -> RootBars {
        use crate::scroll::{Axis, root_thumb};
        use blitz_dom::node::ScrollbarColor;
        let scale = doc.viewport().scale_f64();
        let mut shapes = Vec::new();
        let root = doc.try_root_element();
        if opacity <= 0.0 || root.is_none() {
            return RootBars {
                shapes,
                scale,
                ink: Vec::new(),
            };
        }
        let dark = doc.viewport().color_scheme == blitz_traits::shell::ColorScheme::Dark;
        let (rest, hover, active, edge) = if dark {
            (
                Color::from_rgba8(214, 214, 214, 178),
                Color::from_rgba8(190, 190, 190, 222),
                Color::from_rgba8(172, 172, 172, 255),
                Color::from_rgba8(0, 0, 0, 102),
            )
        } else {
            (
                Color::from_rgba8(128, 128, 128, 178),
                Color::from_rgba8(152, 152, 152, 222),
                Color::from_rgba8(170, 170, 170, 255),
                Color::from_rgba8(255, 255, 255, 102),
            )
        };
        let srgb = |c: style::color::AbsoluteColor| {
            let c = c.to_color_space(style::color::ColorSpace::Srgb);
            Color::new([c.components.0, c.components.1, c.components.2, c.alpha])
        };
        // `scrollbar-color` on the root colours the viewport's.
        let custom = match root.map(|r| r.scrollbar_color()) {
            Some(ScrollbarColor::Colors { thumb, track }) => Some((srgb(thumb), srgb(track))),
            _ => None,
        };
        let vp = doc.viewport();
        let (w, h) = (vp.window_size.0 as f64, vp.window_size.1 as f64);
        for axis in [Axis::Y, Axis::X] {
            let Some(thumb) = root_thumb(doc, axes, axis) else {
                continue;
            };
            let rect = thumb.scale_from_origin(scale);
            let track = custom.map(|(_, track)| {
                let r = match axis {
                    Axis::X => kurbo::Rect::new(0.0, rect.y0, w, rect.y1),
                    Axis::Y => kurbo::Rect::new(rect.x0, 0.0, rect.x1, h),
                };
                (r, track.multiply_alpha(opacity))
            });
            let color = match custom {
                Some((thumb, _)) => thumb,
                None if bar.drag.is_some_and(|(a, _)| a == axis) => active,
                None if bar.hover == Some(axis) => hover,
                None => rest,
            };
            let radius = match axis {
                Axis::X => rect.height() / 2.0,
                Axis::Y => rect.width() / 2.0,
            };
            // A contrast edge on the default thumbs only: a document's
            // `scrollbar-color` is drawn exactly as given.
            let stroke = custom.is_none().then(|| edge.multiply_alpha(opacity));
            shapes.push(Thumb {
                shape: rect.to_rounded_rect(radius),
                color: color.multiply_alpha(opacity),
                track,
                edge: stroke,
            });
        }
        RootBars {
            shapes,
            scale,
            ink: Vec::new(),
        }
    }

    /// With `ink` drawn over the document, under the bars.
    pub(crate) fn over(mut self, ink: Vec<crate::feedback::Stroke>) -> RootBars {
        self.ink = ink;
        self
    }

    /// Paints them; `transform` maps device pixels of the surface into the
    /// scene.
    pub(crate) fn paint(&self, scene: &mut impl PaintScene, transform: Affine) {
        for ink in &self.ink {
            scene.push_clip_layer(Fill::NonZero, transform, &ink.clip);
            match ink.width {
                Some(width) => {
                    let line = Stroke::new(width)
                        .with_caps(kurbo::Cap::Round)
                        .with_join(kurbo::Join::Round);
                    scene.stroke(&line, transform, ink.color, None, &ink.path);
                }
                None => scene.fill(Fill::NonZero, transform, ink.color, None, &ink.path),
            }
            scene.pop_layer();
        }
        for t in &self.shapes {
            if let Some((r, c)) = t.track {
                scene.fill(Fill::NonZero, transform, c, None, &r);
            }
            scene.fill(Fill::NonZero, transform, t.color, None, &t.shape);
            if let Some(c) = t.edge {
                let s = self.scale;
                let r = t.shape.rect().inset(-s / 2.0);
                let radius = t.shape.radii().top_left - s / 2.0;
                scene.stroke(
                    &Stroke::new(s),
                    transform,
                    c,
                    None,
                    &r.to_rounded_rect(radius),
                );
            }
        }
    }
}

/// Where the root's scrollbars can paint along `axis`, in device pixels:
/// the strip along the surface's edge, for damage.
pub fn root_bar_strip(doc: &blitz_dom::BaseDocument, vertical: bool) -> DevRect {
    let vp = doc.viewport();
    let (w, h) = (vp.window_size.0 as f64, vp.window_size.1 as f64);
    let band = (14.0 * vp.scale_f64()).ceil();
    if vertical {
        DevRect {
            x0: (w - band).max(0.0),
            y0: 0.0,
            x1: w,
            y1: h,
        }
    } else {
        DevRect {
            x0: 0.0,
            y0: (h - band).max(0.0),
            x1: w,
            y1: h,
        }
    }
}

/// Where element `id`'s scrollbars can paint, in device pixels, for
/// damage: along each axis it shows one on, the strip its thumb moves in
/// (Blitz's `scrollbar_paint_areas`), within what clips the element.
/// Empty where they paint nothing. None where it cannot be told, and the
/// element's whole extent is the damage: its position is not known now,
/// or a filter on it or over it paints a pixel's change past the pixel.
pub fn bar_strips(
    doc: &blitz_dom::BaseDocument,
    id: blitz_dom::NodeId,
    scale: f64,
) -> Option<Vec<DevRect>> {
    if doc.get_node(id).is_none() {
        return Some(Vec::new());
    }
    if !intact(doc, id) || filtered(doc, id) {
        return None;
    }
    let bounds = doc.get_client_bounding_rect(id)?;
    let clip = clip_over(doc, id, scale)?;
    let mut strips = Vec::new();
    for area in doc.scrollbar_paint_areas(id).into_iter().flatten() {
        // A box is painted on whole device pixels: one more.
        let d = DevRect {
            x0: (bounds.x + area.x0) * scale - 1.0,
            y0: (bounds.y + area.y0) * scale - 1.0,
            x1: (bounds.x + area.x1) * scale + 1.0,
            y1: (bounds.y + area.y1) * scale + 1.0,
        };
        let d = transformed(doc, id, scale, d)?;
        let d = DevRect {
            x0: d.x0.max(clip.x0),
            y0: d.y0.max(clip.y0),
            x1: d.x1.min(clip.x1),
            y1: d.y1.min(clip.y1),
        };
        if d.x1 > d.x0 && d.y1 > d.y0 {
            strips.push(d);
        }
    }
    Some(strips)
}

/// Whether `id` or a box over it, by its parents or by the boxes that
/// place it, has a filter.
fn filtered(doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId) -> bool {
    let has = |n: &blitz_dom::Node| {
        n.primary_styles()
            .is_some_and(|s| !s.get_effects().filter.0.is_empty())
    };
    for by_parent in [true, false] {
        let mut cur = Some(id);
        for _ in 0..4096 {
            let Some(n) = cur.and_then(|c| doc.get_node(c)) else {
                break;
            };
            if has(n) {
                return true;
            }
            cur = if by_parent {
                n.parent
            } else {
                n.containing_block()
            };
        }
    }
    false
}

/// A rectangle that holds everything `id` can paint, in device pixels:
/// the border boxes of the boxes that clip it, each along the axes it
/// clips. Blitz paints a box inside the box that places it, and so inside
/// that one's clip, unless a `z-index` lifts it out to its stacking
/// context: no clip is counted from there up. None if a box's place
/// cannot be told.
fn clip_over(doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId, scale: f64) -> Option<DevRect> {
    use style::values::computed::Overflow;
    const FAR: f64 = 1.0e9;
    let mut clip = DevRect {
        x0: -FAR,
        y0: -FAR,
        x1: FAR,
        y1: FAR,
    };
    let root = doc.try_root_element().map(|r| r.id);
    let mut below = doc.get_node(id)?;
    for _ in 0..4096 {
        if below.z_index() != 0 {
            break;
        }
        let Some(over) = below.containing_block() else {
            break;
        };
        let node = doc.get_node(over)?;
        below = node;
        // The viewport's clip is the surface's edge.
        if Some(over) == root || doc.propagates_overflow_to_viewport(over) {
            continue;
        }
        let Some(style) = node.primary_styles() else {
            continue;
        };
        let (open_x, open_y) = (
            style.get_box().overflow_x == Overflow::Visible,
            style.get_box().overflow_y == Overflow::Visible,
        );
        if open_x && open_y {
            continue;
        }
        let r = doc.get_client_bounding_rect(over)?;
        let d = DevRect {
            x0: if open_x { -FAR } else { r.x * scale - 1.0 },
            y0: if open_y { -FAR } else { r.y * scale - 1.0 },
            x1: if open_x {
                FAR
            } else {
                (r.x + r.width) * scale + 1.0
            },
            y1: if open_y {
                FAR
            } else {
                (r.y + r.height) * scale + 1.0
            },
        };
        let d = transformed(doc, over, scale, d)?;
        clip = DevRect {
            x0: clip.x0.max(d.x0),
            y0: clip.y0.max(d.y0),
            x1: clip.x1.min(d.x1),
            y1: clip.y1.min(d.y1),
        };
    }
    Some(clip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_filters_in_forwarded_and_appended_layers() {
        let mut target = anyrender::Scene::new();
        let mut ink = Ink::default();
        let mut wrapper = Inked::new(&mut target, &mut ink);
        let rect = kurbo::Rect::new(0.0, 0.0, 10.0, 10.0);
        wrapper.push_layer(
            Fill::NonZero,
            BlendMode::default(),
            1.0,
            Affine::IDENTITY,
            &rect,
            None,
            None,
        );
        assert!(!wrapper.filtered);
        let mut fragment = anyrender::Scene::new();
        let filter = std::sync::Arc::new(anyrender::Filter::single(
            anyrender::filters::FilterEffect::blur(2.0),
        ));
        fragment.push_layer(
            Fill::NonZero,
            BlendMode::default(),
            1.0,
            Affine::IDENTITY,
            &rect,
            Some(filter),
            None,
        );
        wrapper.append_scene(fragment, Affine::IDENTITY);
        assert!(wrapper.filtered);
    }

    /// The merge as it was: start over after every union.
    #[test]
    fn scattered_sprites_stay_apart_and_overlaps_join() {
        let r = |x, y, w, h| Rect { x, y, w, h };
        // A grid of 40 px squares 10 px apart: near, but each union would
        // add more than the waste allowed, so none join.
        let grid: Vec<Rect> = (0..10)
            .flat_map(|i| (0..10).map(move |j| r(i * 50, j * 50, 40, 40)))
            .collect();
        assert_eq!(merge(grid.clone(), 16, usize::MAX, 300).len(), 100);
        // Without the limit they chain into one box.
        assert_eq!(
            merge(grid, 16, usize::MAX, u64::MAX),
            vec![r(0, 0, 490, 490)]
        );
        // A sprite's old and new places overlap: they join.
        assert_eq!(
            merge(
                vec![r(100, 100, 40, 40), r(104, 98, 40, 40)],
                16,
                usize::MAX,
                400
            ),
            vec![r(100, 98, 44, 42)]
        );
    }

    fn merge_restarting(mut rects: Vec<Rect>, slack: u32) -> Vec<Rect> {
        let union = |a: Rect, b: Rect| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Rect {
                x,
                y,
                w: (a.x + a.w).max(b.x + b.w) - x,
                h: (a.y + a.h).max(b.y + b.h) - y,
            }
        };
        let near = |a: &Rect, b: &Rect| {
            a.x <= b.x + b.w + slack
                && b.x <= a.x + a.w + slack
                && a.y <= b.y + b.h + slack
                && b.y <= a.y + a.h + slack
        };
        let mut changed = true;
        while changed {
            changed = false;
            'outer: for i in 0..rects.len() {
                for j in i + 1..rects.len() {
                    if near(&rects[i], &rects[j]) {
                        rects[i] = union(rects[i], rects[j]);
                        rects.swap_remove(j);
                        changed = true;
                        break 'outer;
                    }
                }
            }
        }
        rects
    }

    #[test]
    fn a_space_draws_nothing_and_a_letter_does() {
        use skrifa::MetadataProvider;
        let bytes = blitz_dom::decode_font_bytes(include_bytes!(
            "../fonts/AdwaitaMonoNerdFontPropo-Regular.woff2"
        ))
        .into_owned();
        let font = FontData::new(peniko::Blob::new(std::sync::Arc::new(bytes)), 0);
        let face = skrifa::FontRef::from_index(font.data.data(), 0).unwrap();
        let glyph = |c| face.charmap().map(c).unwrap().to_u32();
        let mut ink = Ink::default();
        for (c, inked) in [
            (' ', false),
            ('\u{a0}', false),
            ('A', true),
            ('.', true),
            ('│', true),
        ] {
            assert_eq!(ink.of(&font, glyph(c)), inked, "{c:?}");
            // Asked again, from the map.
            assert_eq!(ink.of(&font, glyph(c)), inked, "{c:?}");
        }
    }

    #[test]
    fn merge_ends_where_restarting_did() {
        // Scattered rectangles, some chains of near ones: the same set of
        // rectangles comes out, in some order.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as u32
        };
        for round in 0..300 {
            let n = 1 + round % 60;
            let rects: Vec<Rect> = (0..n)
                .map(|_| Rect {
                    x: next(2000),
                    y: next(1200),
                    w: 1 + next(200),
                    h: 1 + next(120),
                })
                .collect();
            let key = |r: &Rect| (r.x, r.y, r.w, r.h);
            let mut got = merge(rects.clone(), 16, usize::MAX, u64::MAX);
            let mut want = merge_restarting(rects, 16);
            got.sort_by_key(key);
            want.sort_by_key(key);
            assert_eq!(
                got.iter().map(key).collect::<Vec<_>>(),
                want.iter().map(key).collect::<Vec<_>>(),
                "round {round}"
            );
        }
    }
}
