//! A motion plan (SPEC §5.6): what the body of `a=place:motion=1` says,
//! read and checked. Nothing here draws or animates.

use super::{Error, Point, Rect4};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

/// The largest body a plan may have.
const MAX_BODY: usize = 1_048_576;
const MAX_ROUTES: usize = 128;
const MAX_VIEWS: usize = 512;
/// How far the resolved place of a cells view may be from the one given.
const AGREES: f32 = 0.5;

fn unit() -> f32 {
    1.
}
/// `ms` where a plan gives none, and of a route where the plan's is 0.
pub(super) fn duration() -> u32 {
    300
}
fn threshold() -> f32 {
    42.
}
fn distance() -> f32 {
    140.
}
fn whole() -> [f32; 2] {
    [0., 1.]
}
/// No `r`: only a view of cells may leave it out.
fn no_rect() -> Rect4 {
    [f32::NAN; 4]
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct Zone {
    pub tap: String,
    pub left: String,
    pub right: String,
    pub up: String,
    pub down: String,
    pub reorder: String,
    pub resize: String,
    pub tip: String,
}

/// The corner of a view that what it shows stays on, at its own size.
#[derive(Clone, Copy, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub(super) enum Pin {
    Tl,
    Bl,
}

/// Where a view that arrives without a match starts, each as in its place
/// if it is not given.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct From {
    pub r: Option<Rect4>,
    pub clip: Option<Rect4>,
    pub alpha: Option<f32>,
}

#[derive(Clone, Deserialize)]
pub(super) struct View {
    pub id: String,
    /// The cells surface bound to this view.
    #[serde(default)]
    pub cells: String,
    /// With `parts`: the part of its surface that this view shows, as its
    /// left column, top row, columns and rows. Without it, all of it.
    #[serde(default)]
    pub part: Option<[u16; 4]>,
    /// With `parts`: the placed surface this view shows.
    #[serde(default)]
    pub held: String,
    /// Where those cells, or that part of the held surface, are, in cells
    /// of the stage (`Plan::bind`): the view shows them and not its `src`.
    #[serde(skip)]
    pub grid: Option<[u16; 4]>,
    /// Which picture of them it shows while it moves (`Stage::keep`), and 0
    /// for what is there now.
    #[serde(skip)]
    pub pic: u64,
    #[serde(default)]
    pub pin: Option<Pin>,
    /// The part of the progress in which it goes to its place here.
    #[serde(default = "whole")]
    pub when: [f32; 2],
    /// In place of the pose's shift.
    #[serde(default)]
    pub from: Option<From>,
    /// `#rrggbb`, what a pinned view shows around what it holds.
    #[serde(default)]
    pub fill: Option<String>,
    #[serde(default)]
    pub src: String,
    #[serde(default = "no_rect")]
    pub r: Rect4,
    #[serde(default)]
    pub clip: Option<Rect4>,
    #[serde(default = "unit")]
    pub alpha: f32,
    #[serde(default)]
    pub world: bool,
    #[serde(default)]
    pub scroll: String,
    #[serde(default)]
    pub hit: Option<Zone>,
}

impl View {
    /// The view in the stage's CSS pixels.
    pub fn project(&self, camera: Option<[f32; 3]>, offsets: &BTreeMap<String, f32>) -> View {
        let mut v = self.clone();
        if self.world
            && let Some([x, y, k]) = camera
        {
            let seen = |[a, b, w, h]: Rect4| [x + a * k, y + b * k, w * k, h * k];
            v.r = seen(v.r);
            if let Some(r) = v.from.as_mut().and_then(|f| f.r.as_mut()) {
                *r = seen(*r);
            }
        }
        if !v.scroll.is_empty() {
            let offset = offsets.get(&v.scroll).copied().unwrap_or_default();
            v.r[1] -= offset;
            if let Some(r) = v.from.as_mut().and_then(|f| f.r.as_mut()) {
                r[1] -= offset;
            }
        }
        v
    }

    /// How far this view is on a move that is at `p`.
    pub fn progress(&self, p: f32) -> f32 {
        let [a, b] = self.when;
        if p >= b {
            1.
        } else {
            ((p - a) / (b - a)).max(0.)
        }
    }

    pub fn contains(&self, pt: Point) -> bool {
        fn inside([x, y, w, h]: Rect4, [a, b]: Point) -> bool {
            a >= x && b >= y && a < x + w && b < y + h
        }
        self.alpha > 0. && inside(self.r, pt) && self.clip.is_none_or(|clip| inside(clip, pt))
    }
}

#[derive(Deserialize, Default)]
pub(super) struct Route {
    pub views: Vec<View>,
    #[serde(default)]
    pub shift: Point,
    #[serde(default = "threshold")]
    pub threshold: f32,
    #[serde(default = "distance")]
    pub distance: f32,
    #[serde(default)]
    pub camera: Option<[f32; 3]>,
}

#[derive(Deserialize, Default)]
pub(crate) struct Plan {
    pub(super) rev: i64,
    pub(super) views: Vec<View>,
    #[serde(default)]
    pub(super) routes: BTreeMap<String, Route>,
    #[serde(default = "duration")]
    pub(super) ms: u32,
    #[serde(default)]
    pub(super) camera: Option<[f32; 3]>,
    #[serde(default)]
    pub(super) reveal: String,
    #[serde(default)]
    pub(super) ack: String,
    #[serde(default)]
    pub(super) shift: Point,
    /// With `parts`: the pose a move runs to before it lands in this one.
    #[serde(default)]
    pub(super) via: Option<Route>,
    #[serde(default)]
    pub(super) ease: Option<Ease>,
}

/// The red, green and blue of `#rrggbb`.
pub(super) fn color(s: &str) -> Option<[u8; 3]> {
    let hex = s
        .strip_prefix('#')
        .filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let n = u32::from_str_radix(hex, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

/// A curve as in CSS `cubic-bezier()`: x1, y1, x2, y2.
pub(crate) type Ease = [f32; 4];

pub(crate) fn ease_valid(e: Option<Ease>) -> bool {
    let y = -1.0..=2.;
    e.is_none_or(|[a, b, c, d]| {
        (0.0..=1.).contains(&a) && (0.0..=1.).contains(&c) && y.contains(&b) && y.contains(&d)
    })
}

/// Where the curve is at `t` of its time.
pub(super) fn eased(e: Option<Ease>, t: f32) -> f32 {
    let Some([x1, y1, x2, y2]) = e else {
        return 1. - (1. - t).powi(3);
    };
    if t <= 0. || t >= 1. {
        return t.clamp(0., 1.);
    }
    let at = |a: f32, b: f32, u: f32| {
        let v = 1. - u;
        3. * v * v * u * a + 3. * v * u * u * b + u * u * u
    };
    // x only grows with u.
    let (mut lo, mut hi) = (0., 1.);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.;
        if at(x1, x2, mid) < t {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    at(y1, y2, hi)
}

pub(super) fn valid_name(s: &str) -> bool {
    s.len() <= 64
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}
/// Not NaN, nor so far that a pixel is lost in an `f32`.
pub(super) fn bounded(x: f32) -> bool {
    x.abs() <= 1_000_000.
}
fn camera_valid(c: Option<[f32; 3]>) -> bool {
    c.is_none_or(|[x, y, k]| bounded(x) && bounded(y) && (0.035..=1.5).contains(&k))
}
fn rect_valid(r: Rect4) -> bool {
    r.into_iter().all(bounded) && r[2] > 0. && r[3] > 0.
}
/// Where a view stands: in the plan's own pose, in one of its routes, or in
/// the pose it moves through (`via`).
#[derive(Clone, Copy, PartialEq)]
enum Pose {
    Own,
    Route,
    Via,
}

fn view_valid(v: &View, camera: bool, pose: Pose) -> bool {
    let bound = !v.cells.is_empty() || !v.held.is_empty();
    let place = if bound {
        let given = !v.r.into_iter().all(f32::is_nan);
        let flat = !v.world && v.scroll.is_empty();
        pose != Pose::Route
            && valid_name(&v.cells)
            && valid_name(&v.held)
            && (v.cells.is_empty() || v.held.is_empty())
            && (!given || rect_valid(v.r))
            && flat
            && (pose == Pose::Via || (v.clip.is_none() && v.alpha == 1.))
    } else {
        rect_valid(v.r) && v.part.is_none()
    };
    let [a, b] = v.when;
    place
        && 0. <= a
        && a <= b
        && b <= 1.
        && v.from.as_ref().is_none_or(|f| {
            f.r.is_none_or(rect_valid)
                && f.clip.is_none_or(rect_valid)
                && f.alpha.is_none_or(|a| (0.0..=1.).contains(&a))
        })
        && v.fill.as_deref().is_none_or(|f| color(f).is_some())
        && !v.id.is_empty()
        && valid_name(&v.id)
        && valid_name(&v.src)
        && valid_name(&v.scroll)
        && (camera || !v.world)
        && v.clip.is_none_or(rect_valid)
        && (0.0..=1.).contains(&v.alpha)
        && v.hit.as_ref().is_none_or(|h| {
            [
                &h.tap, &h.left, &h.right, &h.up, &h.down, &h.tip, &h.reorder, &h.resize,
            ]
            .into_iter()
            .all(|s| valid_name(s))
        })
}
fn pose_valid(views: &[View], camera: Option<[f32; 3]>, pose: Pose) -> bool {
    let mut ids = BTreeSet::new();
    views.len() <= MAX_VIEWS
        && camera_valid(camera)
        && views
            .iter()
            .all(|v| ids.insert(&v.id) && view_valid(v, camera.is_some(), pose))
}

/// Whether what the types read from arrays too is the maps it must be, and
/// nothing in the body is nil (SPEC §3.3).
fn shaped(body: &serde_json::Value) -> bool {
    use serde_json::Value;
    fn whole(v: &Value) -> bool {
        match v {
            Value::Null => false,
            Value::Array(a) => a.iter().all(whole),
            Value::Object(o) => o.values().all(whole),
            _ => true,
        }
    }
    let pose = |p: &Value| {
        p.is_object()
            && p["views"].as_array().is_some_and(|views| {
                views.iter().all(|v| {
                    v.is_object()
                        && ["hit", "from"]
                            .iter()
                            .all(|k| v.get(k).is_none_or(Value::is_object))
                })
            })
    };
    whole(body)
        && pose(body)
        && body.get("via").is_none_or(pose)
        && body
            .get("routes")
            .is_none_or(|r| r.as_object().is_some_and(|r| r.values().all(pose)))
}

fn bad(why: &str) -> Error {
    ("EINVAL", format!("bad motion plan: {why}"))
}

impl Plan {
    /// `parts` says whether the host has that feature. Without it what the
    /// feature adds is unknown, and so ignored.
    pub(crate) fn read(body: &[u8], parts: bool) -> Result<Self, Error> {
        if body.len() > MAX_BODY {
            return Err(bad("over 1 MiB"));
        }
        let mut rest = body;
        let shape: serde_json::Value =
            rmp_serde::from_read(&mut rest).map_err(|e| bad(&e.to_string()))?;
        if !rest.is_empty() || !shaped(&shape) {
            return Err(bad("not the map it is"));
        }
        let mut plan: Plan = rmp_serde::from_slice(body).map_err(|e| bad(&e.to_string()))?;
        if !parts {
            plan.via = None;
            plan.ease = None;
            for v in plan.every_view() {
                v.part = None;
                v.held.clear();
                v.pin = None;
                v.when = whole();
                v.from = None;
                v.fill = None;
            }
        }
        if !(1..=crate::body::MAX_INT).contains(&plan.rev) {
            return Err(bad("rev"));
        }
        if plan.ms > 2000
            || !valid_name(&plan.reveal)
            || !valid_name(&plan.ack)
            || !plan.shift.into_iter().all(bounded)
            || !ease_valid(plan.ease)
        {
            return Err(bad("a field out of range"));
        }
        if !pose_valid(&plan.views, plan.camera, Pose::Own) {
            return Err(bad("views"));
        }
        let cells = plan.cells().unwrap_or_default();
        let own = plan.views.iter().filter(|v| !v.cells.is_empty());
        if own.clone().count() > 1 && own.clone().any(|v| v.cells != cells || v.part.is_none()) {
            return Err(bad("views of cells are parts of one surface"));
        }
        if cells.is_empty() && plan.views.iter().any(|v| !v.held.is_empty()) {
            return Err(bad("a held surface goes with a view of cells"));
        }
        if let Some(via) = &plan.via
            && (!pose_valid(&via.views, via.camera, Pose::Via)
                || !via.shift.into_iter().all(bounded)
                || via.views.iter().any(|v| {
                    !v.cells.is_empty() && v.cells != cells
                        || !v.held.is_empty() && cells.is_empty()
                }))
        {
            return Err(bad("via"));
        }
        if plan.routes.len() > MAX_ROUTES {
            return Err(bad("too many routes"));
        }
        for (name, r) in &plan.routes {
            let far = |x: f32| bounded(x) && x >= 0.;
            if name.is_empty()
                || !valid_name(name)
                || !pose_valid(&r.views, r.camera, Pose::Route)
                || !r.shift.into_iter().all(bounded)
                || !far(r.threshold)
                || !far(r.distance)
            {
                return Err(bad(&format!("route {name:?}")));
            }
        }
        Ok(plan)
    }

    pub(super) fn every_view(&mut self) -> impl Iterator<Item = &mut View> {
        self.views
            .iter_mut()
            .chain(self.routes.values_mut().flat_map(|r| &mut r.views))
            .chain(self.via.iter_mut().flat_map(|r| &mut r.views))
    }

    /// Whether it uses what `parts` adds to a pose.
    pub(crate) fn uses_parts(&self) -> bool {
        self.via.is_some()
            || self.ease.is_some()
            || self.views.iter().any(|v| {
                v.part.is_some()
                    || !v.held.is_empty()
                    || v.pin.is_some()
                    || v.from.is_some()
                    || v.when != whole()
            })
    }

    /// Every source its views name, the routes' too.
    pub(crate) fn sources(&self) -> impl Iterator<Item = &str> {
        self.views
            .iter()
            .chain(self.routes.values().flat_map(|r| &r.views))
            .chain(self.via.iter().flat_map(|r| &r.views))
            .map(|v| v.src.as_str())
            .filter(|s| !s.is_empty())
    }

    /// Every surface its views hold, the routes' too.
    pub(crate) fn held(&self) -> impl Iterator<Item = &str> {
        self.views
            .iter()
            .chain(self.routes.values().flat_map(|r| &r.views))
            .chain(self.via.iter().flat_map(|r| &r.views))
            .map(|v| v.held.as_str())
            .filter(|s| !s.is_empty())
    }

    /// The cells surface it binds.
    pub(crate) fn cells(&self) -> Option<&str> {
        self.views
            .iter()
            .map(|v| v.cells.as_str())
            .find(|c| !c.is_empty())
    }

    /// Binds its views of cells to `cells`, the cells of the stage that the
    /// surface is on, and its held views to where `held` says theirs are.
    /// The stage is `size` cells, and each is `cell` CSS pixels.
    pub(crate) fn bind(
        &mut self,
        cells: Option<Cells>,
        held: impl Fn(&str) -> Option<Cells>,
        size: (u16, u16),
        cell: (f32, f32),
    ) -> Result<(), Error> {
        let place = |v: &View| {
            let whole = if !v.held.is_empty() {
                held(&v.held).ok_or_else(|| bad("a held surface is not placed under the stage"))?
            } else if let Some(cells) = cells.filter(|_| !v.cells.is_empty()) {
                cells
            } else {
                return Ok(None);
            };
            within(whole, v.part, size)
                .map(Some)
                .ok_or_else(|| bad("a part is outside its surface or the stage"))
        };
        for v in self.via.iter_mut().flat_map(|r| &mut r.views) {
            v.grid = place(v)?;
            if let Some(grid) = v.grid.filter(|_| v.r.into_iter().all(f32::is_nan)) {
                v.r = grid_rect(grid, cell);
            }
        }
        for v in &mut self.views {
            let Some(grid) = place(v)? else {
                continue;
            };
            let at = grid_rect(grid, cell);
            let given = !v.r.into_iter().all(f32::is_nan);
            if given && v.r.iter().zip(at).any(|(a, b)| (a - b).abs() > AGREES) {
                return Err(bad("r is not where its cells are"));
            }
            v.r = at;
            v.grid = Some(grid);
            // Only the view with the same id takes the picture along, where
            // the destination has prepared nothing of its own.
            for r in self.routes.values_mut() {
                if let Some(d) = r
                    .views
                    .iter_mut()
                    .find(|d| d.id == v.id && d.src.is_empty())
                {
                    d.grid = Some(grid);
                    d.held.clone_from(&v.held);
                }
            }
        }
        Ok(())
    }
}

/// Left, top, columns and rows, from the stage's top left. A surface may
/// begin before it.
pub(super) type Cells = [i32; 4];

/// The cells of a stage of `size` that `part` of the surface at `whole` is
/// on.
fn within([x, y, w, h]: Cells, part: Option<[u16; 4]>, size: (u16, u16)) -> Option<[u16; 4]> {
    let [cx, cy, cw, ch] = part.map_or([0, 0, w, h], |p| p.map(i32::from));
    let inside = |at: i32, n: i32, of: i32| at >= 0 && n > 0 && at + n <= of;
    let (left, top) = (x + cx, y + cy);
    let ok = inside(cx, cw, w)
        && inside(cy, ch, h)
        && inside(left, cw, size.0.into())
        && inside(top, ch, size.1.into());
    ok.then(|| [left, top, cw, ch].map(|n| n as u16))
}

/// Where cells are, in CSS pixels.
pub(super) fn grid_rect(grid: [u16; 4], (w, h): (f32, f32)) -> Rect4 {
    let [x, y, c, r] = grid.map(f32::from);
    [x * w, y * h, c * w, r * h]
}
