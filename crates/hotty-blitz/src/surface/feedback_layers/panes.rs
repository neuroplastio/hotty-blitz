//! A pair of clipped sibling panes can share the three feedback textures.
//! Style deltas are only a hint. Check the actual resolved geometry and
//! compare paint commands at the origin before reusing either texture.
use super::{
    Affine, LayerContent, LayerUpdate, NEXT_GENERATION, NodeId, Ordering, Rect, Renderers, Surface,
    declined, has_identity_ancestors, paint,
};
use crate::rec::{Partition, Run};
use style::values::computed::Overflow;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct Pane {
    pub x: f32,
    pub y: f32,
}

pub(super) struct Pair {
    commands: Partition,
    ids: [NodeId; 2],
    generation: u64,
    sequence: u64,
}

impl Surface {
    pub(crate) fn note_panes(&mut self, ops: &[hotty::Op]) {
        self.layers.candidates = None;
        let [a, b] = ops else { return };
        if [a, b].iter().all(|op| {
            op.op == "attr"
                && op.key == "style"
                && op.value.as_deref().is_some_and(|s| s.contains("translate"))
        }) && let Some(a) = self.doc.get_element_by_id(&a.target)
            && let Some(b) = self.doc.get_element_by_id(&b.target)
            && a != b
        {
            self.layers.candidates = Some([a, b]);
        }
    }

    pub(crate) fn drop_panes(&mut self) {
        self.layers.candidates = None;
        self.layers.zoom = None;
        let camera = self.layers.camera.take();
        if self.layers.pair.take().is_some() || camera.is_some() {
            // The flat cache still holds the frame from before promotion.
            self.damage.full = true;
            self.redeliver = true;
            self.set_dirty();
        }
    }

    fn pane_transform(&self, id: NodeId, scale: f64, view: kurbo::Rect) -> Option<Affine> {
        let node = self.doc.get_node(id)?;
        let style = node.primary_styles()?;
        let hidden = |v| matches!(v, Overflow::Hidden | Overflow::Clip);
        let r = self.doc.get_client_bounding_rect(id)?;
        if !hidden(style.get_box().overflow_x)
            || !hidden(style.get_box().overflow_y)
            || !style.get_effects().box_shadow.0.is_empty()
            || !has_identity_ancestors(&self.doc, id)
            || r.x != 0.
            || r.y != 0.
            || (r.width * scale - view.width()).abs() > 0.01
            || (r.height * scale - view.height()).abs() > 0.01
        {
            return declined("pane-geometry");
        }
        // Unlike layout bounds, Blitz's transform is already in device pixels.
        let t = node.transform().as_deref().copied()?;
        let [a, b, c, d, x, y] = t.as_coeffs();
        if [a, b, c, d] != [1., 0., 0., 1.]
            || !(x.abs() <= view.width() && y.abs() <= view.height())
        {
            return declined("pane-transform");
        }
        Some(t)
    }

    fn pane_commands(
        &mut self,
        ids: [NodeId; 2],
        renderers: &mut Renderers,
    ) -> Option<([Pane; 2], Partition, Partition)> {
        let size = (self.frame.width, self.frame.height);
        let view = paint::viewport(size);
        let scale = f64::from(self.viewport.2);
        // Budget all three RGBA8 backings together before rasterization.
        if u64::from(size.0) * u64::from(size.1) > (128 << 20) / 12
            || size.0.max(size.1) > u16::MAX.into()
            || self.doc.get_node(ids[0])?.parent != self.doc.get_node(ids[1])?.parent
        {
            return declined("pane-size-or-parent");
        }
        // Blitz can fold an ancestor's opacity into individual draws,
        // so the absence of a shared layer command alone isn't enough.
        let mut ancestor = self.doc.get_node(ids[0])?.parent;
        while let Some(id) = ancestor {
            let node = self.doc.get_node(id)?;
            if node
                .primary_styles()
                .is_some_and(|s| super::super::pan::has_effects(&s))
            {
                return declined("pane-ancestor-effect");
            }
            ancestor = node.parent;
        }
        let transforms = [
            self.pane_transform(ids[0], scale, view)?,
            self.pane_transform(ids[1], scale, view)?,
        ];
        let poses = transforms.map(|t| {
            let [_, _, _, _, x, y] = t.as_coeffs();
            Pane {
                x: x as f32,
                y: y as f32,
            }
        });
        // Keep both stacking contexts, including the off-screen one.
        // Restore the live transforms before any return, even on a decline.
        let set = |s: &mut Surface, id, t| {
            *s.doc
                .get_node_mut(id)
                .unwrap()
                .transform_mut()
                .as_deref_mut()
                .unwrap() = t;
        };
        for id in ids {
            set(self, id, Affine::IDENTITY);
        }
        let [a, b] = ids.map(|id| paint::record(&self.doc, renderers, id, scale, size, 0));
        for (id, t) in ids.into_iter().zip(transforms) {
            set(self, id, t);
        }
        let (a, b) = (a?, b?);
        if a.clip != view
            || !a.followed_by(&b)
            || b.has_ink(Run::Above, view)
            || a.filtered(Run::Moving)
            || b.filtered(Run::Moving)
            || !a.has_ink(Run::Moving, view)
            || !b.has_ink(Run::Moving, view)
        {
            return declined("pane-paint-order");
        }
        Some((poses, a, b))
    }

    pub(crate) fn present_panes(
        &mut self,
        renderers: &mut Renderers,
        scrolling: bool,
        present: &mut dyn FnMut(LayerUpdate<'_>) -> bool,
    ) -> bool {
        let Some(ids) = self.layers.candidates.take() else {
            return false;
        };
        if self.layers.camera.is_some()
            || self.banded()
            || !self.dirty
            || self.redeliver
            || self.unseen
            || self.has_feedback_scene()
            || self.handed
            || !self.playing.is_empty()
            || !self.feedback.parts.is_empty()
            || self.pipe_pending()
            || self.inking()
        {
            return false;
        }
        self.resolve();
        if self.doc.has_active_animations() {
            return false;
        }
        let Some((poses, a, b)) = self.pane_commands(ids, renderers) else {
            return false;
        };
        let clip = Rect {
            x: 0,
            y: 0,
            w: self.frame.width,
            h: self.frame.height,
        };
        let mut send = |generation, sequence, content| {
            present(LayerUpdate {
                generation,
                sequence,
                clip,
                origin: (0, 0),
                offset: (0, 0),
                panes: Some(poses),
                content,
            })
        };
        if let Some(pair) = self.layers.pair.as_mut() {
            if pair.ids != ids
                || !a.same_fixed_clip(&pair.commands)
                || ![Run::Below, Run::Moving, Run::Above]
                    .into_iter()
                    .all(|run| a.same_run(&pair.commands, run))
            {
                return false;
            }
            pair.sequence += 1;
            if !send(pair.generation, pair.sequence, LayerContent::Pose) {
                return false;
            }
        } else {
            let view = a.clip;
            let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
            if !send(
                generation,
                1,
                LayerContent::Promote {
                    below: &paint::backing_frame(renderers, &a, Run::Below, view),
                    moving: &paint::backing_frame(renderers, &a, Run::Moving, view),
                    above: &paint::backing_frame(renderers, &b, Run::Moving, view),
                },
            ) {
                return false;
            }
            self.layers.pair = Some(Box::new(Pair {
                commands: a,
                ids,
                generation,
                sequence: 1,
            }));
        }
        self.find_view(scrolling);
        self.dirty = false;
        // The embedder took it: its picture is of this render.
        self.drawn = self.asked;
        self.damage.clear();
        true
    }
}
