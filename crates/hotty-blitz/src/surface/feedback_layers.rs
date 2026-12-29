//! A single translated paint group. All geometry is in device pixels at
//! the scale of the backing. Input and the presenter share the same pose.

mod binding;
mod camera;
mod panes;
pub(crate) use panes::Pane;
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
    Views {
        /// The mark (`Host::cells_mark`) of the cells it belongs to: until
        /// the terminal shows those, what was presented before stays. 0
        /// for a scene to show at once.
        needs: u64,
        ground: [u8; 4],
        draws: Vec<Draw<'a>>,
    },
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
    PatchRuns([Option<(&'a Frame, &'a [Rect])>; 3]),
}

/// One instance of a source, or a terminal snapshot at its paint order.
#[derive(Clone, Copy)]
pub(crate) struct Draw<'a> {
    pub key: u64,
    pub frame: Option<&'a Frame>,
    pub dest: [f32; 4],
    pub clip: Rect,
    pub alpha: f32,
    pub cells: [u32; 4],
    /// For cells: 0 is the terminal's frame as it is, and any other the one
    /// that was last presented when the terminal first hears of this number.
    pub shot: u64,
}

pub(crate) struct LayerUpdate<'a> {
    pub generation: u64,
    pub sequence: u64,
    pub origin: (i32, i32),
    pub offset: (i32, i32),
    pub clip: Rect,
    pub panes: Option<[Pane; 2]>,
    pub content: LayerContent<'a>,
}

pub(crate) type Presenter<'a> = dyn FnMut(&str, LayerUpdate<'_>) -> bool + 'a;

pub(crate) static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub(super) struct Presentation {
    camera: Option<Box<camera::Camera>>,
    zoom: Option<NodeId>,
    pair: Option<Box<panes::Pair>>,
    candidates: Option<[NodeId; 2]>,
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
        self.candidates = None;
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
    published: u64,
    revision: u64,
    worker: Option<paint::Worker>,
    /// A plan that waits for the worker: its revision, and
    /// `Surface::asked` when it was made.
    queued: Option<(u64, u64, bool, paint::Plan)>,
    /// `Surface::asked` of the plan that the worker has, and of what the
    /// backing shows (`Surface::drawn`, once that is published).
    running: u64,
    applied: u64,
    /// The revision that the backing shows. Behind `revision` while the
    /// worker has a newer one, or when a raster ended that a later delta
    /// had superseded: its picture is published, and the newer is to come.
    shows: u64,
    /// The raster under way was planned on half of a synchronized update
    /// (`changed_runs`): it is shown only if nothing superseded it.
    half: bool,
    #[cfg(test)]
    raster_gate: Option<paint::RasterGate>,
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

fn has_identity_ancestors(doc: &blitz_dom::BaseDocument, mover: NodeId) -> bool {
    let Some(node) = doc.get_node(mover) else {
        return false;
    };
    let mut ancestor = node.parent;
    while let Some(id) = ancestor {
        let Some(node) = doc.get_node(id) else {
            return false;
        };
        if node
            .transform()
            .as_deref()
            .is_some_and(|t| *t != Affine::IDENTITY)
        {
            return false;
        }
        ancestor = node.parent;
    }
    true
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
        if !has_identity_ancestors(doc, binding.mover) {
            return declined("ancestor-transform");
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
            published: 1,
            revision: 0,
            worker: None,
            queued: None,
            running: 0,
            applied: 0,
            shows: 0,
            half: false,
            #[cfg(test)]
            raster_gate: None,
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

    fn resolve_change(&self, surface: &mut Surface) -> bool {
        self.set_transform(surface, (0, 0));
        surface.resolve();
        binding::Binding::resolve(&surface.doc, self.viewport).as_ref() == Some(&self.binding)
            && has_identity_ancestors(&surface.doc, self.binding.mover)
            && self.set_transform(surface, self.offset)
    }

    /// The caller has applied a document change and resolved it with the
    /// host properties at their raster-time values. Recheck the binding and
    /// paint order before reusing the stationary runs. The current pose is
    /// held across the entire update, including an unchanged moving texture.
    fn plan(&self, surface: &mut Surface, renderers: &mut Renderers) -> Option<paint::Plan> {
        let binding = binding::Binding::resolve(&surface.doc, self.viewport)?;
        if binding != self.binding
            || !has_identity_ancestors(&surface.doc, binding.mover)
            || surface.inking()
            || scroll::state(&surface.doc, Scroller::Viewport, surface.scroll_axes).1 != (0.0, 0.0)
        {
            return None;
        }
        self.set_transform(surface, (0, 0)).then_some(())?;
        let plan = self.backing.plan(
            &surface.doc,
            renderers,
            self.binding.mover,
            f64::from(surface.viewport.2),
            (surface.frame.width, surface.frame.height),
            self.margin,
        );
        self.set_transform(surface, self.offset).then_some(())?;
        plan
    }

    fn apply(&mut self, rendered: paint::Rendered) -> paint::RunDamage {
        let damage = self.backing.apply(rendered);
        if damage.iter().any(Option::is_some) {
            self.sequence += 1;
        }
        damage
    }

    /// The document is resolved at the raster basis and its live transform
    /// restored before the worker gets the immutable commands. Input and
    /// pose-only presentations keep using the scene while raster is away.
    ///
    /// A raster that ends is published though a later delta superseded it,
    /// so deltas that come faster than the worker paints still show a
    /// picture for each raster. Only the run above goes to the worker, and
    /// only when its change is inert, so that picture is right at any
    /// pose. The plan that waited was a difference from the backing as it
    /// was before that raster, and is made again from the backing as it is
    /// now: the document is still resolved at the raster basis.
    ///
    /// `half`: the stream was inside a synchronized update when this
    /// render took its deltas, so what is planned now may be half of it.
    /// Such a raster is not shown once superseded, as none was before:
    /// what superseded it is the rest of the update.
    fn changed_runs(
        &mut self,
        surface: &mut Surface,
        renderers: &mut Renderers,
        half: bool,
    ) -> Result<Option<paint::RunDamage>, ()> {
        let mut published = None;
        if let Some(done) = self.worker.as_mut().and_then(paint::Worker::take) {
            let current = done.revision == self.revision;
            if current || !self.half {
                let damage = self.apply(done.result.ok_or(())?);
                self.applied = self.running;
                self.shows = done.revision;
                if current {
                    return Ok(Some(damage));
                }
                crate::trace::instant("blitz.feedback.superseded", &[]);
                self.queued = None;
                published = Some(damage);
            } else {
                // Counted: a program whose updates are open most of the
                // time would have most of its rasters end here.
                crate::trace::instant("blitz.feedback.half_dropped", &[]);
            }
        }
        let running = self.worker.as_ref().and_then(|w| w.pending);
        if running == Some(self.revision)
            || running.is_some()
                && self
                    .queued
                    .as_ref()
                    .is_some_and(|(r, ..)| *r == self.revision)
        {
            return Ok(None);
        }
        let (asked, half, mut plan) = match self.queued.take() {
            Some((revision, asked, half, plan)) if revision == self.revision => (asked, half, plan),
            _ => {
                let t0 = crate::trace::now();
                let plan = self.plan(surface, renderers).ok_or(())?;
                if published.is_some() {
                    crate::trace::span("blitz.feedback.replan", t0, &[]);
                }
                (surface.asked, half, plan)
            }
        };
        if plan.inert_above {
            #[cfg(test)]
            if plan.gate.is_none() {
                plan.gate = self.raster_gate.take();
            }
            if running.is_some() {
                self.queued = Some((self.revision, asked, half, plan));
                return Ok(None);
            }
            if self.worker.is_none() {
                self.worker = paint::Worker::new(surface.store.clone());
            }
            if let Some(worker) = &mut self.worker {
                match worker.submit(self.revision, plan) {
                    Ok(()) => {
                        self.running = asked;
                        self.half = half;
                        return Ok(published);
                    }
                    Err(retry) => plan = *retry,
                }
            }
        } else if running.is_some() {
            // This revision must publish now. Disconnect the obsolete result.
            self.worker = None;
        }
        self.applied = asked;
        self.shows = self.revision;
        let damage = self.apply(plan.raster(renderers));
        Ok(Some(match published {
            Some(first) => paint::join(first, damage),
            None => damage,
        }))
    }

    fn patched<'a>(&'a self, damage: &'a paint::RunDamage) -> LayerUpdate<'a> {
        let [below, moving, above] = damage.each_ref().map(Option::as_deref);
        match (below, moving, above) {
            (None, None, None) => self.update(LayerContent::Pose),
            (None, Some(damage), None) if !damage.is_empty() => self.update(LayerContent::Tiles {
                moving: &self.backing.moving,
                damage,
            }),
            _ => self.update(LayerContent::PatchRuns([
                below.map(|rects| (&self.backing.below, rects)),
                moving.map(|rects| (&self.backing.moving, rects)),
                above.map(|rects| (&self.backing.above, rects)),
            ])),
        }
    }

    #[cfg(test)]
    pub(super) fn repaint(
        &mut self,
        surface: &mut Surface,
        renderers: &mut Renderers,
    ) -> Option<paint::RunDamage> {
        let plan = self.plan(surface, renderers)?;
        Some(self.apply(plan.raster(renderers)))
    }

    fn update<'a>(&'a self, content: LayerContent<'a>) -> LayerUpdate<'a> {
        LayerUpdate {
            generation: self.generation,
            sequence: self.sequence,
            origin: self.backing.origin,
            offset: self.offset,
            clip: self.backing.clip,
            panes: None,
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
                let valid = scene.resolve_change(self);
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

    /// Apply targeted DOM deltas at the original raster basis. Revalidate
    /// their binding, clips and paint runs before using the retained scene.
    pub(super) fn begin_layer_delta(&mut self, ops: &[hotty::Op]) -> Option<Scene> {
        self.layers.scene.as_ref()?;
        if self.layers.change == Change::Document
            || self.redeliver
            || !ops.iter().all(|op| {
                !op.target.is_empty()
                    && matches!(
                        op.op.as_str(),
                        "" | "morph"
                            | "inner"
                            | "replace"
                            | "append"
                            | "prepend"
                            | "before"
                            | "after"
                            | "remove"
                            | "attr"
                            | "unattr"
                            | "text"
                            | "var"
                    )
            })
        {
            self.layers.retry_after_flat = true;
            self.materialize_layer();
            return None;
        }
        let mut scene = self.layers.scene.take()?;
        scene.revision += 1;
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

    /// A change to the scene is still to be published: its pixels are
    /// with the worker, and the pose alone goes out meanwhile.
    pub(crate) fn feedback_owed(&self) -> bool {
        self.layers.scene.is_some() && self.layers.change != Change::Pose
    }

    pub(crate) fn feedback_done(&self) -> bool {
        self.layers
            .scene
            .as_ref()
            .and_then(|s| s.worker.as_ref())
            .is_some_and(paint::Worker::done)
    }

    pub(crate) fn feedback_flat_published(&mut self) {
        if std::mem::take(&mut self.layers.retry_after_flat) {
            self.layers.declined = None;
        }
    }

    pub(crate) fn can_offer_feedback(&self) -> bool {
        let candidate = self.layers.declined.is_none()
            && !self.banded()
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
        half: bool,
        present: &mut dyn FnMut(LayerUpdate<'_>) -> bool,
    ) -> bool {
        if self.redeliver || self.unseen || self.layers.change == Change::Document {
            self.materialize_layer();
            return false;
        }
        let Some(mut scene) = self.layers.scene.take() else {
            return false;
        };
        // `Host::cells_mark` of what the backing shows after this, and
        // whether a newer change is still with the worker.
        let mut drawn = self.asked;
        let mut behind = false;
        let damage = if matches!(self.layers.change, Change::Tiles | Change::TilesResolved) {
            // Scene is detached during resolve. Its raster-time properties
            // are still in the document, while the live pose stays visible.
            if self.layers.change != Change::Tiles || scene.resolve_change(self) {
                self.layers.change = Change::TilesResolved;
                let runs = scene.changed_runs(self, renderers, half);
                drawn = scene.applied;
                behind = scene.shows != scene.revision;
                runs
            } else {
                Err(())
            }
        } else if self.damage.is_empty() {
            Ok(Some(Default::default()))
        } else {
            Err(())
        };
        let accepted = match &damage {
            Ok(Some(runs)) if scene.published != scene.sequence => present(scene.patched(runs)),
            Ok(None) if scene.published != scene.sequence => {
                present(scene.update(LayerContent::Pose))
            }
            Ok(_) => true,
            Err(()) => false,
        };
        if accepted {
            scene.published = scene.sequence;
        }
        self.layers.scene = Some(scene);
        if !accepted {
            self.materialize_layer();
            return false;
        }
        self.find_view(scrolling);
        self.dirty = false;
        if damage.is_ok_and(|runs| runs.is_some()) {
            // A raster that a later delta superseded leaves the change
            // open: the newer one is owed until its own pixels are out.
            if !behind {
                self.damage.clear();
                self.layers.change = Change::Pose;
            }
            // Published: the frame that the embedder has shows it. It is
            // the mark of the raster that went out, never a later one.
            self.drawn = self.drawn.max(drawn);
        }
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
