//! Ink (SPEC §9.11): a provisional stroke under the pointer, which commits
//! in chunks as the program answers the rounds of its drag. It is as wide
//! as `--hotty-ink` says, or, `variable`, as wide at each point as the pen's
//! pressure there or the pointer's speed makes it.

use std::collections::VecDeque;

use blitz_dom::{BaseDocument, NodeId};
use cssparser::{Parser, Token};
use kurbo::{
    Affine, BezPath, Circle, CubicBez, ParamCurve, ParamCurveDeriv, Point, Rect, Shape, Vec2,
};
use peniko::Color;
use style::context::QuirksMode;
use style::parser::{Parse, ParserContext};
use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
use style::values::specified::Color as SpecifiedColor;
use style_traits::ParsingMode;

use crate::input::{self, Stamp};
use crate::scroll;

/// A stroke's width where `--hotty-ink` gives none, in CSS pixels.
const WIDTH: f32 = 2.0;

pub(crate) struct Ink {
    /// The line, in CSS pixels of the surface: from the point the program
    /// has last, or from the press.
    points: Vec<Point>,
    /// The point before the first, which the line's curve there needs.
    before: Option<Point>,
    /// As drawn: the element's transforms scale it. The most a variable
    /// stroke has.
    width: f64,
    variable: Option<Variable>,
    color: Color,
    /// The last point of each `drag` not yet sent, and of each sent, with
    /// the count it went with.
    unsent: VecDeque<usize>,
    sent: VecDeque<(u64, usize)>,
}

/// The widths of a variable stroke, and when its last sample was.
struct Variable {
    /// One for each of the line's points, which keeps it for good.
    widths: Vec<f64>,
    last: Stamp,
    at: Point,
}

/// How much of the base width a sample `apart` CSS pixels from the last
/// and `ms` after it has: from a quarter of it for a feather touch or a
/// fast move, to all of it for the full pressure or at rest.
fn share(pressure: Option<f32>, apart: f64, ms: i64) -> f64 {
    let p = match pressure {
        Some(p) => f64::from(p).clamp(0.0, 1.0),
        None if ms > 0 => 1.0 / (1.0 + apart / ms as f64),
        None => 1.0,
    };
    0.25 + 0.75 * p
}

/// A stroke to paint, in device pixels of the surface.
pub(crate) struct Stroke {
    pub clip: Rect,
    pub path: BezPath,
    /// How wide to stroke `path`; none to fill it.
    pub width: Option<f64>,
    pub color: Color,
}

impl Ink {
    /// The ink of `node`, an element with `data-ink`, pressed at `at`. A
    /// variable one has its press's stamp.
    pub fn new(doc: &BaseDocument, node: NodeId, at: (f32, f32), pressed: Option<Stamp>) -> Ink {
        let (width, color) = style_of(doc, node);
        let scale = scroll::drawn_by(doc, node).determinant().abs().sqrt();
        let width = f64::from(width) * scale;
        Ink {
            points: vec![point(at)],
            before: None,
            width,
            variable: pressed.map(|last| Variable {
                widths: vec![width * share(last.pressure, 0.0, 0)],
                last,
                at: point(at),
            }),
            color,
            unsent: VecDeque::new(),
            sent: VecDeque::new(),
        }
    }

    /// The line's piece from point `i` to the next, as a Bézier.
    fn piece(&self, i: usize) -> CubicBez {
        let before = match i {
            0 => self.before,
            _ => Some(self.points[i - 1]),
        };
        let (from, to) = (self.points[i], self.points[i + 1]);
        CubicBez::new(
            from,
            handle(from, to, before),
            handle(to, from, self.points.get(i + 2).copied()),
            to,
        )
    }

    /// The area of the line from point `from` to point `to`, in CSS pixels.
    fn area(&self, from: usize, to: usize) -> Option<Rect> {
        let first = *self.points.get(from)?;
        let line = (from..to).fold(Rect::from_points(first, first), |r, i| {
            r.union(self.piece(i).bounding_box())
        });
        Some(line.inflate(self.width, self.width))
    }

    /// A position the platform reported: returns what it changes.
    pub fn push(&mut self, at: (f32, f32)) -> Option<Rect> {
        let at = point(at);
        let last = self.points.len() - 1;
        let width = self.variable.as_mut().map(|v| {
            let now = input::stamp();
            let ms = now.ms_since(&v.last);
            let apart = v.at.distance(at);
            (v.last, v.at) = (now, at);
            self.width * share(now.pressure, apart, ms)
        });
        if self.points[last] == at {
            return None;
        }
        // The piece before the new one bends towards it.
        let from = last.saturating_sub(1);
        let was = self.area(from, last)?;
        self.points.push(at);
        if let Some(v) = &mut self.variable {
            v.widths.extend(width);
        }
        Some(was.union(self.area(from, last + 1)?))
    }

    /// A `drag` was made, which carries the line so far.
    pub fn mark(&mut self) {
        self.unsent.push_back(self.points.len() - 1);
    }

    pub fn owes(&self) -> bool {
        !self.unsent.is_empty()
    }

    /// The event that went with count `count` stands for `merged` of them.
    pub fn went(&mut self, count: u64, merged: u32) {
        let n = (merged as usize).min(self.unsent.len());
        if let Some(last) = self.unsent.drain(..n).next_back() {
            self.sent.push_back((count, last));
        }
    }

    /// The program answered up to `ack`: the line keeps the points no round
    /// answered carried, and the last one they did. Returns what it left.
    pub fn answered(&mut self, ack: u64) -> Option<Rect> {
        let mut upto = None;
        while let Some(&(count, point)) = self.sent.front() {
            if count > ack {
                break;
            }
            upto = Some(point);
            self.sent.pop_front();
        }
        let upto = upto.filter(|&p| p > 0)?;
        let left = self.area(0, upto);
        self.before = Some(self.points[upto - 1]);
        self.points.drain(..upto);
        if let Some(v) = &mut self.variable {
            v.widths.drain(..upto);
        }
        for point in self.unsent.iter_mut() {
            *point = point.saturating_sub(upto);
        }
        for (_, point) in self.sent.iter_mut() {
            *point = point.saturating_sub(upto);
        }
        left
    }

    /// All of it.
    pub fn bounds(&self) -> Option<Rect> {
        self.area(0, self.points.len() - 1)
    }

    /// What of it shows: clipped to the border box of `node`.
    pub fn stroke(&self, doc: &BaseDocument, node: NodeId, scale: f64) -> Option<Stroke> {
        let clip = scroll::drawn_rect(doc, node)?;
        if self.points.len() < 2 || self.width <= 0.0 {
            return None;
        }
        let mut path = match &self.variable {
            Some(v) => self.outline(&v.widths, scale),
            None => self.line(),
        };
        path.apply_affine(Affine::scale(scale));
        Some(Stroke {
            clip: clip.scale_from_origin(scale),
            path,
            width: self.variable.is_none().then_some(self.width * scale),
            color: self.color,
        })
    }

    /// The line itself, to be stroked.
    fn line(&self) -> BezPath {
        let mut path = BezPath::new();
        path.move_to(self.points[0]);
        for i in 0..self.points.len() - 1 {
            let c = self.piece(i);
            path.curve_to(c.p1, c.p2, c.p3);
        }
        path
    }

    /// The line as the shape it covers, `widths` wide at its points and
    /// between in proportion, to be filled (non-zero). Each short stretch is
    /// a quad that meets the next along an edge they share, so nothing is
    /// covered twice but where the line turns within its own width.
    fn outline(&self, widths: &[f64], scale: f64) -> BezPath {
        let mut path = BezPath::new();
        let n = self.points.len();
        let mut from: Option<Cut> = None;
        for i in 0..n - 1 {
            let c = self.piece(i);
            let steps = ((c.p3 - c.p0).hypot() * scale / 2.0)
                .ceil()
                .clamp(1.0, 32.0) as usize;
            for k in 0..=steps {
                let t = k as f64 / steps as f64;
                let at = c.eval(t);
                let along = direction(&c, t)
                    .or(from.as_ref().map(|f| f.along))
                    .unwrap_or(Vec2::new(1.0, 0.0));
                let to = Cut {
                    at,
                    along,
                    half: (widths[i] + (widths[i + 1] - widths[i]) * t) / 2.0,
                };
                if k > 0
                    && let Some(from) = &from
                {
                    from.quad(&to, &mut path);
                }
                from = Some(to);
            }
        }
        for (at, width) in [
            (self.points[0], widths[0]),
            (self.points[n - 1], widths[n - 1]),
        ] {
            disc(at, width / 2.0, &mut path);
        }
        path
    }
}

/// The line across a stroke at a point of it.
struct Cut {
    at: Point,
    /// A unit vector along the stroke.
    along: Vec2,
    half: f64,
}

impl Cut {
    fn left(&self) -> Point {
        self.at + self.along.turn_90() * self.half
    }
    fn right(&self) -> Point {
        self.at - self.along.turn_90() * self.half
    }

    /// The stretch from here to `to`. Where the line turns so sharply that
    /// one side runs backwards, discs round it instead.
    fn quad(&self, to: &Cut, path: &mut BezPath) {
        let along = to.at - self.at;
        let forward = |a: Point, b: Point| (b - a).dot(along) >= 0.0;
        let (a, b) = if forward(self.left(), to.left()) && forward(self.right(), to.right()) {
            ((self.left(), self.right()), (to.left(), to.right()))
        } else {
            disc(self.at, self.half, path);
            disc(to.at, to.half, path);
            let across = along.normalize().turn_90();
            if !across.is_finite() {
                return;
            }
            (
                (self.at + across * self.half, self.at - across * self.half),
                (to.at + across * to.half, to.at - across * to.half),
            )
        };
        path.move_to(a.0);
        path.line_to(a.1);
        path.line_to(b.1);
        path.line_to(b.0);
        path.close_path();
    }
}

/// A disc, which winds as [`Cut::quad`]'s do.
fn disc(at: Point, radius: f64, path: &mut BezPath) {
    path.extend(Circle::new(at, radius).path_elements(0.05));
}

/// Which way `c` goes at `t`; none where it goes nowhere.
fn direction(c: &CubicBez, t: f64) -> Option<Vec2> {
    let d = c.deriv().eval(t).to_vec2();
    let d = if d.hypot2() > 1e-12 { d } else { c.p3 - c.p0 };
    (d.hypot2() > 1e-12).then(|| d.normalize())
}

fn point((x, y): (f32, f32)) -> Point {
    Point::new(x.into(), y.into())
}

/// The Bézier handle at `p` of a centripetal Catmull-Rom curve's piece
/// between `p` and `to`, with `beyond` the point on `p`'s other side. The
/// curve goes through every point, and makes no loop however unevenly they
/// are spaced.
fn handle(p: Point, to: Point, beyond: Option<Point>) -> Point {
    let a = to - p;
    let Some(b) = beyond.map(|b| b - p).filter(|b| b.hypot2() > 0.0) else {
        return p + a / 3.0;
    };
    let (la, lb) = (a.hypot(), b.hypot());
    p + (a * lb - b * la) / (3.0 * lb.sqrt() * (lb.sqrt() + la.sqrt()))
}

/// `--hotty-ink: <length> <color>` of `node`, else 2px of its `color`.
fn style_of(doc: &BaseDocument, node: NodeId) -> (f32, Color) {
    let Some(styles) = doc.get_node(node).and_then(|n| n.primary_styles()) else {
        return (WIDTH, Color::BLACK);
    };
    let current = styles.get_inherited_text().color;
    let font = styles.get_font().font_size.computed_size().px();
    drop(styles);
    let value = doc.resolved_style_value(node, "--hotty-ink");
    let mut parser = Parser::new(value.trim());
    let root = doc
        .try_root_element()
        .and_then(|r| r.primary_styles())
        .map_or(font, |s| s.get_font().font_size.computed_size().px());
    let width = parser
        .try_parse(|p| -> Result<f32, ()> {
            match p.next().map_err(drop)? {
                Token::Number { value: 0.0, .. } => Ok(0.0),
                Token::Dimension { value, unit, .. } if *value >= 0.0 => {
                    Ok(*value * unit_px(unit, font, root).ok_or(())?)
                }
                _ => Err(()),
            }
        })
        .ok();
    let url = UrlExtraData::from(url::Url::parse("about:blank").expect("a URL"));
    let context = ParserContext::new(
        Origin::Author,
        &url,
        Some(CssRuleType::Style),
        ParsingMode::DEFAULT,
        QuirksMode::NoQuirks,
        Default::default(),
        None,
        None,
        Default::default(),
    );
    let color = parser
        .try_parse(|p| SpecifiedColor::parse(&context, p))
        .ok()
        .and_then(|c| c.to_computed_color(None).ok())
        .map_or(current, |c| c.resolve_to_absolute(&current));
    let c = color.to_color_space(style::color::ColorSpace::Srgb);
    (
        width.unwrap_or(WIDTH),
        Color::new([c.components.0, c.components.1, c.components.2, c.alpha]),
    )
}

/// The CSS pixels of one `unit` of a length.
fn unit_px(unit: &str, font: f32, root: f32) -> Option<f32> {
    Some(match unit.to_ascii_lowercase().as_str() {
        "px" => 1.0,
        "em" => font,
        "rem" => root,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        "in" => 96.0,
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn stamp(ms: u32, pressure: Option<f32>) -> Stamp {
        Stamp {
            at: Instant::now(),
            time: Some(ms),
            pressure,
        }
    }

    /// Ink 8 pixels wide at most, pressed at the origin.
    fn ink(pressure: Option<f32>) -> Ink {
        let last = stamp(1000, pressure);
        Ink {
            points: vec![Point::ZERO],
            before: None,
            width: 8.0,
            variable: Some(Variable {
                widths: vec![8.0 * share(pressure, 0.0, 0)],
                last,
                at: Point::ZERO,
            }),
            color: Color::BLACK,
            unsent: VecDeque::new(),
            sent: VecDeque::new(),
        }
    }

    fn push(ink: &mut Ink, at: (f32, f32), s: Stamp) {
        let _stamp = input::stamped(s);
        ink.push(at);
    }

    #[test]
    fn pressure_or_speed_makes_the_width_and_a_commit_keeps_it() {
        let mut pen = ink(Some(0.0));
        push(&mut pen, (10.0, 0.0), stamp(1001, Some(0.5)));
        push(&mut pen, (20.0, 0.0), stamp(1001, Some(2.0)));
        let widths = |i: &Ink| i.variable.as_ref().unwrap().widths.clone();
        assert_eq!(widths(&pen), [2.0, 5.0, 8.0]);

        let mut mouse = ink(None);
        // 1 px/ms, then no time at all, then at 3 px/ms.
        push(&mut mouse, (10.0, 0.0), stamp(1010, None));
        push(&mut mouse, (20.0, 0.0), stamp(1010, None));
        push(&mut mouse, (20.0, 30.0), stamp(1020, None));
        assert_eq!(widths(&mouse), [8.0, 5.0, 8.0, 3.5]);

        // The first two points commit: the rest is as wide as it was.
        mouse.unsent.push_back(2);
        mouse.went(1, 1);
        mouse.answered(1);
        assert_eq!(mouse.points.len(), 2);
        assert_eq!(widths(&mouse), [8.0, 3.5]);
    }

    /// How often the outline goes round a point.
    fn winds(path: &BezPath, x: f64, y: f64) -> i32 {
        path.winding(Point::new(x, y))
    }

    #[test]
    fn the_outline_is_as_wide_as_its_widths_and_has_no_gap_in_a_turn() {
        let mut line = ink(Some(1.0));
        push(&mut line, (40.0, 0.0), stamp(1001, Some(0.0)));
        let path = line.outline(&[8.0, 2.0], 1.0);
        for (x, half) in [(10.0, 3.25), (20.0, 2.5), (30.0, 1.75)] {
            for side in [-1.0, 1.0] {
                assert_eq!(winds(&path, x, side * (half - 0.1)), 1, "{x}");
                assert_eq!(winds(&path, x, side * (half + 0.1)), 0, "{x}");
            }
        }
        // Round ends.
        assert!(winds(&path, -3.8, 0.0) > 0 && winds(&path, -4.2, 0.0) == 0);

        // There and back within its own width.
        let mut turn = ink(None);
        for at in [(40.0, 0.0), (41.0, 1.0), (0.0, 3.0), (30.0, 30.0)] {
            push(&mut turn, at, stamp(1001, None));
        }
        let path = turn.outline(&[8.0; 5], 1.0);
        for i in 0..4 {
            for k in 0..=20 {
                let p = turn.piece(i).eval(f64::from(k) / 20.0);
                assert!(winds(&path, p.x + 0.01, p.y + 0.01) > 0, "{i} {k}");
            }
        }
    }
}
