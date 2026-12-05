//! Ink (SPEC §9.11): a provisional stroke under the pointer, which commits
//! in chunks as the program answers the rounds of its drag.

use std::collections::VecDeque;

use blitz_dom::{BaseDocument, NodeId};
use cssparser::{Parser, Token};
use kurbo::{BezPath, Rect};
use peniko::Color;
use style::context::QuirksMode;
use style::parser::{Parse, ParserContext};
use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
use style::values::specified::Color as SpecifiedColor;
use style_traits::ParsingMode;

/// A stroke's width where `--hotty-ink` gives none, in CSS pixels.
const WIDTH: f32 = 2.0;

pub(crate) struct Ink {
    /// The line, in CSS pixels of the surface: from the point the program
    /// has last, or from the press.
    points: Vec<(f32, f32)>,
    width: f32,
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
        Ink {
            points: vec![at],
            width,
            color,
            unsent: VecDeque::new(),
            sent: VecDeque::new(),
        }
    }

    /// The area of the line through `points`, in CSS pixels.
    fn area(&self, points: &[(f32, f32)]) -> Option<Rect> {
        let at = |p: &(f32, f32)| kurbo::Point::new(f64::from(p.0), f64::from(p.1));
        let first = at(points.first()?);
        let line = points
            .iter()
            .fold(Rect::from_points(first, first), |r, p| r.union_pt(at(p)));
        Some(line.inflate(f64::from(self.width), f64::from(self.width)))
    }

    /// A position the platform reported: returns what it changes.
    pub fn push(&mut self, at: (f32, f32)) -> Option<Rect> {
        if self.points.last() == Some(&at) {
            return None;
        }
        self.points.push(at);
        self.area(&self.points[self.points.len().saturating_sub(2)..])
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
        let left = self.area(&self.points[..=upto]);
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
        self.area(&self.points)
    }

    /// What of it shows: clipped to the border box of `node`.
    pub fn stroke(&self, doc: &BaseDocument, node: NodeId, scale: f64) -> Option<Stroke> {
        let r = doc.get_client_bounding_rect(node)?;
        if self.points.len() < 2 || self.width <= 0.0 {
            return None;
        }
        let at = |p: &(f32, f32)| (f64::from(p.0) * scale, f64::from(p.1) * scale);
        let mut path = BezPath::new();
        path.move_to(at(&self.points[0]));
        for p in &self.points[1..] {
            path.line_to(at(p));
        }
        Some(Stroke {
            clip: Rect::new(r.x, r.y, r.x + r.width, r.y + r.height).scale_from_origin(scale),
            path,
            width: f64::from(self.width) * scale,
            color: self.color,
        })
    }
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
