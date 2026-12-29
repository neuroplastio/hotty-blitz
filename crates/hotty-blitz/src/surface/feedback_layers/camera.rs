//! Retain a clipped zoomable stacking context during direct manipulation.
//! Style changes nominate a mover. Compare actual draw commands at the
//! original transform, then restore the document before input can see it.
use super::{
    Affine, Draw, LayerContent, LayerUpdate, NEXT_GENERATION, NodeId, Ordering, Rect, Renderers,
    Surface, has_identity_ancestors, paint,
};
use crate::{
    Frame,
    rec::{Partition, Run},
};
use kurbo::Rect as Box2;
use std::time::{Duration, Instant};

pub(super) struct Camera {
    id: NodeId,
    base: Affine,
    commands: Partition,
    generation: u64,
    sequence: u64,
    world: Vec<Tile>,
    below: Background,
    above: [Image; 2],
    settle: Instant,
}
struct Image {
    pixels: Frame,
    bounds: Box2,
}
impl Image {
    fn new(rs: &mut Renderers, p: &Partition, run: Run, bounds: Box2, rev: u64) -> Self {
        let mut pixels = paint::backing_frame(rs, p, run, bounds);
        pixels.generation = rev;
        Self { pixels, bounds }
    }
    fn draw(&self, key: u64, t: Affine, clip: Rect) -> Option<Draw<'_>> {
        if self.pixels.width == 0 {
            return None;
        }
        let r = t.transform_rect_bbox(self.bounds);
        Some(Draw {
            key,
            frame: Some(&self.pixels),
            dest: [
                r.x0 as f32,
                r.y0 as f32,
                r.width() as f32,
                r.height() as f32,
            ],
            clip,
            alpha: 1.,
            cells: [0; 4],
            shot: 0,
        })
    }
}

// Raster only visible tiles at the reference scale. A pixel of overlap
// supplies the linear sampler on each side of an edge. Adjacent clips
// round the same edge once, so translucent cards never double blend.
struct Tile {
    bounds: Box2,
    image: Option<Image>,
}
impl Tile {
    fn grid(area: Box2) -> Vec<Self> {
        let mut tiles = Vec::new();
        let mut y = area.y0;
        while y < area.y1 {
            let mut x = area.x0;
            while x < area.x1 {
                tiles.push(Self {
                    bounds: Box2::new(x, y, (x + 512.).min(area.x1), (y + 512.).min(area.y1)),
                    image: None,
                });
                x += 512.;
            }
            y += 512.;
        }
        tiles
    }
    fn draw(
        &mut self,
        rs: &mut Renderers,
        p: &Partition,
        rev: u64,
        key: u64,
        t: Affine,
    ) -> Option<Draw<'_>> {
        let r = t.transform_rect_bbox(self.bounds).round().intersect(p.clip);
        if r.is_zero_area() {
            return None;
        }
        let clip = Rect {
            x: r.x0 as u32,
            y: r.y0 as u32,
            w: r.width() as u32,
            h: r.height() as u32,
        };
        let image = self.image.get_or_insert_with(|| {
            Image::new(rs, p, Run::Moving, self.bounds.inflate(1., 1.), rev)
        });
        image.draw(key, t, clip)
    }
}

struct Background {
    image: Image,
    repeat: bool,
}
impl Background {
    fn new(rs: &mut Renderers, p: &Partition, rev: u64) -> Self {
        let block = p.camera_repeat();
        let bounds = block.unwrap_or(p.clip);
        let mut pixels = if block.is_some() {
            paint::block(rs, p, bounds)
        } else {
            paint::backing_frame(rs, p, Run::Below, bounds)
        };
        pixels.generation = rev;
        Self {
            image: Image { pixels, bounds },
            repeat: block.is_some(),
        }
    }
    fn draws<'a>(&'a self, clip: Rect, draws: &mut Vec<Draw<'a>>) {
        if !self.repeat {
            draws.extend(self.image.draw(1, Affine::IDENTITY, clip));
            return;
        }
        let r = self.image.bounds;
        let mut y = r.y0 - r.height();
        while y < f64::from(clip.h) {
            let mut x = r.x0 - r.width();
            while x < f64::from(clip.w) {
                let x1 = (x + r.width()).round();
                let y1 = (y + r.height()).round();
                draws.push(Draw {
                    key: 1,
                    frame: Some(&self.image.pixels),
                    dest: [
                        x.round() as f32,
                        y.round() as f32,
                        (x1 - x.round()) as f32,
                        (y1 - y.round()) as f32,
                    ],
                    clip,
                    alpha: 1.,
                    cells: [0; 4],
                    shot: 0,
                });
                x += r.width();
            }
            y += r.height();
        }
    }
}
impl Surface {
    pub(crate) fn note_camera(&mut self, ops: &[hotty::Op]) {
        self.layers.zoom = None;
        let mut target = None;
        for op in ops {
            if op.op == "attr"
                && op.key == "style"
                && op
                    .value
                    .as_deref()
                    .is_some_and(|s| s.contains("translate") && s.contains("scale("))
            {
                if target.is_some() {
                    return;
                }
                target = self.doc.get_element_by_id(&op.target);
            }
        }
        self.layers.zoom = target;
    }
    pub(crate) fn camera_due(&self) -> Option<Instant> {
        self.layers.camera.as_ref().map(|c| c.settle)
    }
    fn camera_transform(&self, id: NodeId) -> Option<Affine> {
        if !has_identity_ancestors(&self.doc, id) {
            return None;
        }
        let node = self.doc.get_node(id)?;
        let pos = self.doc.get_client_bounding_rect(id)?;
        if pos.x != 0. || pos.y != 0. {
            return None;
        }
        let mut parent = node.parent;
        while let Some(p) = parent {
            let n = self.doc.get_node(p)?;
            if n.primary_styles()
                .is_some_and(|s| super::super::pan::has_effects(&s))
            {
                return None;
            }
            parent = n.parent;
        }
        let t = node.transform().as_deref().copied()?;
        let [a, b, c, d, x, y] = t.as_coeffs();
        (a == d
            && b == 0.
            && c == 0.
            && (0.01..=100.).contains(&a)
            && x.is_finite()
            && y.is_finite())
        .then_some(t)
    }
    pub(crate) fn present_camera(
        &mut self,
        rs: &mut Renderers,
        scrolling: bool,
        present: &mut dyn FnMut(LayerUpdate<'_>) -> bool,
    ) -> bool {
        let Some(id) = self.layers.zoom.take() else {
            return false;
        };
        if !self.dirty
            || self.banded()
            || self.redeliver
            || self.unseen
            || self.has_feedback_scene()
            || self.layers.pair.is_some()
            || self.handed
            || !self.playing.is_empty()
            || !self.feedback.parts.is_empty()
            || self.pipe_pending()
            || self.inking()
            || std::env::var_os("HOTTY_CAMERA_LAYERS").is_some_and(|v| v == "0")
        {
            return false;
        }
        self.resolve();
        if self.fit.is_some()
            || self.doc.has_pending_critical_resources()
            || self.doc.has_active_animations()
        {
            return false;
        }
        let Some(t) = self.camera_transform(id) else {
            return false;
        };
        let size = (self.frame.width, self.frame.height);
        let (w, h) = size;
        let view = paint::viewport(size);
        let margin = w.max(h).div_ceil(2);
        let area = view.inflate(f64::from(w.div_ceil(2)), f64::from(h.div_ceil(2)));
        if w == 0
            || h == 0
            || w.max(h) > 16384
            || (area.area() + 2. * view.area()) * 4. > 128. * 1024. * 1024.
        {
            return false;
        }
        let base = self.layers.camera.as_ref().map_or(t, |c| c.base);
        let transform = t * base.inverse();
        if !transform.transform_rect_bbox(area).contains_rect(view)
            || transform.as_coeffs()[0] > 1.8
        {
            return false;
        }
        let set = |s: &mut Surface, v| {
            *s.doc
                .get_node_mut(id)
                .unwrap()
                .transform_mut()
                .as_deref_mut()
                .unwrap() = v
        };
        set(self, base);
        let record = paint::record(&self.doc, rs, id, f64::from(self.viewport.2), size, margin);
        set(self, t);
        let Some(p) = record else {
            return false;
        };
        if p.clip != view || !p.camera_safe() || !p.has_ink(Run::Moving, area) {
            return false;
        }
        let settle = Instant::now() + Duration::from_millis(120);
        let c = if let Some(c) = self.layers.camera.as_mut() {
            if c.id != id || !p.same_fixed_clip(&c.commands) {
                return false;
            }
            c.sequence += 1;
            if !p.same_run(&c.commands, Run::Moving) {
                let changes = p.changes(&c.commands, Run::Moving);
                for tile in &mut c.world {
                    if tile.image.is_some()
                        && p.tile_changed(&c.commands, &changes, tile.bounds.inflate(1., 1.))
                    {
                        tile.image = None;
                    }
                }
            }
            if !p.same_run(&c.commands, Run::Below) {
                if c.below.repeat
                    && let Some(bounds) = p.camera_repeat()
                    && p.same_pattern(&c.commands)
                    && (bounds.width() - c.below.image.bounds.width()).abs() < 1e-6
                    && (bounds.height() - c.below.image.bounds.height()).abs() < 1e-6
                {
                    c.below.image.bounds = bounds;
                } else {
                    c.below = Background::new(rs, &p, c.sequence);
                }
            }
            if !p.same_run(&c.commands, Run::Above) {
                let changes = p.changes(&c.commands, Run::Above);
                let damage = p
                    .stationary_change_bounds(changes.0)
                    .into_iter()
                    .chain(c.commands.stationary_change_bounds(changes.1))
                    .collect::<Vec<_>>();
                for (i, b) in p.camera_chrome().into_iter().enumerate() {
                    if c.above[i].bounds != b
                        || damage.iter().any(|d| !d.intersect(b).is_zero_area())
                    {
                        c.above[i] = Image::new(rs, &p, Run::Above, b, c.sequence);
                    }
                }
            }
            c.commands = p;
            c.settle = settle;
            c
        } else {
            self.layers.camera.insert(Box::new(Camera {
                id,
                base,
                generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
                sequence: 1,
                below: Background::new(rs, &p, 1),
                world: Tile::grid(area),
                above: p
                    .camera_chrome()
                    .map(|b| Image::new(rs, &p, Run::Above, b, 1)),
                commands: p,
                settle,
            }))
        };
        let clip = Rect { x: 0, y: 0, w, h };
        let mut draws = Vec::new();
        c.below.draws(clip, &mut draws);
        for (i, tile) in c.world.iter_mut().enumerate() {
            draws.extend(tile.draw(rs, &c.commands, c.sequence, 5 + i as u64, transform));
        }
        for (i, image) in c.above.iter().enumerate() {
            draws.extend(image.draw(i as u64 + 3, Affine::IDENTITY, clip));
        }
        if !present(LayerUpdate {
            generation: c.generation,
            sequence: c.sequence,
            clip,
            origin: (0, 0),
            offset: (0, 0),
            panes: None,
            content: LayerContent::Views {
                needs: 0,
                ground: [0; 4],
                draws,
            },
        }) {
            return false;
        }
        self.find_view(scrolling);
        self.dirty = false;
        // The embedder took it: its picture is of this render.
        self.drawn = self.asked;
        self.damage.clear();
        true
    }
}
