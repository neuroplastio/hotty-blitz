//! A single translated paint group. All geometry is in device pixels at
//! the scale of the backing. Input and the presenter share the same pose.

mod binding;
mod paint;
#[cfg(test)]
mod tests;

use super::{Frame, Renderers, Surface};
use crate::Rect;
use crate::scroll::{self, Scroller};
use blitz_dom::NodeId;
use kurbo::Affine;
use std::sync::atomic::{AtomicU64, Ordering};

/// Device pixels of prepaint on each edge. Beyond this the first slice
/// switches back to the full-frame renderer at the requested position.
const MARGIN: u32 = 128;

/// A fresh group includes all three backings. After promotion a pose has
/// no pixel payload and a tile update borrows just the moving run.
pub(crate) enum LayerContent<'a> {
    Promote {
        below: &'a Frame,
        moving: &'a Frame,
        above: &'a Frame,
    },
    Pose,
    Tiles {
        moving: &'a Frame,
        damage: &'a [Rect],
    },
}

pub(crate) struct LayerUpdate<'a> {
    pub generation: u64,
    pub sequence: u64,
    pub origin: (i32, i32),
    pub offset: (i32, i32),
    pub clip: Rect,
    pub content: LayerContent<'a>,
}

pub(crate) type Presenter<'a> = dyn FnMut(&str, LayerUpdate<'_>) -> bool + 'a;

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub(super) struct Presentation {
    scene: Option<Scene>,
    change: Change,
    /// Retry after this hold ends or changes, not on every ineligible move.
    declined: Option<NodeId>,
    /// A mutation of the stationary content requires a complete flat
    /// publication. Subsequent motion can start a new generation.
    retry_after_flat: bool,
}

#[derive(Default, PartialEq, Eq)]
enum Change {
    #[default]
    Pose,
    Tiles,
    TilesResolved,
    Document,
}

impl Presentation {
    pub(super) fn document_changed(&mut self) {
        self.change = Change::Document;
    }
}

pub(super) struct Scene {
    binding: binding::Binding,
    backing: paint::Backing,
    viewport: NodeId,
    margin: u32,
    generation: u64,
    sequence: u64,
    /// The resolved transform at raster time, including the program's camera.
    base: Option<Affine>,
    /// Translation relative to that raster, in surface device pixels.
    offset: (i32, i32),
}

fn declined<T>(reason: &'static str) -> Option<T> {
    crate::trace::instant(
        "blitz.feedback.decline",
        &[("reason", crate::trace::Arg::S(reason))],
    );
    None
}

impl Scene {
    pub(super) fn promote(
        surface: &Surface,
        renderers: &mut Renderers,
        viewport: NodeId,
        margin: u32,
    ) -> Option<Self> {
        let doc = &surface.doc;
        if surface.inking() || surface.unseen || !surface.placed {
            return declined("visibility-or-ink");
        }
        // The root scrollbar is painted separately after the Blitz scene.
        // A surface with one keeps its regular frame until it can be retained too.
        if scroll::state(doc, Scroller::Viewport, surface.scroll_axes).1 != (0.0, 0.0) {
            return declined("root-scrollbar");
        }
        let binding = binding::Binding::resolve(doc, viewport).or_else(|| declined("binding"))?;
        let mover = doc.get_node(binding.mover)?;
        let base = mover.transform().as_deref().copied();
        // Pose offsets are in the surface's axes. A transformed ancestor
        // could turn, scale or reflect them before they reach the screen.
        let mut ancestor = mover.parent;
        while let Some(id) = ancestor {
            let node = doc.get_node(id)?;
            if node
                .transform()
                .as_deref()
                .is_some_and(|t| *t != Affine::IDENTITY)
            {
                return None;
            }
            ancestor = node.parent;
        }
        let size = (surface.frame.width, surface.frame.height);
        let backing = paint::raster(
            doc,
            renderers,
            binding.mover,
            f64::from(surface.viewport.2),
            size,
            margin,
        )
        .or_else(|| declined("paint"))?;
        Some(Self {
            binding,
            backing,
            viewport,
            margin,
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            sequence: 1,
            base,
            offset: (0, 0),
        })
    }

    fn covers(&self, (dx, dy): (i32, i32)) -> bool {
        let clip = self.backing.clip;
        let (ox, oy) = self.backing.origin;
        let x = i64::from(ox) + i64::from(dx);
        let y = i64::from(oy) + i64::from(dy);
        x <= i64::from(clip.x)
            && y <= i64::from(clip.y)
            && x + i64::from(self.backing.moving_size.0) >= i64::from(clip.x) + i64::from(clip.w)
            && y + i64::from(self.backing.moving_size.1) >= i64::from(clip.y) + i64::from(clip.h)
    }

    /// Publish this offset only on success. A miss leaves the previous pose
    /// intact until the caller can replace the whole scene.
    pub(super) fn translate(&mut self, surface: &mut Surface, offset: (i32, i32)) -> bool {
        if !self.covers(offset) {
            return false;
        }
        if !self.set_transform(surface, offset) {
            return false;
        }
        if self.offset != offset {
            self.offset = offset;
            self.sequence += 1;
        }
        true
    }

    fn set_transform(&self, surface: &mut Surface, offset: (i32, i32)) -> bool {
        let Some(node) = surface.doc.get_node_mut(self.binding.mover) else {
            return false;
        };
        // Blitz hit-tests the stationary siblings and the ancestor clip in
        // paint order, then inverts this matrix when descending into the
        // mover. This also covers pointer-events overrides on descendants.
        let t = if offset == (0, 0) {
            self.base
        } else {
            Some(
                Affine::translate((f64::from(offset.0), f64::from(offset.1)))
                    * self.base.unwrap_or(Affine::IDENTITY),
            )
        };
        match (node.transform_mut().as_deref_mut(), t) {
            (Some(current), Some(next)) => *current = next,
            _ => *node.transform_mut() = t.map(Box::new),
        }
        true
    }

    /// Restore the resolved camera before a document mutation or another
    /// layout can reuse the node ID or compute a new transform of its own.
    pub(super) fn restore(&mut self, surface: &mut Surface) {
        self.set_transform(surface, (0, 0));
        self.offset = (0, 0);
    }

    /// The caller has applied a document change and resolved it with the
    /// host properties at their raster-time values. Recheck the binding and
    /// paint order before reusing the stationary runs. The current pose is
    /// held across the entire update, including an unchanged moving texture.
    pub(super) fn repaint(
        &mut self,
        surface: &mut Surface,
        renderers: &mut Renderers,
    ) -> Option<Vec<Rect>> {
        let binding = binding::Binding::resolve(&surface.doc, self.viewport)?;
        if binding != self.binding {
            return None;
        }
        self.set_transform(surface, (0, 0)).then_some(())?;
        let dirty = self.backing.repaint(
            &surface.doc,
            renderers,
            self.binding.mover,
            f64::from(surface.viewport.2),
            (surface.frame.width, surface.frame.height),
            self.margin,
        );
        self.set_transform(surface, self.offset).then_some(())?;
        if dirty.as_ref().is_some_and(|rects| !rects.is_empty()) {
            self.sequence += 1;
        }
        dirty
    }

    fn update<'a>(&'a self, content: LayerContent<'a>) -> LayerUpdate<'a> {
        LayerUpdate {
            generation: self.generation,
            sequence: self.sequence,
            origin: self.backing.origin,
            offset: self.offset,
            clip: self.backing.clip,
            content,
        }
    }

    fn promotion(&self) -> LayerUpdate<'_> {
        self.update(LayerContent::Promote {
            below: &self.backing.below,
            moving: &self.backing.moving,
            above: &self.backing.above,
        })
    }
}

impl Surface {
    pub(super) fn resolve_layer_input(&mut self) -> bool {
        if self.layers.scene.is_none() || self.redeliver {
            return false;
        }
        match self.layers.change {
            Change::Pose => self.damage.is_empty(),
            Change::TilesResolved => true,
            Change::Document => false,
            Change::Tiles => {
                // Input can follow an insertion before the next presentation.
                // Resolve new hits at the raster basis and reapply the live
                // pose. The pending texture damage stays with the next frame.
                let scene = self.layers.scene.take().unwrap();
                scene.set_transform(self, (0, 0));
                self.resolve();
                let valid = binding::Binding::resolve(&self.doc, scene.viewport).as_ref()
                    == Some(&scene.binding)
                    && scene.set_transform(self, scene.offset);
                self.layers.scene = Some(scene);
                if valid {
                    self.layers.change = Change::TilesResolved;
                }
                valid
            }
        }
    }

    /// A semantic read, unsupported pose or unrelated invalidation needs
    /// the real host properties again. Stage 1 drops the split when it
    /// publishes the resulting complete frame.
    pub(crate) fn materialize_layer(&mut self) {
        let Some(mut scene) = self.layers.scene.take() else {
            return;
        };
        scene.restore(self);
        self.layers.declined = Some(scene.viewport);
        self.feedback
            .show(&mut self.doc, &mut self.damage, self.viewport.2.into());
        self.damage.full = true;
        self.redeliver = true;
        self.set_dirty();
    }

    /// Called after a hold update, before writing feedback into the DOM.
    pub(super) fn move_feedback_layer(&mut self) -> bool {
        if self.layers.scene.is_none() {
            if self.feedback.parts.is_empty() {
                self.layers.declined = None;
            }
            return false;
        }
        let Some((viewport, travel)) = self.feedback.layer_travel(&self.doc) else {
            self.materialize_layer();
            return false;
        };
        let mut scene = self.layers.scene.take().unwrap();
        let offset = scene
            .binding
            .translation(travel, self.viewport.2.into())
            .and_then(|[x, y]| Some((i32::try_from(x).ok()?, i32::try_from(y).ok()?)));
        let changed = offset != Some(scene.offset);
        let applied = scene.viewport == viewport
            && self.layers.change != Change::Document
            && offset.is_some_and(|p| scene.translate(self, p));
        self.layers.scene = Some(scene);
        if applied {
            self.dirty |= changed;
        } else {
            self.materialize_layer();
        }
        applied
    }

    /// While applying a tile insertion the document must retain the
    /// original raster basis. Any other delta can replace the mover or
    /// change its camera, so materialize before it touches the DOM.
    pub(super) fn begin_layer_delta(&mut self, ops: &[hotty::Op]) -> Option<Scene> {
        let scene = self.layers.scene.as_ref()?;
        if self.layers.change == Change::Document
            || self.redeliver
            || !ops.iter().all(|op| {
                if !matches!(op.op.as_str(), "append" | "prepend" | "before" | "after") {
                    return false;
                }
                let target = self.doc.get_element_by_id(&op.target);
                let mut inside = if matches!(op.op.as_str(), "before" | "after") {
                    target.and_then(|id| self.doc.get_node(id)?.parent)
                } else {
                    target
                };
                while let Some(id) = inside {
                    if id == scene.binding.mover {
                        return true;
                    }
                    inside = self.doc.get_node(id).and_then(|n| n.parent);
                }
                false
            })
        {
            self.layers.retry_after_flat = true;
            self.materialize_layer();
            return None;
        }
        let scene = self.layers.scene.take()?;
        scene.set_transform(self, (0, 0));
        Some(scene)
    }

    pub(super) fn end_layer_delta(&mut self, scene: Option<Scene>) {
        self.set_dirty();
        if let Some(scene) = scene {
            self.layers.scene = Some(scene);
            self.layers.change = Change::Tiles;
        }
        self.show_feedback();
    }

    pub(crate) fn has_feedback_scene(&self) -> bool {
        self.layers.scene.is_some()
    }

    pub(crate) fn feedback_flat_published(&mut self) {
        if std::mem::take(&mut self.layers.retry_after_flat) {
            self.layers.declined = None;
        }
    }

    pub(crate) fn can_offer_feedback(&self) -> bool {
        let candidate = self.layers.declined.is_none()
            && self.feedback.parts.len() == 1
            && !self.handed
            && self.playing.is_empty();
        if !candidate && !self.feedback.parts.is_empty() && self.layers.declined.is_none() {
            crate::trace::instant(
                "blitz.feedback.ineligible",
                &[
                    (
                        "parts",
                        crate::trace::Arg::U(self.feedback.parts.len() as u64),
                    ),
                    ("playing", crate::trace::Arg::U(self.playing.len() as u64)),
                    ("handed", crate::trace::Arg::U(self.handed as u64)),
                ],
            );
        }
        candidate
    }

    /// Try a presentation that can reuse the retained backing. A decline
    /// or a change that cannot be isolated falls through to a full paint.
    pub(crate) fn present_feedback(
        &mut self,
        renderers: &mut Renderers,
        scrolling: bool,
        present: &mut dyn FnMut(LayerUpdate<'_>) -> bool,
    ) -> bool {
        if self.redeliver || self.unseen || self.layers.change == Change::Document {
            self.materialize_layer();
            return false;
        }
        let Some(mut scene) = self.layers.scene.take() else {
            return false;
        };
        let damage = if matches!(self.layers.change, Change::Tiles | Change::TilesResolved) {
            // Scene is detached during resolve. Its raster-time properties
            // are still in the document, while the live pose stays visible.
            if self.layers.change == Change::Tiles {
                scene.set_transform(self, (0, 0));
                self.resolve();
            }
            scene.repaint(self, renderers)
        } else if self.damage.is_empty() {
            Some(Vec::new())
        } else {
            None
        };
        let accepted = damage.is_some_and(|rects| {
            let content = if rects.is_empty() {
                LayerContent::Pose
            } else {
                LayerContent::Tiles {
                    moving: &scene.backing.moving,
                    damage: &rects,
                }
            };
            present(scene.update(content))
        });
        self.layers.scene = Some(scene);
        if !accepted {
            self.materialize_layer();
            return false;
        }
        self.find_view(scrolling);
        self.damage.clear();
        self.dirty = false;
        self.layers.change = Change::Pose;
        true
    }

    /// Called immediately after an ordinary paint and before its pixels are
    /// delivered. Declining the offer delivers that paint through stage 1.
    pub(crate) fn offer_feedback(
        &mut self,
        renderers: &mut Renderers,
        present: &mut dyn FnMut(LayerUpdate<'_>) -> bool,
    ) -> bool {
        crate::trace::instant(
            "blitz.feedback.offer",
            &[
                (
                    "animation",
                    crate::trace::Arg::U(self.doc.has_active_animations() as u64),
                ),
                ("pipe", crate::trace::Arg::U(self.pipe_pending() as u64)),
            ],
        );
        let Some((viewport, _)) = self.feedback.layer_travel(&self.doc) else {
            self.layers.declined = None;
            return false;
        };
        if self.layers.declined == Some(viewport)
            || self.doc.has_active_animations()
            || !self.playing.is_empty()
            || self.pipe_pending()
            || self.handed
        {
            return false;
        }
        if let Some(scene) = Scene::promote(self, renderers, viewport, MARGIN) {
            if present(scene.promotion()) {
                self.layers.scene = Some(scene);
                self.layers.change = Change::Pose;
                return true;
            }
            crate::trace::instant(
                "blitz.feedback.decline",
                &[("reason", crate::trace::Arg::S("presenter"))],
            );
        }
        self.layers.declined = Some(viewport);
        false
    }
}
