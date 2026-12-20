//! When a stage's next frame is due and how to present it. Render each
//! visible source once, then offer the ordered views to the presenter
//! or compose a complete software frame with `paint`.

use super::cells::CellPose;
use super::{fits, paint};
use crate::surface::Surface;
use crate::surface::feedback_layers::{
    Draw, LayerContent, LayerUpdate, NEXT_GENERATION, Presenter,
};
use crate::{Damage, Frame, Host};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::Instant;

impl Host {
    fn motion_frame(&self, owner: usize, name: &str) -> Option<&Surface> {
        self.surfaces
            .get(name)
            .filter(|s| s.source_for == Some(owner) && !s.placed)
    }

    /// When a stage wants its next frame.
    pub(crate) fn motion_due(&self, now: Instant) -> Option<Instant> {
        self.surfaces
            .values()
            .filter(|s| s.placed && !s.unseen)
            .filter_map(|s| {
                let stage = s.motion.as_ref()?;
                if self.sources_changed(s.doc_id(), &stage.visible) {
                    return Some(now);
                }
                stage.due
            })
            .min()
    }

    /// Whether what a frame showed of the sources, by their generations, is
    /// not what they are now.
    fn sources_changed(&self, owner: usize, shown: &BTreeMap<String, u64>) -> bool {
        shown.iter().any(|(name, generation)| {
            self.motion_frame(owner, name)
                .is_none_or(|s| s.dirty || s.frame.generation != *generation)
        })
    }

    /// Draws the stages that are due. `cells` hears of a hole for cells
    /// just before the frame that has it.
    pub(crate) fn render_motion(
        &mut self,
        out: &mut dyn FnMut(&str, &Frame, &Damage),
        cells: &mut dyn FnMut(CellPose),
        feedback: &mut Option<&mut Presenter<'_>>,
    ) {
        let now = Instant::now();
        let names: Vec<_> = self
            .surfaces
            .iter()
            .filter(|(_, s)| s.placed && (!s.unseen || s.dirty))
            .filter(|(_, s)| {
                s.motion.as_ref().is_some_and(|stage| {
                    s.dirty
                        || stage.due.is_some_and(|t| t <= now)
                        || self.sources_changed(s.doc_id(), &stage.visible)
                })
            })
            .map(|(n, _)| n.clone())
            .collect();
        for name in names {
            crate::enter(&mut self.working, &name);
            self.render_stage(&name, now, out, cells, feedback);
        }
    }

    fn render_stage(
        &mut self,
        name: &str,
        now: Instant,
        out: &mut dyn FnMut(&str, &Frame, &Damage),
        cells: &mut dyn FnMut(CellPose),
        feedback: &mut Option<&mut Presenter<'_>>,
    ) {
        let interval = self.frame_interval();
        let m = self.config.metrics;
        let Some(s) = self.surfaces.get_mut(name) else {
            return;
        };
        if !fits(s.cols, s.rows, m) {
            // The cells grew: it is an ordinary placement now.
            s.motion = None;
            s.set_dirty();
            return;
        }
        let id = s.doc_id();
        let (w, h) = (u32::from(s.cols) * m.cell_w, u32::from(s.rows) * m.cell_h);
        let Some(mut stage) = s.motion.take() else {
            return;
        };
        // First placement and recovery need real flat pixels. Live cells
        // use the ordinary hole so the grid receives input and updates.
        let offer = self.scene_layers
            && !s.redeliver
            && !s.unseen
            && (s.frame.width, s.frame.height) == (w, h);
        let sequence = s.frame.generation + 1;
        let mut pixels = std::mem::take(&mut s.frame.rgba);
        let action = stage.rest_wheel(now);
        self.owed.extend(stage.effects(name, action));
        let layers = stage.advance(now, interval);
        self.owed.extend(stage.camera_moved(name, now));

        let mut visible = BTreeMap::new();
        for v in &layers {
            if v.grid.is_some()
                || v.src.is_empty()
                || !paint::visible(v, m.scale, w, h)
                || visible.contains_key(&v.src)
            {
                continue;
            }
            let Some(src) = self
                .surfaces
                .get_mut(&v.src)
                .filter(|s| s.source_for == Some(id) && !s.placed && fits(s.cols, s.rows, m))
            else {
                continue;
            };
            if src.dirty {
                crate::enter(&mut self.working, &v.src);
                src.render(&m, self.config.theme.dark, false, &mut self.renderers);
            }
            visible.insert(v.src.clone(), src.frame.generation);
        }
        crate::enter(&mut self.working, name);
        let shown: Vec<_> = layers
            .iter()
            .filter_map(|v| match v.grid {
                Some(_) => Some((v, None)),
                None => Some((v, Some(&self.motion_frame(id, &v.src)?.frame))),
            })
            .collect();
        let crate::Rgb(r, g, b) = self.config.theme.bg;
        let ground = if stage.covers() {
            [r, g, b, 255]
        } else {
            [0; 4]
        };
        let grid = stage.cell_pose(&layers, &m);
        let accepted = if offer
            && !grid.as_ref().is_some_and(|p| p.live)
            && let Some(present) = feedback.as_deref_mut()
        {
            if stage.retained == 0 {
                stage.retained = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
            }
            let draws = shown
                .iter()
                .filter_map(|&(v, frame)| {
                    let clip = paint::bounds(v, m.scale, w, h)?;
                    let key = if frame.is_some() {
                        self.surfaces[&v.src].doc_id() as u64 + 1
                    } else {
                        0
                    };
                    Some(Draw {
                        key,
                        frame,
                        clip,
                        dest: v.r.map(|n| n * m.scale),
                        alpha: v.alpha,
                        cells: if key == 0 {
                            grid.as_ref()?.source
                        } else {
                            [0; 4]
                        },
                    })
                })
                .collect();
            present(
                name,
                LayerUpdate {
                    generation: stage.retained,
                    sequence,
                    clip: crate::Rect { x: 0, y: 0, w, h },
                    origin: (0, 0),
                    offset: (0, 0),
                    panes: None,
                    content: LayerContent::Views { ground, draws },
                },
            )
        } else {
            false
        };
        if !accepted {
            stage.retained = 0;
            paint::compose(&mut pixels, w, h, m.scale, &shown, ground);
            if let Some(pose) = grid {
                cells(pose);
            }
        }
        stage.visible = visible;
        let Some(s) = self.surfaces.get_mut(name) else {
            return;
        };
        s.motion = Some(stage);
        s.dirty = false;
        s.redeliver = false;
        s.frame.rgba = pixels;
        s.frame.width = w;
        s.frame.height = h;
        s.frame.generation += 1;
        if !accepted {
            out(name, &s.frame, &Damage::Full);
        }
    }
}
