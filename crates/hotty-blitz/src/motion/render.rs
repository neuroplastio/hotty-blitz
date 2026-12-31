//! When a stage's next frame is due and how to present it. Render each
//! visible source once, then offer the ordered views to the presenter
//! or compose a complete software frame with `paint`.

use super::cells::CellPose;
use super::plan::{Pin, View, color, grid_rect};
use super::{AHEAD, HOLD_MAX, Hold};
use super::{Layer, Picture, Rect4, fits, paint};
use crate::surface::Surface;
use crate::surface::feedback_layers::{
    Draw, LayerContent, LayerUpdate, NEXT_GENERATION, Presenter,
};
use crate::{Damage, Frame, Host};
use std::collections::{BTreeMap, BTreeSet};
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
            .filter(|s| s.placed)
            .filter_map(|s| {
                let stage = s.motion.as_ref()?;
                if s.unseen {
                    // Nobody draws it, and the program still hears when
                    // its camera comes to rest, and when a move is over.
                    return stage
                        .phase_due(now)
                        .into_iter()
                        .chain(stage.lands_at())
                        .min();
                }
                if self.sources_changed(s.doc_id(), &stage.visible) {
                    return Some(now);
                }
                stage.due.into_iter().chain(stage.lands_at()).min()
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

    /// Before the other surfaces are drawn: the stages keep what they still
    /// show of them. Returns those that a stage holds.
    pub(crate) fn keep_motion(&mut self) -> BTreeSet<String> {
        let m = self.config.metrics;
        let mut held = BTreeSet::new();
        let names: Vec<_> = self
            .surfaces
            .iter()
            .filter(|(_, s)| s.placed && s.motion.is_some())
            .map(|(n, _)| n.clone())
            .collect();
        for name in names {
            let motion = self.surfaces.get_mut(&name).and_then(|s| s.motion.take());
            let Some(mut stage) = motion else {
                continue;
            };
            let live = stage.live();
            if !live {
                stage.keep(&self.surfaces, &m);
            } else if !self.updating {
                // What was kept for a move that did not come is old by now.
                stage.thaw();
            }
            for name in stage.holds() {
                // The update that is open may yet start a move from here.
                if live
                    && self.updating
                    && let Some(s) = self.surfaces.get(&name).filter(|s| s.dirty)
                {
                    stage.keep_held(&name, s, &m);
                }
                held.insert(name);
            }
            if let Some(s) = self.surfaces.get_mut(&name) {
                s.motion = Some(stage);
            }
        }
        held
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
        // A stage that nobody draws makes no frame, and its program still
        // hears when the camera comes to rest.
        for (name, s) in self
            .surfaces
            .iter_mut()
            .filter(|(_, s)| s.placed && s.unseen)
        {
            if let Some(stage) = s.motion.as_mut() {
                stage.settle_unseen(now);
                self.owed.extend(stage.effects(name, None));
            }
        }
        // A move whose last pose was made ahead of its time is over when
        // that time has come: the program hears it then, and no picture is
        // made for it. A stage with no such pose tells where it is drawn,
        // after what its frame has to say.
        for (name, s) in self.surfaces.iter_mut().filter(|(_, s)| s.placed) {
            if let Some(stage) = s.motion.as_mut().filter(|m| m.lands_at().is_some()) {
                self.owed.extend(stage.landing(name, now));
            }
        }
        let names: Vec<_> = self
            .surfaces
            .iter()
            .filter(|(_, s)| s.placed && (!s.unseen || s.dirty))
            .filter(|(_, s)| !self.updating || s.unframed(&self.config.metrics))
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
            let stage = self.surfaces.get_mut(&name).and_then(|s| s.motion.as_mut());
            if stage.is_some_and(|m| std::mem::take(&mut m.again)) {
                self.render_stage(&name, now, out, cells, feedback);
            }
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
        stage.lead = self.lead;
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
        let swaps = offer && feedback.is_some() && self.scene_swaps && self.has_parts();
        let layers = stage.advance(now, interval, swaps);
        self.owed.extend(stage.effects(name, None));
        self.owed.extend(stage.camera_moved(name, now));
        self.owed.extend(stage.landing(name, now));

        let mut visible = BTreeMap::new();
        for v in layers.iter().map(|l| &l.view) {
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
        let cell = crate::css_cell(&m);
        let mut shown = Vec::new();
        for Layer { view: v, hole } in &layers {
            // Its source may have no pixels yet.
            if v.grid.is_none() && !paint::visible(v, m.scale, w, h) {
                continue;
            }
            let own = |[x, y, w, h]: [u16; 4]| grid_rect([x, y, w, h], cell);
            let whole = |s: &'_ Surface| {
                [
                    0.,
                    0.,
                    f32::from(s.cols) * cell.0,
                    f32::from(s.rows) * cell.1,
                ]
            };
            // What it shows, the part of that, and its texture's key.
            let (frame, part, all, key) = match v.grid {
                // The terminal fills the hole: with the surfaces at rest,
                // too, which are under the stage.
                Some(grid) if *hole || v.held.is_empty() => (None, own(grid), own(grid), 0),
                Some(grid) => {
                    if let Some(p) = stage.pictures.get(&v.pic) {
                        let part = own(p.grid);
                        (Some(&p.frame), part, part, v.pic)
                    } else if let Some(s) = self.surfaces.get(&v.held)
                        && let Some((x, y)) = s.at
                    {
                        // As it is now, moving in: its whole frame, of which
                        // the view shows the part.
                        let [_, _, w, h] = whole(s);
                        let left = (f32::from(x) - f32::from(stage.area[0])) * cell.0;
                        let top = (f32::from(y) - f32::from(stage.area[1])) * cell.1;
                        (
                            Some(&s.frame),
                            own(grid),
                            [left, top, w, h],
                            s.doc_id() as u64 + 1,
                        )
                    } else {
                        continue;
                    }
                }
                None => {
                    let Some(s) = self.motion_frame(id, &v.src) else {
                        continue;
                    };
                    (Some(&s.frame), whole(s), whole(s), s.doc_id() as u64 + 1)
                }
            };
            let piece = Piece {
                hole: *hole,
                ..Piece::new(v, part, all, frame, key)
            };
            // A view of cells that they do not fill shows the terminal's
            // background there.
            if !hole && v.pin.is_some() && (!v.cells.is_empty() || v.fill.is_some()) {
                piece.margins(v, &mut shown);
            }
            shown.push(piece);
        }
        let crate::Rgb(r, g, b) = self.config.theme.bg;
        let of = |p: &Piece<'_>| p.view.fill.as_deref().and_then(color).unwrap_or([r, g, b]);
        let key = |[r, g, b]: [u8; 3]| 1 << 62 | u64::from(u32::from_be_bytes([0, r, g, b]));
        let fill_key = key([r, g, b]);
        let fills: BTreeMap<u64, Frame> = shown
            .iter()
            .filter(|p| p.margin)
            .map(of)
            .chain([[r, g, b]])
            .map(|c| (key(c), solid(c)))
            .collect();
        for p in shown.iter_mut().filter(|p| p.margin) {
            p.key = key(of(p));
            p.frame = fills.get(&p.key);
        }
        let ground = if stage.covers() {
            [r, g, b, 255]
        } else {
            [0; 4]
        };
        // At rest every hole shows the live grid, so one pose says it for
        // all of them. In software a moving stage shows its first alone.
        let grid = layers.iter().find_map(|l| stage.cell_pose(&l.view, &m));
        let holes = layers.iter().any(|l| l.hole);
        let accepted = if offer
            && (!holes || self.has_parts())
            && let Some(present) = feedback.as_deref_mut()
        {
            if stage.retained == 0 {
                stage.retained = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
            }
            let whole = Draw {
                key: fill_key,
                frame: fills.get(&fill_key),
                clip: crate::Rect { x: 0, y: 0, w, h },
                dest: [0., 0., w as f32, h as f32],
                alpha: 1.,
                cells: [0; 4],
                shot: 0,
            };
            // What is live at rest shows through holes in everything that
            // is drawn before it, the ground too.
            let mut draws: Vec<Draw> = Vec::new();
            if holes {
                draws.push(whole);
            }
            for p in &shown {
                let Some(clip) = paint::bounds(&p.view, m.scale, w, h) else {
                    continue;
                };
                if p.hole {
                    draws = draws.iter().flat_map(|d| without(d, clip)).collect();
                    continue;
                }
                let cells = if p.key == 0 {
                    match stage.cell_pose(&p.view, &m) {
                        Some(pose) => pose.source,
                        None => continue,
                    }
                } else {
                    [0; 4]
                };
                draws.push(Draw {
                    key: p.key,
                    frame: p.frame,
                    clip,
                    dest: p.view.r.map(|n| n * m.scale),
                    alpha: p.view.alpha,
                    cells,
                    shot: p.view.pic,
                });
            }
            // The terminal lets go of a picture of its cells that no draw
            // names. One that a turn may show again is named unseen.
            for shot in stage.shots() {
                if !draws.iter().any(|d| d.key == 0 && d.shot == shot) {
                    draws.push(Draw {
                        key: 0,
                        frame: None,
                        clip: crate::Rect {
                            x: 0,
                            y: 0,
                            w: 1,
                            h: 1,
                        },
                        dest: [0., 0., 1., 1.],
                        alpha: 0.,
                        cells: [0, 0, 1, 1],
                        shot,
                    });
                }
            }
            present(
                name,
                LayerUpdate {
                    generation: stage.retained,
                    sequence,
                    clip: crate::Rect { x: 0, y: 0, w, h },
                    origin: (0, 0),
                    offset: (0, 0),
                    panes: None,
                    content: LayerContent::Views {
                        needs: if swaps && !stage.again {
                            stage.needs()
                        } else {
                            0
                        },
                        ground: if holes { [0; 4] } else { ground },
                        draws,
                    },
                },
            )
        } else {
            false
        };
        if std::mem::take(&mut stage.first)
            && accepted
            && self.tells_shown
            && let Some(f) = &mut stage.flight
        {
            let pose = stage.grid.unwrap_or(now);
            f.hold = Some(Hold {
                sequence,
                pose,
                at: if self.tells_time {
                    pose
                } else {
                    now + interval * AHEAD
                },
                end: now + HOLD_MAX,
            });
        }
        if !accepted {
            if let Some(f) = &mut stage.flight {
                f.go(now);
            }
            stage.retained = 0;
            let flat: Vec<_> = shown.iter().map(|p| (&p.view, p.frame)).collect();
            paint::compose(&mut pixels, w, h, m.scale, &flat, ground);
            if let Some(pose) = grid {
                cells(pose);
            }
        }
        // Which time the pose of this scene is of, where a clock made it:
        // against the time the scene was shown, that is how far the
        // picture was from the curve.
        if crate::trace::on()
            && let Some(at) = stage.grid
        {
            crate::trace::instant(
                "blitz.pose",
                &[
                    ("generation", crate::trace::Arg::U(stage.retained)),
                    ("sequence", crate::trace::Arg::U(sequence)),
                    ("pose_t", crate::trace::Arg::U(crate::trace::time_of(at))),
                    ("named", crate::trace::Arg::U(u64::from(stage.ticked))),
                ],
            );
        }
        stage.visible = visible;
        let at_rest = stage.live();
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
        // At rest there is time to paint what a move will bring in.
        if at_rest {
            for (name, s) in self.surfaces.iter_mut() {
                if s.source_for == Some(id) && s.dirty && !s.placed && fits(s.cols, s.rows, m) {
                    crate::enter(&mut self.working, name);
                    s.render(&m, self.config.theme.dark, false, &mut self.renderers);
                }
            }
        }
    }

    /// Before `cmd` replaces, moves or removes a surface that a stage
    /// shows, keeps what it shows: the program may start a move in the same
    /// batch, and that shows the surface as it was.
    pub(crate) fn keep_pictures(&mut self, cmd: &hotty::Message) {
        let Some(name) = cmd.get("s") else {
            return;
        };
        if !matches!(cmd.action(), "doc" | "del" | "hide" | "place") {
            return;
        }
        let m = self.config.metrics;
        let Some(held) = self.surfaces.remove(name) else {
            return;
        };
        for stage in self.surfaces.values_mut().filter_map(|s| s.motion.as_mut()) {
            stage.keep_held(name, &held, &m);
        }
        self.surfaces.insert(name.to_string(), held);
    }
}

/// One pixel of a colour, to stretch.
fn solid([r, g, b]: [u8; 3]) -> Frame {
    Frame {
        width: 1,
        height: 1,
        rgba: vec![r, g, b, 255],
        generation: 1,
        timings: Default::default(),
    }
}

/// What is left of `d` around a hole, in up to four draws.
fn without<'a>(d: &Draw<'a>, hole: crate::Rect) -> Vec<Draw<'a>> {
    let c = d.clip;
    let (right, bottom) = (c.x + c.w, c.y + c.h);
    let x0 = hole.x.clamp(c.x, right);
    let x1 = (hole.x + hole.w).clamp(c.x, right);
    let y0 = hole.y.clamp(c.y, bottom);
    let y1 = (hole.y + hole.h).clamp(c.y, bottom);
    let part = |x: u32, y: u32, x_end: u32, y_end: u32| {
        (x_end > x && y_end > y).then(|| Draw {
            clip: crate::Rect {
                x,
                y,
                w: x_end - x,
                h: y_end - y,
            },
            ..*d
        })
    };
    if x0 == x1 || y0 == y1 {
        return part(c.x, c.y, right, bottom).into_iter().collect();
    }
    [
        part(c.x, c.y, right, y0),
        part(c.x, y0, x0, y1),
        part(x1, y0, right, y1),
        part(c.x, y1, right, bottom),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// One thing a view draws: the view with the rectangle of the whole frame,
/// clipped to what of it shows.
struct Piece<'a> {
    view: View,
    frame: Option<&'a Frame>,
    key: u64,
    margin: bool,
    /// What is there shows through the stage.
    hole: bool,
}

impl<'a> Piece<'a> {
    /// `part` of what is at `all` is what the view shows, stretched to it
    /// or pinned to a corner at its own size.
    fn new(v: &View, part: Rect4, all: Rect4, frame: Option<&'a Frame>, key: u64) -> Self {
        let mut view = v.clone();
        let [x, y, w, h] = v.r;
        let [pw, ph] = [part[2], part[3]];
        let [left, top, kx, ky] = match v.pin {
            None => [x, y, w / pw, h / ph],
            Some(pin) => {
                let top = match pin {
                    Pin::Tl => y,
                    Pin::Bl => y + h - ph,
                };
                [x, top, 1., 1.]
            }
        };
        view.r = [
            left + (all[0] - part[0]) * kx,
            top + (all[1] - part[1]) * ky,
            all[2] * kx,
            all[3] * ky,
        ];
        if v.pin.is_some() || all != part {
            // Nothing past the view, nor of the frame past the part.
            let shown = meet(v.r, [left, top, pw * kx, ph * ky]);
            view.clip = Some(v.clip.map_or(shown, |c| meet(c, shown)));
        }
        Piece {
            view,
            frame,
            key,
            margin: false,
            hole: false,
        }
    }

    /// The rest of `v` around this piece, in up to four strips.
    fn margins(&self, v: &View, out: &mut Vec<Piece<'a>>) {
        let [x, y, w, h] = v.r;
        let [a, b, c, d] = meet(v.r, self.view.r);
        let strips = [
            [x, y, w, b - y],
            [x, b + d, w, y + h - b - d],
            [x, b, a - x, d],
            [a + c, b, x + w - a - c, d],
        ];
        for r in strips.into_iter().filter(|r| r[2] > 0. && r[3] > 0.) {
            let mut view = v.clone();
            view.r = r;
            out.push(Piece {
                view,
                frame: None,
                key: 0,
                margin: true,
                hole: false,
            });
        }
    }
}

/// Where both are.
fn meet([a, b, w, h]: Rect4, [c, d, u, v]: Rect4) -> Rect4 {
    let (x, y) = (a.max(c), b.max(d));
    [
        x,
        y,
        ((a + w).min(c + u) - x).max(0.),
        ((b + h).min(d + v) - y).max(0.),
    ]
}

impl super::Stage {
    /// Nothing of a move is kept: every view shows what is there now.
    pub(super) fn thaw(&mut self) {
        self.shot = 0;
        self.pictures.clear();
        for v in self.plan.views.iter_mut().chain(&mut self.pose) {
            v.pic = 0;
        }
    }

    /// The surfaces its views hold.
    fn holds(&self) -> BTreeSet<String> {
        let via = self.plan.via.iter().flat_map(|r| &r.views);
        self.plan
            .views
            .iter()
            .chain(via)
            .chain(&self.pose)
            .filter(|v| !v.held.is_empty())
            .map(|v| v.held.clone())
            .collect()
    }

    /// Keeps what its views show of the surface `name`, `s`, at rest.
    fn keep_held(&mut self, name: &str, s: &Surface, m: &crate::Metrics) {
        let mut views = std::mem::take(&mut self.plan.views);
        let mut pose = std::mem::take(&mut self.pose);
        for v in views.iter_mut().chain(&mut pose) {
            if v.held == name && v.pic == 0 {
                self.picture(v, s, m);
            }
        }
        self.plan.views = views;
        self.pose = pose;
    }

    /// Gives each view that a move leaves from its picture, and lets go of
    /// those that none has any more.
    fn keep(&mut self, surfaces: &BTreeMap<String, Surface>, m: &crate::Metrics) {
        let mut flight = self.flight.as_mut().map(|f| std::mem::take(&mut f.from));
        let mut steer = self.steer.as_mut().map(|s| std::mem::take(&mut s.from));
        let by_route = self.scrubbed.is_some() || steer.is_some() || !self.pending.is_empty();
        let mut views = std::mem::take(&mut self.plan.views);
        let mut pose = std::mem::take(&mut self.pose);
        let moving = flight.iter_mut().chain(&mut steer).flatten();
        let own = views.iter_mut().chain(&mut pose).filter(|_| by_route);
        for v in moving.chain(own) {
            if v.pic != 0 || v.grid.is_none() {
                continue;
            }
            if !v.held.is_empty() {
                if let Some(s) = surfaces.get(&v.held) {
                    self.picture(v, s, m);
                }
                continue;
            }
            if self.shot == 0 {
                self.shot = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
            }
            v.pic = self.shot;
        }
        let used: Vec<u64> = flight
            .iter()
            .chain(&steer)
            .flatten()
            .chain(&views)
            .chain(&pose)
            .map(|v| v.pic)
            .collect();
        self.pictures.retain(|key, _| used.contains(key));
        if let (Some(f), Some(from)) = (&mut self.flight, flight) {
            f.from = from;
        }
        if let (Some(s), Some(from)) = (&mut self.steer, steer) {
            s.from = from;
        }
        self.plan.views = views;
        self.pose = pose;
    }

    /// The pictures of the cells that the move may still show.
    fn shots(&self) -> BTreeSet<u64> {
        let flight = self.flight.iter().flat_map(|f| &f.from);
        let steer = self.steer.iter().flat_map(|s| &s.from);
        flight
            .chain(steer)
            .chain(&self.plan.views)
            .chain(&self.pose)
            .filter(|v| v.grid.is_some() && v.held.is_empty() && v.pic != 0)
            .map(|v| v.pic)
            .collect()
    }

    /// Gives `v` a picture of its part of `s`, one for all that show the
    /// same part since the same moment.
    fn picture(&mut self, v: &mut View, s: &Surface, m: &crate::Metrics) {
        let Some(grid) = v.grid else {
            return;
        };
        let same = |p: &Picture| p.name == v.held && p.grid == grid && p.shot == self.shot;
        if let Some((key, _)) = self.pictures.iter().find(|(_, p)| same(p)) {
            v.pic = *key;
            return;
        }
        if let Some(frame) = part_of(s, grid, self.area, m) {
            let key = 1 << 63 | NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
            let picture = Picture {
                name: v.held.clone(),
                grid,
                shot: self.shot,
                frame,
            };
            self.pictures.insert(key, picture);
            v.pic = key;
        }
    }
}

/// The part of `s` on `grid`, cells of the stage at `area`, as it was last
/// presented.
fn part_of(s: &Surface, grid: [u16; 4], area: [u16; 4], m: &crate::Metrics) -> Option<Frame> {
    let (at_x, at_y) = s.at?;
    let [x, y, w, h] = grid.map(u32::from);
    let left = (x + u32::from(area[0])).checked_sub(at_x.into())? * m.cell_w;
    let top = (y + u32::from(area[1])).checked_sub(at_y.into())? * m.cell_h;
    let (w, h) = (w * m.cell_w, h * m.cell_h);
    let f = &s.frame;
    if left + w > f.width || top + h > f.height {
        return None;
    }
    Some(Frame {
        width: w,
        height: h,
        rgba: copy_part(&f.rgba, f.width, [left, top, w, h]),
        generation: 1,
        timings: Default::default(),
    })
}

/// The pixels of the part `[left, top, w, h]` of an RGBA8 image `width`
/// pixels wide, which holds it: in a buffer allocated once, at its size,
/// and copied in one piece where the part has the image's whole width, a
/// row at a time otherwise. Never a byte at a time: a stage takes this
/// picture of a surface it holds before the program's `doc`, `del`, `hide`
/// or `place` of it is carried out, and a conversation that fills a pane
/// has some 15 MB of pixels.
pub(super) fn copy_part(rgba: &[u8], width: u32, [left, top, w, h]: [u32; 4]) -> Vec<u8> {
    let (stride, left, w) = (width as usize * 4, left as usize * 4, w as usize * 4);
    let rows = &rgba[top as usize * stride..(top + h) as usize * stride];
    if w == stride {
        return rows.to_vec();
    }
    let mut out = Vec::with_capacity(w * h as usize);
    for row in rows.chunks_exact(stride) {
        out.extend_from_slice(&row[left..left + w]);
    }
    out
}
