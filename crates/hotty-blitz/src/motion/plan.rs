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

#[derive(Clone, Deserialize)]
pub(super) struct View {
    pub id: String,
    /// The cells surface bound to this view.
    #[serde(default)]
    pub cells: String,
    /// Where that surface is, in cells of the stage (`Plan::bind`): the
    /// view shows those cells and not its `src`.
    #[serde(skip)]
    pub grid: Option<[u16; 4]>,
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
            let [a, b, w, h] = v.r;
            v.r = [x + a * k, y + b * k, w * k, h * k];
        }
        if !v.scroll.is_empty() {
            v.r[1] -= offsets.get(&v.scroll).copied().unwrap_or_default();
        }
        v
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
fn view_valid(v: &View, camera: bool) -> bool {
    let place = if v.cells.is_empty() {
        rect_valid(v.r)
    } else {
        let given = !v.r.into_iter().all(f32::is_nan);
        valid_name(&v.cells)
            && (!given || rect_valid(v.r))
            && !v.world
            && v.scroll.is_empty()
            && v.clip.is_none()
            && v.alpha == 1.
    };
    place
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
fn pose_valid(views: &[View], camera: Option<[f32; 3]>) -> bool {
    let mut ids = BTreeSet::new();
    views.len() <= MAX_VIEWS
        && camera_valid(camera)
        && views
            .iter()
            .all(|v| ids.insert(&v.id) && view_valid(v, camera.is_some()))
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
                views
                    .iter()
                    .all(|v| v.is_object() && v.get("hit").is_none_or(Value::is_object))
            })
    };
    whole(body)
        && pose(body)
        && body
            .get("routes")
            .is_none_or(|r| r.as_object().is_some_and(|r| r.values().all(pose)))
}

fn bad(why: &str) -> Error {
    ("EINVAL", format!("bad motion plan: {why}"))
}

impl Plan {
    pub(crate) fn read(body: &[u8]) -> Result<Self, Error> {
        if body.len() > MAX_BODY {
            return Err(bad("over 1 MiB"));
        }
        let mut rest = body;
        let shape: serde_json::Value =
            rmp_serde::from_read(&mut rest).map_err(|e| bad(&e.to_string()))?;
        if !rest.is_empty() || !shaped(&shape) {
            return Err(bad("not the map it is"));
        }
        let plan: Plan = rmp_serde::from_slice(body).map_err(|e| bad(&e.to_string()))?;
        if !(1..=crate::body::MAX_INT).contains(&plan.rev) {
            return Err(bad("rev"));
        }
        if plan.ms > 2000
            || !valid_name(&plan.reveal)
            || !valid_name(&plan.ack)
            || !plan.shift.into_iter().all(bounded)
        {
            return Err(bad("a field out of range"));
        }
        if !pose_valid(&plan.views, plan.camera) {
            return Err(bad("views"));
        }
        if plan.views.iter().filter(|v| !v.cells.is_empty()).count() > 1 {
            return Err(bad("more than one view of cells"));
        }
        if plan.routes.len() > MAX_ROUTES {
            return Err(bad("too many routes"));
        }
        for (name, r) in &plan.routes {
            let far = |x: f32| bounded(x) && x >= 0.;
            if name.is_empty()
                || !valid_name(name)
                || !pose_valid(&r.views, r.camera)
                || r.views.iter().any(|v| !v.cells.is_empty())
                || !r.shift.into_iter().all(bounded)
                || !far(r.threshold)
                || !far(r.distance)
            {
                return Err(bad(&format!("route {name:?}")));
            }
        }
        Ok(plan)
    }

    /// Every source its views name, the routes' too.
    pub(crate) fn sources(&self) -> impl Iterator<Item = &str> {
        self.views
            .iter()
            .chain(self.routes.values().flat_map(|r| &r.views))
            .map(|v| v.src.as_str())
            .filter(|s| !s.is_empty())
    }

    /// The cells surface it binds.
    pub(crate) fn cells(&self) -> Option<&str> {
        self.views
            .iter()
            .map(|v| v.cells.as_str())
            .find(|c| !c.is_empty())
    }

    /// Binds its view of cells to `grid`, the cells of the stage that the
    /// surface is on, each `cell` CSS pixels.
    pub(crate) fn bind(&mut self, grid: [u16; 4], cell: (f32, f32)) -> Result<(), Error> {
        let Some(v) = self.views.iter_mut().find(|v| !v.cells.is_empty()) else {
            return Ok(());
        };
        let at = grid_rect(grid, cell);
        let given = !v.r.into_iter().all(f32::is_nan);
        if given && v.r.iter().zip(at).any(|(a, b)| (a - b).abs() > AGREES) {
            return Err(bad("r is not where its cells are"));
        }
        v.r = at;
        v.grid = Some(grid);
        // Only the view with the same id takes the cells along, where the
        // destination has prepared nothing of its own.
        let id = v.id.clone();
        for r in self.routes.values_mut() {
            if let Some(v) = r.views.iter_mut().find(|v| v.id == id && v.src.is_empty()) {
                v.grid = Some(grid);
            }
        }
        Ok(())
    }
}

/// Where cells are, in CSS pixels.
pub(super) fn grid_rect(grid: [u16; 4], (w, h): (f32, f32)) -> Rect4 {
    let [x, y, c, r] = grid.map(f32::from);
    [x * w, y * h, c * w, r * h]
}
