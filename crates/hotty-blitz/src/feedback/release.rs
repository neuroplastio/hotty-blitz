//! `data-release` and `data-zoom` (SPEC §9.11): where a release and a
//! pinch settle, which the host does at once and the program confirms or
//! corrects, and how far a scale may go.

/// How long the pointer's velocity carries a release on, in milliseconds.
const PROJECT: f64 = 150.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    X,
    Y,
}

#[derive(Clone, Debug, PartialEq)]
enum Past {
    Px(f64),
    /// A share of the border box along the axis.
    Percent(f64),
}

/// The speed a coast keeps each millisecond: `coast` and `coast(fast)`.
const NORMAL: f64 = 0.998;
const FAST: f64 = 0.99;

#[derive(Clone, Debug, PartialEq, Default)]
enum Policy {
    #[default]
    Stay,
    /// The speed it keeps each millisecond.
    Coast(f64),
    Return,
    Grid(f64),
    Dismiss(Axis, Past),
    /// The axis, the program's property, and each value it may take with
    /// how it is written.
    Snap(Axis, String, Vec<(f64, String)>),
}

/// `data-zoom="<--p> minimum-scale=<min> maximum-scale=<max> [bounce]
/// [snap(v, …)]"`, its parts separated by spaces or commas: how far a
/// host's scale may take the program's, and where a pinch settles it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Zoom {
    /// The program's property: the scale it shows the content at.
    pub property: String,
    min: f64,
    max: f64,
    /// A pinch or a touchpad's Ctrl wheel shows a scale past a limit, with
    /// resistance, until it is let go.
    pub bounce: bool,
    /// The scales a pinch settles on, as written.
    snaps: Vec<(f64, String)>,
}

impl Zoom {
    pub fn new(value: &str) -> Option<Zoom> {
        let separator = |c: char| c == ',' || c.is_whitespace();
        let mut rest = value.trim_start_matches(separator);
        let mut next = || {
            if rest.is_empty() {
                return None;
            }
            // A `snap(…)` holds commas of its own.
            let call = rest.strip_prefix("snap").map(str::trim_start);
            let end = match call.filter(|a| a.starts_with('(')) {
                Some(_) => rest.find(')').map_or(rest.len(), |i| i + 1),
                None => rest.find(separator).unwrap_or(rest.len()),
            };
            let word = &rest[..end];
            rest = rest[end..].trim_start_matches(separator);
            Some(word)
        };
        let mut out = Zoom {
            property: custom(next()?)?,
            min: 0.0,
            max: f64::INFINITY,
            bounce: false,
            snaps: Vec::new(),
        };
        while let Some(word) = next() {
            if word == "bounce" {
                out.bounce = true;
            } else if let Some(args) = word.strip_prefix("snap") {
                let list = args.trim_start().strip_prefix('(')?.strip_suffix(')')?;
                out.snaps = snap_list(list).filter(|s| s.iter().all(|v| v.0 > 0.0))?;
            } else {
                let (name, n) = word.split_once('=')?;
                let n = number(n).filter(|&n| n > 0.0)?;
                match name {
                    "minimum-scale" => out.min = n,
                    "maximum-scale" => out.max = n,
                    _ => return None,
                }
            }
        }
        (out.max >= out.min).then_some(out)
    }

    /// The factor `by` as far as it may go over a host's scale of `others`,
    /// the property's `value` (1 when unset) times both within the limits.
    pub fn bound(&self, value: &str, others: f64, by: f64) -> f64 {
        let p = program_scale(value);
        (others * by).clamp(self.min / p, self.max / p) / others
    }

    /// What the host's scale settles on, `shown` being all of it and
    /// `value` the property's (1 when unset), and the snap as written: the
    /// one nearest the two together by ratio.
    pub fn settle(&self, value: &str, shown: f64) -> Option<(f64, String)> {
        let p = program_scale(value);
        let at = (p * shown).ln();
        self.snaps
            .iter()
            .min_by(|a, b| (a.0.ln() - at).abs().total_cmp(&(b.0.ln() - at).abs()))
            .map(|(n, written)| (n / p, written.clone()))
    }
}

/// The program's scale in `value`: 1 where it is unset.
fn program_scale(value: &str) -> f64 {
    number(value).filter(|&p| p > 0.0).unwrap_or(1.0)
}

/// The policies of a `data-release`, space-separated, each a word with or
/// without its parentheses; none where it holds anything else.
fn policies(value: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut rest = value.trim();
    while !rest.is_empty() {
        let word = rest
            .find(|c: char| !c.is_ascii_lowercase())
            .unwrap_or(rest.len());
        if word == 0 {
            return Vec::new();
        }
        let after = rest[word..].trim_start();
        let end = match after.strip_prefix('(') {
            Some(args) => match args.find(['(', ')']) {
                Some(i) if args[i..].starts_with(')') => rest.len() - args.len() + i + 1,
                _ => return Vec::new(),
            },
            None => word,
        };
        found.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    found
}

/// A drag's element as `data-release` found it at `dragstart`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Release {
    policy: Policy,
    /// Its border box and the surface's size, in CSS pixels.
    rect: [f64; 4],
    surface: (f64, f64),
    /// The root's scale: a grid's steps are the properties', which leave it
    /// out.
    root: [f64; 2],
    /// The `to` the program heard last, where it asked to with `aim`.
    pub aimed: Option<String>,
}

/// Where a release goes.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Settled {
    pub translate: [f64; 2],
    /// The property a snap writes, and its value.
    pub snap: Option<(String, String)>,
    /// `dragend`'s `to`.
    pub to: Option<String>,
}

impl Release {
    /// What `data-release` says of a drag, for an element whose border box
    /// is `rect` (x, y, width, height) on a surface of size `surface`, in a
    /// root scaled by `root`: its first policy. Anything else stays.
    pub fn new(value: &str, rect: [f64; 4], surface: (f64, f64), root: [f64; 2]) -> Release {
        Release {
            policy: policies(value)
                .into_iter()
                .find_map(parse)
                .unwrap_or_default(),
            rect,
            surface,
            root,
            aimed: None,
        }
    }

    /// Whether a release leaves what was dragged where the hand took it,
    /// a coast's carrying on included.
    pub fn stays(&self) -> bool {
        matches!(self.policy, Policy::Stay | Policy::Coast(_))
    }

    /// The speed a coast keeps each millisecond, where a release coasts.
    pub fn coast(&self) -> Option<f64> {
        match self.policy {
            Policy::Coast(rate) => Some(rate),
            _ => None,
        }
    }

    /// The program's property whose value a release starts from, if any.
    pub fn property(&self) -> Option<&str> {
        match &self.policy {
            Policy::Snap(_, property, _) => Some(property),
            _ => None,
        }
    }

    /// Whether a release has a `to` to name.
    pub fn chooses(&self) -> bool {
        matches!(self.policy, Policy::Dismiss(..) | Policy::Snap(..))
    }

    /// The translation shown while dragged `by`.
    pub fn dragged(&self, by: [f64; 2]) -> [f64; 2] {
        match self.policy {
            Policy::Grid(n) => [0, 1].map(|i| {
                let step = n * self.root[i];
                (by[i] / step).round() * step
            }),
            _ => by,
        }
    }

    /// Where a release after travelling `by` at `velocity` goes, the
    /// property's value being `value`.
    pub fn settle(&self, by: [f64; 2], velocity: [f64; 2], value: f64) -> Settled {
        let projected = [0, 1].map(|i| by[i] + velocity[i] * PROJECT);
        let mut out = Settled {
            translate: self.dragged(by),
            ..Settled::default()
        };
        match &self.policy {
            Policy::Stay | Policy::Coast(_) | Policy::Grid(_) => {}
            Policy::Return => out.translate = [0.0, 0.0],
            Policy::Dismiss(axis, past) => {
                let [x, y, w, h] = self.rect;
                let i = *axis as usize;
                let past = match past {
                    Past::Px(d) => *d,
                    Past::Percent(p) => [w, h][i] * p / 100.0,
                };
                out.translate = [0.0, 0.0];
                let to = if projected[i] > past {
                    out.translate[i] = [self.surface.0 - x, self.surface.1 - y][i];
                    ["right", "down"][i]
                } else if projected[i] < -past {
                    out.translate[i] = -[x + w, y + h][i];
                    ["left", "up"][i]
                } else {
                    "back"
                };
                out.to = Some(to.into());
            }
            Policy::Snap(axis, property, snaps) => {
                let i = *axis as usize;
                let at = value + projected[i];
                let nearest = snaps
                    .iter()
                    .min_by(|a, b| (a.0 - at).abs().total_cmp(&(b.0 - at).abs()));
                if let Some((_, written)) = nearest {
                    out.translate[i] = 0.0;
                    out.snap = Some((property.clone(), written.clone()));
                    out.to = Some(written.clone());
                }
            }
        }
        out
    }
}

fn number(s: &str) -> Option<f64> {
    s.trim().parse().ok().filter(|n: &f64| n.is_finite())
}

fn axis(s: &str) -> Option<Axis> {
    match s {
        "x" => Some(Axis::X),
        "y" => Some(Axis::Y),
        _ => None,
    }
}

fn custom(s: &str) -> Option<String> {
    let s = s.trim();
    (s.len() > 2 && s.starts_with("--") && !s.contains(char::is_whitespace)).then(|| s.to_string())
}

fn snap_list(list: &str) -> Option<Vec<(f64, String)>> {
    list.split(',')
        .map(|v| Some((number(v)?, v.trim().to_string())))
        .collect()
}

fn parse(value: &str) -> Option<Policy> {
    let value = value.trim();
    let call = |name: &str| {
        value
            .strip_prefix(name)?
            .trim_start()
            .strip_prefix('(')?
            .strip_suffix(')')
            .map(str::trim)
    };
    if value == "stay" {
        return Some(Policy::Stay);
    }
    if value == "coast" {
        return Some(Policy::Coast(NORMAL));
    }
    if let Some(speed) = call("coast") {
        return (speed == "fast").then_some(Policy::Coast(FAST));
    }
    if value == "return" {
        return Some(Policy::Return);
    }
    if let Some(n) = call("grid") {
        return number(n).filter(|&n| n > 0.0).map(Policy::Grid);
    }
    if let Some(args) = call("dismiss") {
        let (a, d) = args.split_once(char::is_whitespace)?;
        let d = d.trim();
        let past = match d.strip_suffix('%') {
            Some(p) => Past::Percent(number(p)?),
            None => Past::Px(number(d)?),
        };
        return Some(Policy::Dismiss(axis(a)?, past));
    }
    let args = call("snap")?;
    let (head, list) = args.split_once(':')?;
    let (a, property) = head.trim().split_once(char::is_whitespace)?;
    Some(Policy::Snap(axis(a)?, custom(property)?, snap_list(list)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(value: &str) -> Release {
        Release::new(value, [10.0, 20.0, 100.0, 40.0], (300.0, 200.0), [1.0, 1.0])
    }

    fn settle(value: &str, by: [f64; 2], velocity: [f64; 2], at: f64) -> Settled {
        release(value).settle(by, velocity, at)
    }

    #[test]
    fn a_dismiss_goes_past_the_edge_it_was_thrown_at() {
        let to = |by: f64| settle("dismiss(x 40%)", [by, 9.0], [0.0, 0.0], 0.0);
        assert_eq!(to(41.0).translate, [290.0, 0.0]);
        assert_eq!(to(-41.0).translate, [-110.0, 0.0]);
        assert_eq!(to(40.0).to.as_deref(), Some("back"));
        assert_eq!(to(40.0).translate, [0.0, 0.0]);
        // The velocity carries it on.
        let flicked = settle("dismiss(y 50)", [0.0, 20.0], [0.0, 0.3], 0.0);
        assert_eq!(flicked.to.as_deref(), Some("down"));
        assert_eq!(flicked.translate, [0.0, 180.0]);
    }

    #[test]
    fn a_snap_is_the_nearest_to_where_the_value_is_heading() {
        let s = settle(
            "snap(y --rest: 0, -200 , -400)",
            [5.0, -90.0],
            [0.0, -1.0],
            0.0,
        );
        assert_eq!(s.to.as_deref(), Some("-200"));
        assert_eq!(s.snap, Some(("--rest".into(), "-200".into())));
        assert_eq!(s.translate, [5.0, 0.0]);
    }

    #[test]
    fn a_grid_rounds_and_what_is_not_understood_stays() {
        assert_eq!(release("grid(20)").dragged([31.0, -11.0]), [40.0, -20.0]);
        for value in [
            "",
            "grid(0)",
            "grid(a)",
            "dismiss(z 3)",
            "snap(x p: 1)",
            "coast(slow)",
            "float",
        ] {
            assert_eq!(parse(value).unwrap_or_default(), Policy::Stay, "{value}");
        }
    }

    #[test]
    fn the_first_policy_stands_and_a_coast_stays() {
        assert_eq!(release("coast").coast(), Some(NORMAL));
        assert_eq!(release("coast(fast)").coast(), Some(FAST));
        assert_eq!(release("stay").coast(), None);
        assert!(release("coast").stays() && release("").stays());
        assert!(!release("return coast").stays());
        assert_eq!(release("return coast").coast(), None);
    }

    #[test]
    fn a_zoom_snaps_by_ratio_and_stops_at_its_limits() {
        let zoom = Zoom::new("--z snap(0.25, 0.5, 1, 2, 4)").unwrap();
        // 1.4 is nearer 1 than 2 by difference, nearer 1 by ratio too;
        // 1.45 is past their mean by ratio, not by difference.
        assert_eq!(zoom.settle("", 1.4), Some((1.0, "1".into())));
        assert_eq!(zoom.settle("", 1.45), Some((2.0, "2".into())));
        // The program shows it at 4 already: what the host adds is 2 / 4.
        assert_eq!(zoom.settle(" 4 ", 0.6), Some((0.5, "2".into())));
        let limits = Zoom::new(" --z, minimum-scale=0.5, maximum-scale=2 ").unwrap();
        assert_eq!(limits.bound("", 1.0, 0.1), 0.5);
        assert_eq!(limits.bound("4", 0.25, 4.0), 2.0);
        assert_eq!(limits.bound("4", 0.5, 0.5), 0.5);
        assert_eq!(limits.settle("", 1.0), None);
        assert_eq!(Zoom::new("--z").unwrap().bound("", 1.0, 100.0), 100.0);
        assert!(!limits.bounce);
        let all = Zoom::new("--z snap(1,2) bounce maximum-scale=2").unwrap();
        assert!(all.bounce);
        assert_eq!(all.settle("", 1.9), Some((2.0, "2".into())));
        for value in [
            "",
            "z minimum-scale=1",
            "--z 1 2",
            "--z minimum-scale=0",
            "--z minimum-scale=2 maximum-scale=1",
            "--z snap(0, 1)",
            "--z snap(1",
        ] {
            assert_eq!(Zoom::new(value), None, "{value}");
        }
    }
}
