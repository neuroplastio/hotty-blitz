//! Native cells in a view (SPEC §5.6: `a=cells`): which cells of the
//! screen a named surface is, a plan's view bound to them, and what the
//! terminal is told to draw there. The terminal keeps the cells' pixels:
//! hotty-blitz cuts a hole in the stage for it to fill (`CellPose`). A
//! terminal without a presenter for them never calls
//! [`Host::set_native_cells`], and everything else here is then unused.

use super::plan::grid_rect;
use super::{Error, Plan, Point, Rect4, Stage, View, fixed_size};
use crate::{Effect, Host};

/// Which cells the next frame of a stage has a hole for, and where it is.
/// Sent just before that frame. The terminal's pixels never reach hotty-blitz.
#[repr(C)]
pub struct CellPose {
    /// The cells, in device pixels of the stage: left, top, width, height.
    pub source: [u32; 4],
    /// Where the stage shows them, likewise.
    pub dest: Rect4,
    /// They are at rest, where they are on the screen, and the user's.
    /// While this is false the terminal shows them as they last were.
    pub live: bool,
}

/// A cells surface (`a=cells`): where it is placed, as its left column,
/// top row, columns and rows on the alternate screen.
#[derive(Default)]
pub(crate) struct Cells {
    placed: Option<[u16; 4]>,
}

impl Host {
    /// The terminal draws native cells in a stage (`cells`, SPEC §5.6): it
    /// says where its cursor is ([`Host::set_cursor`]) and fills what
    /// [`CellPose`] names.
    pub fn set_native_cells(&mut self, on: bool) -> Vec<Effect> {
        self.native_cells = on;
        self.caps_changed()
    }

    pub(crate) fn has_cells(&self) -> bool {
        self.native_cells && self.has_motion()
    }

    /// `a=cells`: `name` is cells from now, a document no more. Cells
    /// already are, where they were.
    pub(crate) fn declare_cells(&mut self, name: &str) -> Vec<Effect> {
        let gone = self.remove_surface(name);
        self.cells.entry(name.to_string()).or_default();
        gone.into_iter().collect()
    }

    /// `a=place` of a cells surface: at the cursor, with a size and nothing
    /// else.
    pub(crate) fn place_cells(
        &mut self,
        cmd: &hotty::Message,
        name: &str,
    ) -> Result<(Effect, u16, u16), Error> {
        let bad = |why: &str| ("EINVAL", format!("bad placement of cells: {why}"));
        const OTHER: [&str; 11] = [
            "x", "y", "w", "h", "z", "b", "p", "f", "v", "pace", "motion",
        ];
        if let Some(k) = OTHER.iter().find(|k| cmd.get(k).is_some()) {
            return Err(bad(&format!("{k} is a document's")));
        }
        let (cols, rows) = fixed_size(cmd).ok_or_else(|| bad("c and r are 1 to 1000"))?;
        let (x, y) = self.cursor.ok_or_else(|| bad("no cursor"))?;
        if !self.menu.on_alt {
            return Err(bad("not on the alternate screen"));
        }
        if let Some(c) = self.cells.get_mut(name) {
            c.placed = Some([x, y, cols, rows]);
        }
        let effect = Effect::Cells {
            surface: name.to_string(),
            cols,
            rows,
            move_cursor: cmd.get("C") != Some("1"),
        };
        Ok((effect, cols, rows))
    }

    /// The cells surface `name` is placed nowhere: the stage lets go of it,
    /// and the view it was bound to shows its `src`.
    pub(crate) fn release_cells(&mut self, name: &str) {
        if let Some(c) = self.cells.get_mut(name) {
            c.placed = None;
        }
        for s in self.surfaces.values_mut() {
            if let Some(stage) = &mut s.motion {
                stage.release_cells(name);
            }
        }
    }

    /// The alternate screen went, with the cells placed on it.
    pub(crate) fn cells_unplaced(&mut self) {
        for c in self.cells.values_mut() {
            c.placed = None;
        }
    }

    /// Binds the view of cells in `plan`, if any, to where they are now on
    /// a stage of `size` cells at the cursor and at `z`. A held surface is under the stage,
    /// whose ground hides it while its picture moves.
    pub(super) fn bind_cells(
        &self,
        plan: &mut Plan,
        size: (u16, u16),
        z: i16,
    ) -> Result<(), Error> {
        let bad = |why: &str| ("EINVAL", format!("bad motion plan: {why}"));
        let cell = crate::css_cell(&self.config.metrics);
        let (left, top) = self.cursor.unwrap_or_default();
        let from_stage = |[x, y, w, h]: [u16; 4]| {
            [
                i32::from(x) - i32::from(left),
                i32::from(y) - i32::from(top),
                w.into(),
                h.into(),
            ]
        };
        let held = |name: &str| {
            let s = self.surfaces.get(name)?;
            let (x, y) =
                s.at.filter(|_| s.placed && s.motion.is_none() && !s.backdrop && s.z < z)?;
            Some(from_stage([x, y, s.cols, s.rows]))
        };
        let Some(name) = plan.cells() else {
            return plan.bind(None, held, size, cell);
        };
        if !self.has_cells() {
            return Err(bad("no native cells"));
        }
        let grid = self
            .cells
            .get(name)
            .and_then(|c| c.placed)
            .ok_or_else(|| bad("its cells are not placed"))?;
        plan.bind(Some(from_stage(grid)), held, size, cell)?;
        // Each held surface is copied once it moves.
        let m = &self.config.metrics;
        let pixels = |v: &View| match v.grid {
            Some([_, _, w, h]) if !v.held.is_empty() => {
                u128::from(w) * u128::from(h) * u128::from(m.cell_w) * u128::from(m.cell_h)
            }
            _ => 0,
        };
        if plan.views.iter().map(pixels).sum::<u128>() > super::MAX_PIXELS {
            return Err(bad("its held surfaces are too large"));
        }
        Ok(())
    }

    /// A cell has another size: the views of cells go where theirs are now.
    pub(crate) fn cells_resized(&mut self) {
        let cell = crate::css_cell(&self.config.metrics);
        for s in self.surfaces.values_mut() {
            if let Some(stage) = &mut s.motion {
                stage.resize_cells(cell);
            }
        }
    }
}

impl Stage {
    /// Whether the stage is at rest in the program's own pose, where cells
    /// are live.
    pub(super) fn live(&self) -> bool {
        self.landed()
    }

    /// Whether no move runs, nor waits for the program.
    pub(super) fn landed(&self) -> bool {
        self.flight.is_none()
            && self.scrubbed.is_none()
            && self.steer.is_none()
            && self.pending.is_empty()
    }

    /// Whether the pointer at `at` is the cells': they are live there, and
    /// no view above them takes it. On a move that no gesture of the stage
    /// runs, that is as it will be when the move has landed (`parts`): the
    /// program may steer it by what it hears from its cells.
    pub(crate) fn live_cell_at(&self, at: Point) -> bool {
        let lands = (self.steer.is_some() || self.plan.uses_parts()) && !self.by_hand();
        let home;
        let views = if self.landed() {
            &self.pose
        } else {
            home = self.base();
            &home
        };
        (self.landed() || lands)
            && views
                .iter()
                .rev()
                .find(|v| (v.hit.is_some() || v.grid.is_some()) && v.contains(at))
                .is_some_and(|v| v.grid.is_some())
    }

    /// Whether the user has a gesture on the stage, or one of theirs waits
    /// for the program's answer.
    pub(super) fn by_hand(&self) -> bool {
        self.drag.is_some()
            || self.pinch.is_some()
            || self.wheel.is_some()
            || self.scrubbed.is_some()
            || !self.pending.is_empty()
    }

    /// Whether the stage hides the screen's cells: it binds some, so it must
    /// cover them where they really are while a copy of them moves.
    pub(super) fn covers(&self) -> bool {
        self.plan.cells().is_some() || self.pose.iter().any(|v| v.grid.is_some())
    }

    /// What the terminal draws in the hole that `v` has, if any.
    pub(super) fn cell_pose(&self, v: &View, m: &crate::Metrics) -> Option<CellPose> {
        let grid = v.grid.filter(|_| v.held.is_empty())?;
        let [x, y, w, h] = grid.map(u32::from);
        Some(CellPose {
            source: [x * m.cell_w, y * m.cell_h, w * m.cell_w, h * m.cell_h],
            dest: v.r.map(|n| n * m.scale),
            live: self.landed(),
        })
    }

    fn every_view(&mut self) -> impl Iterator<Item = &mut View> {
        let flight = self.flight.as_mut().map(|f| {
            f.from
                .iter_mut()
                .chain(&mut f.to)
                .chain(f.land.iter_mut().flatten())
        });
        self.plan
            .every_view()
            .chain(&mut self.pose)
            .chain(self.steer.iter_mut().flat_map(|s| &mut s.from))
            .chain(flight.into_iter().flatten())
    }

    fn release_cells(&mut self, name: &str) {
        if self.plan.cells() != Some(name) {
            return;
        }
        for v in self.every_view().filter(|v| v.held.is_empty()) {
            v.grid = None;
            v.cells.clear();
        }
        self.wake();
    }

    fn resize_cells(&mut self, cell: (f32, f32)) {
        for v in &mut self.plan.views {
            if let Some(grid) = v.grid {
                v.r = grid_rect(grid, cell);
            }
        }
        if self.plan.uses_parts() {
            self.land();
        }
        if self.live() {
            self.pose = self.rest();
        }
        self.wake();
    }
}
