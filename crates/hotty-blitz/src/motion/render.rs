//! When a stage's next frame is due, and how one is made: its sources
//! rendered once each, then composed (`paint`) in the pose it is in. This
//! file and `paint` are all that draws motion; what they need of a stage is
//! `Stage::advance` and what its cells show.

use super::cells::CellPose;
use super::{fits, paint};
use crate::surface::Surface;
use crate::{Damage, Frame, Host};
use std::collections::BTreeMap;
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
            self.render_stage(&name, now, out, cells);
        }
    }

    fn render_stage(
        &mut self,
        name: &str,
        now: Instant,
        out: &mut dyn FnMut(&str, &Frame, &Damage),
        cells: &mut dyn FnMut(CellPose),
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
        paint::compose(&mut pixels, w, h, m.scale, &shown, ground);
        if let Some(pose) = stage.cell_pose(&layers, &m) {
            cells(pose);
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
        out(name, &s.frame, &Damage::Full);
    }
}
