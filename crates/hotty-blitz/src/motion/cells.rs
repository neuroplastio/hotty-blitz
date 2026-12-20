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
    /// a stage of `size` cells.
    pub(super) fn bind_cells(&self, plan: &mut Plan, size: (u16, u16)) -> Result<(), Error> {
        let Some(name) = plan.cells() else {
            return Ok(());
        };
        let bad = |why: &str| ("EINVAL", format!("bad motion plan: {why}"));
        if !self.has_cells() {
            return Err(bad("no native cells"));
        }
        // The stage is at the home of the screen, so its cells are the
        // screen's.
        let grid = self
            .cells
            .get(name)
            .and_then(|c| c.placed)
            .ok_or_else(|| bad("its cells are not placed"))?;
        let [x, y, w, h] = grid.map(u32::from);
        if x + w > u32::from(size.0) || y + h > u32::from(size.1) {
            return Err(bad("its cells are not inside the stage"));
        }
        plan.bind(grid, crate::css_cell(&self.config.metrics))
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
        self.flight.is_none() && self.scrubbed.is_none() && self.pending.is_empty()
    }

    /// Whether the pointer at `at` is the cells': they are live there, and
    /// no view above them takes it.
    pub(crate) fn live_cell_at(&self, at: Point) -> bool {
        self.live()
            && self
                .pose
                .iter()
                .rev()
                .find(|v| (v.hit.is_some() || v.grid.is_some()) && v.contains(at))
                .is_some_and(|v| v.grid.is_some())
    }

    /// Whether the stage hides the screen's cells: it binds some, so it must
    /// cover them where they really are while a copy of them moves.
    pub(super) fn covers(&self) -> bool {
        self.plan.cells().is_some() || self.pose.iter().any(|v| v.grid.is_some())
    }

    /// What the terminal draws in the hole that `layers` have, if any.
    pub(super) fn cell_pose(&self, layers: &[View], m: &crate::Metrics) -> Option<CellPose> {
        let v = layers.iter().find(|v| v.grid.is_some())?;
        let [x, y, w, h] = v.grid?.map(u32::from);
        Some(CellPose {
            source: [x * m.cell_w, y * m.cell_h, w * m.cell_w, h * m.cell_h],
            dest: v.r.map(|n| n * m.scale),
            live: self.live(),
        })
    }

    fn every_view(&mut self) -> impl Iterator<Item = &mut View> {
        let flight = self.flight.as_mut().map(|f| [&mut f.from, &mut f.to]);
        self.plan
            .views
            .iter_mut()
            .chain(self.plan.routes.values_mut().flat_map(|r| &mut r.views))
            .chain(&mut self.pose)
            .chain(flight.into_iter().flatten().flatten())
    }

    fn release_cells(&mut self, name: &str) {
        if self.plan.cells() != Some(name) {
            return;
        }
        for v in self.every_view() {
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
        if self.live() {
            self.pose = self.base();
        }
        self.wake();
    }
}
