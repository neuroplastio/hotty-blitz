//! How a picture gives way to what is there now (`parts`): when the program
//! says that a view's content is ready (`a=live`), during a move too, or
//! when the move lands.

use super::Stage;
use super::plan::View;

/// One view of a frame.
pub(super) struct Layer {
    pub view: View,
    /// It rests where its cells or its surface are, so what is there shows
    /// through the stage.
    pub hole: bool,
}

/// `v` with what `of` shows in its place.
fn showing(v: &View, of: &View) -> View {
    View {
        cells: of.cells.clone(),
        held: of.held.clone(),
        src: of.src.clone(),
        grid: of.grid,
        pic: of.pic,
        ..v.clone()
    }
}

impl Stage {
    /// The content of the view `id` in the plan's own pose, or on the way
    /// there, if it is live in one of them.
    fn live_view(&self, id: &str) -> Option<&View> {
        let find = |views: &'_ [View]| -> Option<usize> {
            views.iter().position(|v| v.id == id && v.grid.is_some())
        };
        if let Some(i) = find(&self.plan.views) {
            return self.plan.views.get(i);
        }
        let via = &self.plan.via.as_ref()?.views;
        via.get(find(via)?)
    }

    /// The program says that what `id` shows live is ready, and all of them
    /// if it is empty (`a=live`), in the cells of `mark`.
    pub(crate) fn ready(&mut self, id: &str, mark: u64) {
        let landing = self.flight.as_ref().is_some_and(|f| f.land.is_some());
        if landing && self.steer.is_none() {
            let views = self.plan.via.iter().flat_map(|r| &r.views);
            for v in views.chain(&self.plan.views) {
                if v.grid.is_some() && (id.is_empty() || v.id == id) {
                    self.ready.entry(v.id.clone()).or_insert(mark);
                }
            }
        }
        self.wake();
    }

    /// Before another move: each view shows what it did, a picture or its
    /// live content.
    pub(super) fn settle_views(&mut self) {
        self.pose = self.shown(&self.pose);
        self.ready.clear();
    }

    /// `views`, with live content for the picture of each that is ready.
    fn shown(&self, views: &[View]) -> Vec<View> {
        let one = |v: &View| {
            let picture = v.pic != 0 || !v.src.is_empty();
            let painted = |mark: &u64| *mark <= self.painted;
            let live = picture && self.ready.get(&v.id).is_some_and(painted);
            let live = live.then(|| self.live_view(&v.id));
            let Some(live) = live.flatten() else {
                return v.clone();
            };
            View {
                pic: 0,
                src: String::new(),
                ..showing(v, live)
            }
        };
        views.iter().map(one).collect()
    }

    /// What this frame shows, back to front.
    pub(super) fn layers(&self) -> Vec<Layer> {
        let live = self.live();
        let views = if live {
            self.pose.clone()
        } else {
            self.shown(&self.pose)
        };
        let layer = |view: View| Layer {
            hole: live && view.grid.is_some(),
            view,
        };
        views.into_iter().map(layer).collect()
    }
}
