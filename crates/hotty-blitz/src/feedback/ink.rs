//! Ink (SPEC §9.11): a provisional stroke under the pointer, which commits
//! in chunks as the program answers the rounds of its drag.

use std::collections::VecDeque;

use blitz_dom::{BaseDocument, NodeId};
use cssparser::{Parser, Token};
use kurbo::{Affine, BezPath, CubicBez, Point, Rect, Shape};
use peniko::Color;
use style::context::QuirksMode;
use style::parser::{Parse, ParserContext};
use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
use style::values::specified::Color as SpecifiedColor;
use style_traits::ParsingMode;

use crate::scroll;

/// A stroke's width where `--hotty-ink` gives none, in CSS pixels.
const WIDTH: f32 = 2.0;

pub(crate) struct Ink {
    /// The line, in CSS pixels of the surface: from the point the program
    /// has last, or from the press.
    points: Vec<Point>,
    /// The point before the first, which the line's curve there needs.
    before: Option<Point>,
    /// As drawn: the element's transforms scale it.
    width: f64,
    color: Color,
    /// The last point of each `drag` not yet sent, and of each sent, with
    /// the count it went with.
    unsent: VecDeque<usize>,
    sent: VecDeque<(u64, usize)>,
}

/// A stroke to paint, in device pixels of the surface.
pub(crate) struct Stroke {
    pub clip: Rect,
    pub path: BezPath,
    pub width: f64,
    pub color: Color,
}

impl Ink {
    /// The ink of `node`, an element with `data-ink`, pressed at `at`.
    pub fn new(doc: &BaseDocument, node: NodeId, at: (f32, f32)) -> Ink {
        let (width, color) = style_of(doc, node);
        let scale = scroll::drawn_by(doc, node).determinant().abs().sqrt();
        Ink {
            points: vec![point(at)],
            before: None,
            width: f64::from(width) * scale,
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
        if self.points[last] == at {
            return None;
        }
        // The piece before the new one bends towards it.
        let from = last.saturating_sub(1);
        let was = self.area(from, last)?;
        self.points.push(at);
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
        let mut path = BezPath::new();
        path.move_to(self.points[0]);
        for i in 0..self.points.len() - 1 {
            let c = self.piece(i);
            path.curve_to(c.p1, c.p2, c.p3);
        }
        path.apply_affine(Affine::scale(scale));
        Some(Stroke {
            clip: clip.scale_from_origin(scale),
            path,
            width: self.width * scale,
            color: self.color,
        })
    }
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
