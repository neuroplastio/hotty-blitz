//! Scrolling a document that asks to (SPEC §5.1, §5.3), as a page scrolls in
//! a browser; bringing an element into view (§6.1, `reveal`); and where an
//! element is in cells (§9: `area`), and whether it is shown (§9.5, `view`).
//!
//! A document scrolls along the axes it asked for and no other: Blitz locks
//! the others (fork patch 0014), so that nothing, not even a fragment link,
//! moves it there. What a wheel, a touch drag or a key scrolls is decided
//! here, not by Blitz: the innermost box that can still move that way,
//! from the pointer (or the focused element) outward, then the root, then
//! the terminal, unless `overscroll-behavior` stops it on the way.
//!
//! A scroll comes to rest as CSS Scroll Snap has it, in a box (or a root)
//! whose `scroll-snap-type` asks: Blitz picks the snap position
//! (mods/blitz/scroll-snap.md), and what the scroll meant decides which. A
//! key's line or page goes its way and rests past where it began, a page no
//! further than its step; Home and End, a thumb let go and `reveal` rest
//! nearest where they ended, `reveal` keeping its element in view; a wheel
//! gesture rests, past where it began, when it ends. The host's steps are
//! what they were; snapping is where they end.

use crate::body::{Area, MAX_INT};
use blitz_dom::node::ScrollbarWidth;
use blitz_dom::{
    BaseDocument, CopyStyleGetters as _, NodeId, Point, ScrollBehavior, ScrollSnapIntent,
};
use std::time::{Duration, Instant};
use style::computed_values::visibility::T as Visibility;
use style::custom_properties::Name;
use style::values::computed::{Overflow, OverscrollBehavior, TouchAction};

/// The axes a document asked to scroll along (`scroll`, SPEC §5.1): 1
/// vertically, 2 horizontally, 3 both. Anything else is none.
pub fn axes(value: Option<&str>) -> u8 {
    match value {
        Some("1") => 1,
        Some("2") => 2,
        Some("3") => 3,
        _ => 0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
}

impl Axis {
    /// The axis's bit in a document's `scroll` (SPEC §5.1).
    pub fn bit(self) -> u8 {
        match self {
            Axis::X => 2,
            Axis::Y => 1,
        }
    }
}

/// What scrolls: the viewport (the root's scroller), or an element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scroller {
    Viewport,
    Node(NodeId),
}

/// Where a gesture or a key goes (SPEC §5.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// This scroller takes it.
    Doc(Scroller),
    /// `overscroll-behavior` stopped it: nothing scrolls.
    Stop,
    /// It goes on to the terminal, as over the cells beneath (§9).
    Terminal,
}

/// The axis a delta mostly moves along, and which way: a gesture is
/// routed by it, as a browser routes a wheel.
pub fn main_axis(dx: f64, dy: f64) -> (Axis, f64) {
    let sign = |d: f64| if d == 0.0 { 0.0 } else { d.signum() };
    if dy.abs() >= dx.abs() {
        (Axis::Y, sign(dy))
    } else {
        (Axis::X, sign(dx))
    }
}

fn root(doc: &BaseDocument) -> Option<NodeId> {
    doc.try_root_element().map(|n| n.id)
}

fn overflow(doc: &BaseDocument, id: NodeId, axis: Axis) -> Overflow {
    doc.get_node(id)
        .and_then(|n| n.primary_styles())
        .map(|s| match axis {
            Axis::X => s.clone_overflow_x(),
            Axis::Y => s.clone_overflow_y(),
        })
        .unwrap_or(Overflow::Visible)
}

/// Whether an element's `overscroll-behavior` along `axis` keeps a scroll
/// that reaches its end from going further out.
fn contains(doc: &BaseDocument, id: NodeId, axis: Axis) -> bool {
    doc.get_node(id)
        .and_then(|n| n.primary_styles())
        .is_some_and(|s| {
            let b = match axis {
                Axis::X => s.slow_clone_overscroll_behavior_x(),
                Axis::Y => s.slow_clone_overscroll_behavior_y(),
            };
            b != OverscrollBehavior::Auto
        })
}

/// Whether `s`, at an edge along `axis`, shows its content past it (SPEC
/// §5.3, the band): it scrolls along `axis`, and its `overscroll-behavior`
/// there, the root element's for the viewport, is not `none`. One whose
/// content fits does not scroll, and does not bounce.
pub fn bounces(doc: &BaseDocument, s: Scroller, axes: u8, axis: Axis) -> bool {
    let Some(id) = element(doc, s) else {
        return false;
    };
    let (_, max) = state(doc, s, axes);
    let span = match axis {
        Axis::X => max.0,
        Axis::Y => max.1,
    };
    let none = doc
        .get_node(id)
        .and_then(|n| n.primary_styles())
        .is_some_and(|s| {
            let b = match axis {
                Axis::X => s.slow_clone_overscroll_behavior_x(),
                Axis::Y => s.slow_clone_overscroll_behavior_y(),
            };
            b == OverscrollBehavior::None
        });
    span >= 1.0 && !none
}

/// Whether the program's scrolls of `s`, and a key's, go to their target
/// over a short time: its computed `scroll-behavior` is `smooth`, the root
/// element's for the viewport (CSSOM View).
pub fn smooth(doc: &BaseDocument, s: Scroller) -> bool {
    element(doc, s)
        .and_then(|id| doc.get_node(id))
        .and_then(|n| n.primary_styles())
        .is_some_and(|s| {
            s.clone_scroll_behavior() == style::computed_values::scroll_behavior::T::Smooth
        })
}

/// The custom property, without its `--`, by which a document asks for a
/// wheel's notches to move its scrollers smoothly: `smooth`, and anything
/// else is at once. It inherits, as a custom property does. The name is
/// here and nowhere else.
pub const WHEEL_BEHAVIOR: &str = "hotty-wheel-behavior";

/// Whether a wheel's notch moves `s` to its target over a short time: its
/// computed [`WHEEL_BEHAVIOR`] is `smooth`, the root element's for the
/// viewport. Apart from `scroll-behavior`, which is the program's scrolls
/// and the keys' ([`smooth`]).
pub fn wheel_smooth(doc: &BaseDocument, s: Scroller) -> bool {
    element(doc, s)
        .and_then(|id| doc.get_node(id))
        .and_then(|n| n.primary_styles())
        .is_some_and(|s| {
            s.custom_properties()
                .get_for_cssom(&Name::from(WHEEL_BEHAVIOR))
                .and_then(|v| v.as_universal())
                .is_some_and(|v| v.css.trim().eq_ignore_ascii_case("smooth"))
        })
}

/// The length of `s`'s scrollport along `axis`, in CSS pixels.
pub fn port_along(doc: &BaseDocument, s: Scroller, axis: Axis) -> f64 {
    let (w, h) = port(doc, s);
    match axis {
        Axis::X => w,
        Axis::Y => h,
    }
}

/// Where a scroll that [`route`] stopped ([`Route::Stop`]) ended its way
/// outward from `from`: the box whose `overscroll-behavior` kept it, or,
/// where none did and it stopped past the root, the outermost scroller on
/// the way that scrolls along `axis`. That one shows the band, if it
/// [`bounces`]. None where nothing on the way scrolls along `axis`.
pub fn stopped_at(
    doc: &BaseDocument,
    from: Option<NodeId>,
    axes: u8,
    axis: Axis,
) -> Option<Scroller> {
    if axes & axis.bit() == 0 {
        return None;
    }
    let root = root(doc)?;
    let source = viewport_source(doc);
    let mut last = None;
    let mut cur = from.or(Some(root));
    while let Some(id) = cur {
        let node = doc.get_node(id)?;
        let next = node.parent;
        if !node.is_element() || source.is_some_and(|(_, body)| body == Some(id)) {
            cur = next;
            continue;
        }
        let (s, scrolls) = if id == root {
            let (src, _) = source.unwrap_or((root, None));
            let o = overflow(doc, src, axis);
            (
                Scroller::Viewport,
                !matches!(o, Overflow::Hidden | Overflow::Clip),
            )
        } else {
            let o = overflow(doc, id, axis);
            (
                Scroller::Node(id),
                matches!(o, Overflow::Auto | Overflow::Scroll),
            )
        };
        if scrolls {
            let (_, max) = state(doc, s, axes);
            let span = match axis {
                Axis::X => max.0,
                Axis::Y => max.1,
            };
            if span >= 1.0 {
                last = Some(s);
                if contains(doc, id, axis) {
                    return last;
                }
            }
        }
        if id == root {
            break;
        }
        cur = next;
    }
    last
}

/// The element whose overflow the viewport takes (CSS Overflow 3): the
/// root's, or the body's where the root's is `visible` both ways. The body
/// then scrolls nothing itself.
fn viewport_source(doc: &BaseDocument) -> Option<(NodeId, Option<NodeId>)> {
    let root = root(doc)?;
    let visible = |id| {
        overflow(doc, id, Axis::X) == Overflow::Visible
            && overflow(doc, id, Axis::Y) == Overflow::Visible
    };
    if !visible(root) {
        return Some((root, None));
    }
    let body = doc.get_node(root)?.children.iter().copied().find(|&c| {
        doc.get_node(c)
            .and_then(|n| n.element_data())
            .is_some_and(|e| &*e.name.local == "body")
    });
    Some((body.unwrap_or(root), body))
}

/// The offset of a scroller, and how far it can go, in CSS pixels. Along an
/// axis the document did not ask for, nothing can.
pub fn state(doc: &BaseDocument, s: Scroller, axes: u8) -> ((f64, f64), (f64, f64)) {
    let (at, max) = match s {
        Scroller::Viewport => {
            let at = doc.viewport_scroll();
            let Some(root) = doc.try_root_element() else {
                return ((0.0, 0.0), (0.0, 0.0));
            };
            let l = root.final_layout();
            let w = l.size.width.max(l.scrollable_overflow_rect.right()) as f64;
            let h = l.size.height.max(l.scrollable_overflow_rect.bottom()) as f64;
            let vp = doc.viewport();
            let scale = vp.scale_f64();
            let (vw, vh) = (
                vp.window_size.0 as f64 / scale,
                vp.window_size.1 as f64 / scale,
            );
            ((at.x, at.y), ((w - vw).max(0.0), (h - vh).max(0.0)))
        }
        Scroller::Node(id) => {
            let Some(n) = doc.get_node(id) else {
                return ((0.0, 0.0), (0.0, 0.0));
            };
            let at = n.scroll_offset();
            let l = n.final_layout();
            (
                (at.x, at.y),
                (l.scroll_width() as f64, l.scroll_height() as f64),
            )
        }
    };
    let keep = |bit: u8, v: f64| if axes & bit != 0 { v } else { 0.0 };
    (at, (keep(2, max.0), keep(1, max.1)))
}

/// The size of a scroller's scrollport, in CSS pixels: what a page of a
/// key's scroll is a part of.
fn port(doc: &BaseDocument, s: Scroller) -> (f64, f64) {
    match s {
        Scroller::Viewport => {
            let vp = doc.viewport();
            let scale = vp.scale_f64();
            (
                vp.window_size.0 as f64 / scale,
                vp.window_size.1 as f64 / scale,
            )
        }
        Scroller::Node(id) => doc.get_node(id).map_or((0.0, 0.0), |n| {
            let l = n.final_layout();
            (
                (l.size.width - l.border.left - l.border.right) as f64,
                (l.size.height - l.border.top - l.border.bottom) as f64,
            )
        }),
    }
}

/// Whether `s` can still move along `axis`, `sign`'s way.
fn can_move(doc: &BaseDocument, s: Scroller, axes: u8, axis: Axis, sign: f64) -> bool {
    let (at, max) = state(doc, s, axes);
    let (at, max) = match axis {
        Axis::X => (at.0, max.0),
        Axis::Y => (at.1, max.1),
    };
    if sign > 0.0 {
        at < max - 0.5
    } else if sign < 0.0 {
        at > 0.5
    } else {
        false
    }
}

/// Where a scroll along `axis`, `sign`'s way, from `from` (an element, or
/// the root for none) goes in a document that scrolls along `axes`: the
/// innermost box, from `from` outward, that the user scrolls along it
/// (`overflow` `auto` or `scroll`; the root's unless `hidden` or `clip`),
/// that overflows there, and that can still move that way. At a box that
/// cannot, it stops if the box's `overscroll-behavior` is `contain` or
/// `none`, and goes on outward otherwise. Past the root, and along an axis
/// the document did not ask for, it is the terminal's.
pub fn route(
    doc: &BaseDocument,
    from: Option<NodeId>,
    axes: u8,
    axis: Axis,
    sign: f64,
    stop_at_edge: bool,
) -> Route {
    if sign == 0.0 || axes & axis.bit() == 0 {
        return Route::Terminal;
    }
    let Some(root) = root(doc) else {
        return Route::Terminal;
    };
    let source = viewport_source(doc);
    let mut cur = from.or(Some(root));
    while let Some(id) = cur {
        let Some(node) = doc.get_node(id) else { break };
        let next = node.parent;
        if !node.is_element() || source.is_some_and(|(_, body)| body == Some(id)) {
            cur = next;
            continue;
        }
        let (s, scrolls, style) = if id == root {
            let (src, _) = source.unwrap_or((root, None));
            let o = overflow(doc, src, axis);
            (
                Scroller::Viewport,
                !matches!(o, Overflow::Hidden | Overflow::Clip),
                root,
            )
        } else {
            let o = overflow(doc, id, axis);
            (
                Scroller::Node(id),
                matches!(o, Overflow::Auto | Overflow::Scroll),
                id,
            )
        };
        if scrolls {
            let (_, max) = state(doc, s, axes);
            let span = match axis {
                Axis::X => max.0,
                Axis::Y => max.1,
            };
            if span >= 1.0 {
                if can_move(doc, s, axes, axis, sign) {
                    return Route::Doc(s);
                }
                if contains(doc, style, axis) {
                    return Route::Stop;
                }
            }
        }
        if id == root {
            break;
        }
        cur = next;
    }
    if stop_at_edge {
        Route::Stop
    } else {
        Route::Terminal
    }
}

/// Whether `id` is an element the user scrolls in a document that scrolls
/// along `axes` (SPEC §5.3): its `overflow` is `auto` or `scroll` along one
/// of them. In a document that scrolls along none, nothing does.
fn scrolls(doc: &BaseDocument, id: NodeId, axes: u8) -> bool {
    [Axis::X, Axis::Y].into_iter().any(|a| {
        axes & a.bit() != 0 && matches!(overflow(doc, id, a), Overflow::Auto | Overflow::Scroll)
    })
}

/// The pans a touch on `from` may make, (horizontal, vertical), as Pointer
/// Events determine them from CSS `touch-action` (SPEC §9.1): the values of
/// `from` and of its ancestors up to the nearest element that scrolls
/// (§5.3), or the root, all of them. `pan-x` allows a horizontal pan,
/// `pan-y` a vertical one, `auto` and `manipulation` both, and any other
/// value (`none`, `pinch-zoom`) neither. Stylo parses no `pan-left`,
/// `pan-right`, `pan-up` or `pan-down`: a declaration with them is
/// invalid, and leaves the value it would have replaced.
pub fn touch_pans(doc: &BaseDocument, from: NodeId, axes: u8) -> (bool, bool) {
    let root = root(doc);
    let (mut x, mut y) = (true, true);
    let mut cur = Some(from);
    while let Some(id) = cur {
        let Some(node) = doc.get_node(id) else { break };
        if node.is_element() {
            if let Some(style) = node.primary_styles() {
                let t = style.clone_touch_action();
                let both = t.intersects(TouchAction::AUTO | TouchAction::MANIPULATION);
                x &= both || t.contains(TouchAction::PAN_X);
                y &= both || t.contains(TouchAction::PAN_Y);
            }
            if Some(id) == root || scrolls(doc, id, axes) {
                break;
            }
        }
        cur = node.parent;
    }
    (x, y)
}

/// The element whose scroll `s` is, for Blitz: the root's for the viewport.
fn element(doc: &BaseDocument, s: Scroller) -> Option<NodeId> {
    match s {
        Scroller::Viewport => root(doc),
        Scroller::Node(id) => Some(id),
    }
}

/// Scrolls `s` to (`x`, `y`), clamped; true if it moved. It comes to rest
/// as `snap` says where `s` snaps, and with `None` it has not come to rest
/// (a gesture under way, a thumb held), and does not snap yet.
pub fn scroll_to(
    doc: &mut BaseDocument,
    s: Scroller,
    x: f64,
    y: f64,
    snap: Option<ScrollSnapIntent>,
) -> bool {
    let Some(id) = element(doc, s) else {
        return false;
    };
    let before = state(doc, s, 3).0;
    doc.scroll_to_with_snap(id, x.max(0.0), y.max(0.0), ScrollBehavior::Instant, snap);
    state(doc, s, 3).0 != before
}

/// Scrolls `s` by (`dx`, `dy`) CSS pixels along the asked axes, clamped;
/// true if it moved. A gesture's or a thumb's: it snaps when it comes to
/// rest ([`snap_at_rest`]).
pub fn scroll_by(doc: &mut BaseDocument, s: Scroller, axes: u8, dx: f64, dy: f64) -> bool {
    step(doc, s, axes, dx, dy, None)
}

/// Scrolls `s` by (`dx`, `dy`) along the asked axes, and it comes to rest
/// as `snap` says.
fn step(
    doc: &mut BaseDocument,
    s: Scroller,
    axes: u8,
    dx: f64,
    dy: f64,
    snap: Option<ScrollSnapIntent>,
) -> bool {
    let ((x, y), _) = state(doc, s, axes);
    let dx = if axes & 2 != 0 { dx } else { 0.0 };
    let dy = if axes & 1 != 0 { dy } else { 0.0 };
    scroll_to(doc, s, x + dx, y + dy, snap)
}

/// A scroll of `s` that began at offset `from` (a wheel gesture's, a
/// thumb's) comes to rest where it is, as `intent` says: where `s` snaps,
/// at its snap position (CSS Scroll Snap). True if that moved it.
pub fn snap_at_rest(
    doc: &mut BaseDocument,
    s: Scroller,
    from: (f64, f64),
    intent: ScrollSnapIntent,
) -> bool {
    let Some(id) = element(doc, s) else {
        return false;
    };
    let (x, y) = state(doc, s, 3).0;
    let from = Point {
        x: from.0,
        y: from.1,
    };
    let to = doc.scroll_snap_position(id, from, Point { x, y }, intent);
    (to.x, to.y) != (x, y) && scroll_to(doc, s, to.x, to.y, None)
}

/// Where a scroll of `s` that began at offset `from` and would end at `to`
/// comes to rest, as `intent` says: `to`, or where `s` snaps, a snap
/// position (CSS Scroll Snap). Nothing moves. None where `s` is no more.
pub fn snap_target(
    doc: &BaseDocument,
    s: Scroller,
    from: (f64, f64),
    to: (f64, f64),
    intent: ScrollSnapIntent,
) -> Option<(f64, f64)> {
    let id = element(doc, s).filter(|&id| doc.get_node(id).is_some())?;
    let from = Point {
        x: from.0,
        y: from.1,
    };
    let to = doc.scroll_snap_position(id, from, Point { x: to.0, y: to.1 }, intent);
    Some((to.x, to.y))
}

/// What a key a browser scrolls with does (SPEC §5.3): along which axis,
/// which way, and how far.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyScroll {
    pub axis: Axis,
    pub sign: f64,
    pub by: KeyStep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyStep {
    Line,
    Page,
    /// Half the scrollport: no key a browser scrolls with, only a scroll
    /// action (SPEC §10.2).
    HalfPage,
    End,
}

/// A line of an arrow key, in CSS pixels, as Chromium has it.
const LINE_PX: f64 = 40.0;
/// The part of the scrollport a page moves, as Chromium has it.
const PAGE_FRACTION: f64 = 0.875;

pub fn key_scroll(key: &crate::Key) -> Option<KeyScroll> {
    use crate::KeyName as K;
    let m = key.mods;
    if m.ctrl || m.alt || m.super_ {
        return None;
    }
    let (axis, sign, by) = match (&key.name, m.shift) {
        (K::Space, true) => (Axis::Y, -1.0, KeyStep::Page),
        (_, true) => return None,
        (K::Down, _) => (Axis::Y, 1.0, KeyStep::Line),
        (K::Up, _) => (Axis::Y, -1.0, KeyStep::Line),
        (K::Right, _) => (Axis::X, 1.0, KeyStep::Line),
        (K::Left, _) => (Axis::X, -1.0, KeyStep::Line),
        (K::PageDown | K::Space, _) => (Axis::Y, 1.0, KeyStep::Page),
        (K::PageUp, _) => (Axis::Y, -1.0, KeyStep::Page),
        (K::End, _) => (Axis::Y, 1.0, KeyStep::End),
        (K::Home, _) => (Axis::Y, -1.0, KeyStep::End),
        _ => return None,
    };
    Some(KeyScroll { axis, sign, by })
}

/// What a scroll action of a keymap does (SPEC §10.2, scrolling keys): as
/// the key a browser scrolls with that way, or half a page.
pub fn action_scroll(action: &str) -> Option<KeyScroll> {
    let (axis, sign, by) = match action {
        "scroll-up" => (Axis::Y, -1.0, KeyStep::Line),
        "scroll-down" => (Axis::Y, 1.0, KeyStep::Line),
        "scroll-left" => (Axis::X, -1.0, KeyStep::Line),
        "scroll-right" => (Axis::X, 1.0, KeyStep::Line),
        "scroll-page-up" => (Axis::Y, -1.0, KeyStep::Page),
        "scroll-page-down" => (Axis::Y, 1.0, KeyStep::Page),
        "scroll-half-page-up" => (Axis::Y, -1.0, KeyStep::HalfPage),
        "scroll-half-page-down" => (Axis::Y, 1.0, KeyStep::HalfPage),
        "scroll-start" => (Axis::Y, -1.0, KeyStep::End),
        "scroll-end" => (Axis::Y, 1.0, KeyStep::End),
        _ => return None,
    };
    Some(KeyScroll { axis, sign, by })
}

/// Scrolls `s` as key scroll `k` does, and it comes to rest as CSS Scroll
/// Snap has a key's: a line or a page goes its way, a page no further than
/// its step where it can, and Home and End end where they go.
pub fn scroll_key(doc: &mut BaseDocument, s: Scroller, axes: u8, k: KeyScroll) -> bool {
    let (w, h) = port(doc, s);
    let len = match k.axis {
        Axis::X => w,
        Axis::Y => h,
    };
    let by = match k.by {
        KeyStep::Line => LINE_PX,
        KeyStep::Page => (len * PAGE_FRACTION).max(1.0),
        KeyStep::HalfPage => (len / 2.0).max(1.0),
        // To the end: as far as there is.
        KeyStep::End => f64::MAX / 4.0,
    } * k.sign;
    let snap = Some(match k.by {
        KeyStep::Line => ScrollSnapIntent::Direction,
        KeyStep::Page | KeyStep::HalfPage => ScrollSnapIntent::Page,
        KeyStep::End => ScrollSnapIntent::EndPosition,
    });
    match k.axis {
        Axis::X => step(doc, s, axes, by, 0.0, snap),
        Axis::Y => step(doc, s, axes, 0.0, by, snap),
    }
}

/// The offset that brings `[start, end)` into a scrollport `[at, at+len)`
/// with the least movement, as CSSOM View's `block: "nearest"` does: an
/// edge out of the port is aligned with it where the element fits, and the
/// other edge where it does not; one that covers the port stays put.
fn nearest(at: f64, len: f64, start: f64, end: f64) -> f64 {
    let (above, below) = (start < at, end > at + len);
    let fits = end - start <= len;
    match (above, below) {
        (true, true) | (false, false) => at,
        (true, false) if fits => start,
        (false, true) if !fits => start,
        _ => end - len,
    }
}

/// Where an element is brought into view along a box's block axis (SPEC
/// §6.1, `reveal`): its top at the top of the box, its bottom at the bottom,
/// or by as little as brings it into view, as CSSOM View's `block` does
/// with `start`, `end` and `nearest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    End,
    Nearest,
}

impl Align {
    /// A `reveal`'s payload (SPEC §6.1): `start`, `end`, or none, as
    /// written; anything else is none of them.
    pub fn parse(payload: &str) -> Option<Align> {
        match payload {
            "start" => Some(Align::Start),
            "end" => Some(Align::End),
            "" => Some(Align::Nearest),
            _ => None,
        }
    }
}

/// Which boxes [`into_view`] scrolls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boxes {
    /// Every box that clips, `overflow: hidden` included, and the
    /// viewport: focus, as a browser scrolls a focused element into view.
    Clipping,
    /// Only what scrolls (SPEC §5.3), along the axes the document asked
    /// for: the root unless its overflow is `hidden` or `clip`, and the
    /// elements whose overflow is `auto` or `scroll`. `reveal`'s (§6.1).
    Scrolling,
}

/// Scrolls every box that holds `id`, from the innermost out to the
/// viewport, so that it is in view where it can be, along the axes the
/// document asked for: along the block axis as `align` says, and across by
/// as little as it can. Focus scrolls an element into view (SPEC §5.3) with
/// [`Align::Nearest`] and [`Boxes::Clipping`]; `reveal` (§6.1) as its
/// payload says, and only what scrolls. A box that snaps comes to rest at the
/// snap position nearest that which keeps the element in view. Returns the
/// scrollers that moved.
pub fn into_view(
    doc: &mut BaseDocument,
    id: NodeId,
    axes: u8,
    align: Align,
    boxes: Boxes,
) -> Vec<Scroller> {
    let mut moved = Vec::new();
    if axes == 0 {
        return moved;
    }
    let snap = Some(ScrollSnapIntent::IntoView(id));
    let Some(root) = root(doc) else {
        return moved;
    };
    let source = viewport_source(doc);
    let mut cur = doc.get_node(id).and_then(|n| n.parent);
    while let Some(n) = cur {
        if n == root {
            break;
        }
        let Some(node) = doc.get_node(n) else { break };
        cur = node.parent;
        // A body whose overflow is the viewport's scrolls nothing itself.
        if boxes == Boxes::Scrolling && source.is_some_and(|(_, body)| body == Some(n)) {
            continue;
        }
        let along = |a: Axis| {
            let o = overflow(doc, n, a);
            match boxes {
                Boxes::Clipping => !matches!(o, Overflow::Visible | Overflow::Clip),
                Boxes::Scrolling => {
                    axes & a.bit() != 0 && matches!(o, Overflow::Auto | Overflow::Scroll)
                }
            }
        };
        let along = (along(Axis::X), along(Axis::Y));
        if (along.0 || along.1)
            && let Some((x, y)) = target(doc, id, Scroller::Node(n), axes, align, along)
            && scroll_to(doc, Scroller::Node(n), x, y, snap)
        {
            moved.push(Scroller::Node(n));
        }
    }
    let along = match boxes {
        Boxes::Clipping => (true, true),
        Boxes::Scrolling => {
            let (src, _) = source.unwrap_or((root, None));
            let along = |a: Axis| {
                axes & a.bit() != 0
                    && !matches!(overflow(doc, src, a), Overflow::Hidden | Overflow::Clip)
            };
            (along(Axis::X), along(Axis::Y))
        }
    };
    if (along.0 || along.1)
        && let Some((x, y)) = target(doc, id, Scroller::Viewport, axes, align, along)
        && scroll_to(doc, Scroller::Viewport, x, y, snap)
    {
        moved.push(Scroller::Viewport);
    }
    moved
}

/// The offset of scroller `s` that brings `id`'s border box into view as
/// [`into_view`] does, along the axes `along` names (the others stay put).
/// The element is measured where it is now, after the boxes inside `s`
/// scrolled.
fn target(
    doc: &BaseDocument,
    id: NodeId,
    s: Scroller,
    axes: u8,
    align: Align,
    along: (bool, bool),
) -> Option<(f64, f64)> {
    let r = doc.get_client_bounding_rect(id)?;
    // The scrollport's top left, in the viewport.
    let (px, py) = match s {
        Scroller::Viewport => (0.0, 0.0),
        Scroller::Node(n) => {
            let b = doc.get_client_bounding_rect(n)?;
            let l = doc.get_node(n)?.final_layout();
            (b.x + l.border.left as f64, b.y + l.border.top as f64)
        }
    };
    let (pw, ph) = port(doc, s);
    let ((sx, sy), _) = state(doc, s, axes);
    // The element's place in the scroller's content.
    let (ex, ey) = (r.x - px + sx, r.y - py + sy);
    let x = if along.0 {
        nearest(sx, pw, ex, ex + r.width)
    } else {
        sx
    };
    let y = match align {
        _ if !along.1 => sy,
        Align::Start => ey,
        Align::End => ey + r.height - ph,
        Align::Nearest => nearest(sy, ph, ey, ey + r.height),
    };
    Some((x, y))
}

/// Whether `id` has a border box of its own, laid out where it can be
/// found: neither it nor an element that holds it has `display: none` (an
/// element under one has no style at all), it is no `display: contents`,
/// and its chain of containing blocks is whole (`paint::intact`).
pub fn laid_out(doc: &BaseDocument, id: NodeId) -> bool {
    let contents = doc
        .get_node(id)
        .and_then(|n| n.primary_styles())
        .is_none_or(|s| s.clone_display().is_contents());
    if contents {
        return false;
    }
    let mut cur = Some(id);
    while let Some(n) = cur {
        let Some(node) = doc.get_node(n) else {
            return false;
        };
        if node.is_element() {
            match node.primary_styles() {
                Some(s) if !s.clone_display().is_none() => {}
                _ => return false,
            }
        }
        cur = node.parent;
    }
    crate::paint::intact(doc, id)
}

/// Whether `id` is rendered (SPEC §9.5): laid out, and its `visibility`
/// is `visible`.
fn rendered(doc: &BaseDocument, id: NodeId) -> bool {
    let visible = doc
        .get_node(id)
        .and_then(|n| n.primary_styles())
        .is_some_and(|s| s.clone_visibility() == Visibility::Visible);
    visible && laid_out(doc, id)
}

/// Whether some of `id`'s border box is shown (SPEC §9.5, in view): it is
/// rendered, and its border box meets `window`, the placement's window in
/// CSS pixels of the surface, by more than `slack` each way once every box
/// that holds it has clipped it. Those are the boxes up its chain of
/// containing blocks, as CSS clips: each whose `overflow` is not `visible`
/// clips along that axis, at its padding box. The root's overflow is the
/// viewport's, the surface's, which holds the window; so is a body's that
/// the viewport takes.
pub fn shown(
    doc: &BaseDocument,
    id: NodeId,
    window: kurbo::Rect,
    slack: f64,
    margin: Margin,
) -> bool {
    if !rendered(doc, id) {
        return false;
    }
    let Some(r) = drawn_rect(doc, id) else {
        return false;
    };
    // A margin grows the nearest box that clips the element, and that is
    // all that clips it then; without such a box, the window (SPEC §9.5).
    let margined = margin != Margin::default();
    let root = root(doc);
    let body = viewport_source(doc).and_then(|(_, body)| body);
    let mut clip = window;
    let mut rooted = false;
    // Each box up the chain, and where there is none (a node not laid out
    // as a box of its own), the parent.
    let up = |n: &blitz_dom::Node| n.containing_block().or(n.parent);
    let mut cur = doc.get_node(id).and_then(up);
    for _ in 0..4096 {
        let Some(c) = cur.filter(|&c| Some(c) != root) else {
            break;
        };
        let Some(node) = doc.get_node(c) else { break };
        cur = up(node);
        if !node.is_element() || Some(c) == body {
            continue;
        }
        let (cx, cy) = (
            overflow(doc, c, Axis::X) != Overflow::Visible,
            overflow(doc, c, Axis::Y) != Overflow::Visible,
        );
        if !(cx || cy) {
            continue;
        }
        let Some(b) = drawn_rect(doc, c) else {
            continue;
        };
        let l = node.final_layout();
        let mut inner = kurbo::Rect::new(
            b.x0 + l.border.left as f64,
            b.y0 + l.border.top as f64,
            b.x1 - l.border.right as f64,
            b.y1 - l.border.bottom as f64,
        );
        if margined {
            inner = margin.grow(inner);
            clip = kurbo::Rect::new(-f64::MAX, -f64::MAX, f64::MAX, f64::MAX);
            rooted = true;
        }
        if cx {
            clip.x0 = clip.x0.max(inner.x0);
            clip.x1 = clip.x1.min(inner.x1);
        }
        if cy {
            clip.y0 = clip.y0.max(inner.y0);
            clip.y1 = clip.y1.min(inner.y1);
        }
        if rooted {
            break;
        }
    }
    if margined && !rooted {
        clip = margin.grow(window);
    }
    let across = r.x1.min(clip.x1) - r.x0.max(clip.x0);
    let down = r.y1.min(clip.y1) - r.y0.max(clip.y0);
    across > slack && down > slack
}

/// An element's border box as laid out, in the client's CSS pixels: no
/// transform moves it.
fn laid_rect(doc: &BaseDocument, id: NodeId) -> Option<kurbo::Rect> {
    let r = doc.get_client_bounding_rect(id)?;
    Some(kurbo::Rect::new(r.x, r.y, r.x + r.width, r.y + r.height))
}

/// What the transforms of `id` and of the elements around it make of a
/// point of [`laid_rect`]'s pixels.
pub(crate) fn drawn_by(doc: &BaseDocument, id: NodeId) -> kurbo::Affine {
    let mut all = kurbo::Affine::IDENTITY;
    let mut cur = Some(id);
    while let Some(node) = cur.and_then(|n| doc.get_node(n)) {
        all = moved_by(doc, node) * all;
        cur = node.parent;
    }
    all
}

/// What the transform of `node` alone makes of a point of [`laid_rect`]'s
/// pixels.
fn moved_by(doc: &BaseDocument, node: &blitz_dom::Node) -> kurbo::Affine {
    let (Some(t), Some(at)) = (node.transform().as_deref(), laid_rect(doc, node.id)) else {
        return kurbo::Affine::IDENTITY;
    };
    // Blitz's transform is in device pixels, from the box's top left.
    let scale = doc.viewport().scale_f64();
    let [a, b, c, d, e, f] = t.as_coeffs();
    let at = at.origin().to_vec2();
    kurbo::Affine::translate(at)
        * kurbo::Affine::new([a, b, c, d, e / scale, f / scale])
        * kurbo::Affine::translate(-at)
}

/// The top left of an element's border box, in the client's CSS pixels,
/// where the root's transform alone draws it: what a point in the element
/// is counted from (SPEC §9.11).
pub(crate) fn corner(doc: &BaseDocument, id: NodeId) -> Option<kurbo::Point> {
    let at = laid_rect(doc, id)?.origin();
    let root = doc.try_root_element().filter(|r| r.id != id);
    Some(root.map_or(at, |r| moved_by(doc, r) * at))
}

/// The box around an element's border box as drawn, in the client's CSS
/// pixels: `getBoundingClientRect`, with the transforms of it and of the
/// elements around it, which Blitz's rectangle leaves out.
pub(crate) fn drawn_rect(doc: &BaseDocument, id: NodeId) -> Option<kurbo::Rect> {
    Some(drawn_by(doc, id).transform_rect_bbox(laid_rect(doc, id)?))
}

/// The root element's scale across and down, for an element inside it: what
/// the properties, `origin` and `offset` leave out (SPEC §9.11). 1 for the root itself,
/// which its own `translate` moves unscaled.
pub(crate) fn root_scale(doc: &BaseDocument, id: NodeId) -> [f64; 2] {
    let root = doc.try_root_element().filter(|r| r.id != id);
    let Some(t) = root.and_then(|r| r.transform().as_deref().copied()) else {
        return [1.0, 1.0];
    };
    let [a, b, c, d, ..] = t.as_coeffs();
    [a.hypot(b), c.hypot(d)].map(|k| if k > 0.0 { k } else { 1.0 })
}

/// `data-view-margin` (SPEC §9.5): how far past the box an element is in
/// view of it still counts, as `IntersectionObserver`'s `rootMargin`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Margin([(f64, bool); 4]);

impl Margin {
    /// One to four values in `px` or `%`, in CSS `margin`'s order.
    pub fn parse(value: &str) -> Option<Margin> {
        let one = |v: &str| match (v.strip_suffix("px"), v.strip_suffix('%')) {
            (Some(n), _) => Some((n.parse().ok()?, false)),
            (_, Some(n)) => Some((n.parse().ok()?, true)),
            _ => (v == "0").then_some((0.0, false)),
        };
        let v: Vec<(f64, bool)> = value
            .split_ascii_whitespace()
            .map(one)
            .collect::<Option<_>>()?;
        let [top, right, bottom, left] = match v[..] {
            [a] => [a, a, a, a],
            [a, b] => [a, b, a, b],
            [a, b, c] => [a, b, c, b],
            [a, b, c, d] => [a, b, c, d],
            _ => return None,
        };
        Some(Margin([top, right, bottom, left]))
    }

    /// `r` grown by it: a percentage of its height up and down, of its
    /// width left and right.
    fn grow(&self, r: kurbo::Rect) -> kurbo::Rect {
        let by = |(n, percent): (f64, bool), of: f64| if percent { n * of / 100.0 } else { n };
        let [top, right, bottom, left] = self.0;
        kurbo::Rect::new(
            r.x0 - by(left, r.width()),
            r.y0 - by(top, r.height()),
            r.x1 + by(right, r.width()),
            r.y1 + by(bottom, r.height()),
        )
    }
}

/// Whether the document's root is scrolled as far down as it goes (SPEC
/// §9.5, `end`), as a root that does not scroll down always is: in a
/// document that did not ask to scroll down, or whose root's overflow
/// there is `hidden` or `clip`.
pub fn at_end(doc: &BaseDocument, axes: u8) -> bool {
    if axes & Axis::Y.bit() == 0 {
        return true;
    }
    let Some(root) = root(doc) else {
        return true;
    };
    let (src, _) = viewport_source(doc).unwrap_or((root, None));
    if matches!(
        overflow(doc, src, Axis::Y),
        Overflow::Hidden | Overflow::Clip
    ) {
        return true;
    }
    let ((_, at), (_, max)) = state(doc, Scroller::Viewport, axes);
    at >= max - 0.5
}

/// The cells an element's border box covers as the user sees it, scrolled
/// and transformed (SPEC §9: `area`), counted from the surface's top left
/// cell: whole, where it is clipped or scrolled away. `cell` is a cell's
/// size in CSS pixels, and `slack` half a device pixel: an edge that close
/// to a cell's is on it, as layout places boxes at fractions of a pixel.
pub fn area(doc: &BaseDocument, id: NodeId, cell: (f64, f64), slack: f64) -> Option<Area> {
    let r = drawn_rect(doc, id)?;
    let (cw, ch) = cell;
    if cw <= 0.0 || ch <= 0.0 {
        return None;
    }
    let c = ((r.x0 + slack) / cw).floor();
    let row = ((r.y0 + slack) / ch).floor();
    let right = ((r.x1 - slack) / cw).ceil();
    let bottom = ((r.y1 - slack) / ch).ceil();
    // An int a body carries (SPEC §3.3), however far away the box is.
    let int = |v: f64| (v as i64).clamp(-MAX_INT, MAX_INT);
    Some(Area {
        c: int(c),
        r: int(row),
        w: int((right - c).max(0.0)),
        h: int((bottom - row).max(0.0)),
    })
}

/// How long overlay scrollbars stay after they last showed, and how long
/// they take to fade: Chromium's, as Blitz has them for elements.
pub const FADE_DELAY: Duration = Duration::from_millis(500);
pub const FADE_DURATION: Duration = Duration::from_millis(200);

fn opacity_at(elapsed: Duration) -> f32 {
    match elapsed.checked_sub(FADE_DELAY) {
        None => 1.0,
        Some(fading) => 1.0 - (fading.as_secs_f32() / FADE_DURATION.as_secs_f32()).min(1.0),
    }
}

/// The root's overlay scrollbars. Blitz draws those of elements, not the
/// viewport's, so these are drawn here (paint.rs), with Blitz's look: they
/// show while the root scrolls and fade after, and stay while the pointer
/// is on a thumb or drags it.
#[derive(Debug, Default)]
pub struct RootBar {
    /// When the root last scrolled, or the pointer left a thumb.
    pub shown: Option<Instant>,
    /// The thumb under the pointer, while it shows.
    pub hover: Option<Axis>,
    /// A thumb dragged, and where the pointer was last along its axis.
    pub drag: Option<(Axis, f64)>,
}

impl RootBar {
    pub fn opacity(&self, now: Instant) -> f32 {
        if self.hover.is_some() || self.drag.is_some() {
            return 1.0;
        }
        self.shown
            .map_or(0.0, |t| opacity_at(now.saturating_duration_since(t)))
    }
}

/// Whether the viewport shows a scrollbar along `axis`: the document asked
/// to scroll along it, the root scrolls there, there is somewhere to go,
/// and the root's `scrollbar-width` is not `none`.
fn root_bar_wanted(doc: &BaseDocument, axes: u8, axis: Axis) -> bool {
    if axes & axis.bit() == 0 {
        return false;
    }
    let Some(root) = doc.try_root_element() else {
        return false;
    };
    if root.scrollbar_width() == ScrollbarWidth::None {
        return false;
    }
    let (src, _) = viewport_source(doc).unwrap_or((root.id, None));
    if matches!(overflow(doc, src, axis), Overflow::Hidden | Overflow::Clip) {
        return false;
    }
    let (_, max) = state(doc, Scroller::Viewport, axes);
    match axis {
        Axis::X => max.0 > 0.5,
        Axis::Y => max.1 > 0.5,
    }
}

/// The root's thumb along `axis`, in CSS pixels from the surface's top
/// left, as Blitz places an element's: Chromium's overlay thumb.
pub fn root_thumb(doc: &BaseDocument, axes: u8, axis: Axis) -> Option<kurbo::Rect> {
    const THICKNESS: f64 = 10.0;
    const THIN: f64 = 6.0;
    const MARGIN: f64 = 2.0;
    const MIN_LENGTH: f64 = 32.0;
    if !root_bar_wanted(doc, axes, axis) {
        return None;
    }
    let thickness = match doc.try_root_element()?.scrollbar_width() {
        ScrollbarWidth::Thin => THIN,
        _ => THICKNESS,
    };
    let (w, h) = port(doc, Scroller::Viewport);
    let (at, max) = state(doc, Scroller::Viewport, axes);
    let (len, at, extent) = match axis {
        Axis::X => (w, at.0, max.0),
        Axis::Y => (h, at.1, max.1),
    };
    let thumb = (len * len / (len + extent)).max(MIN_LENGTH).min(len);
    let start = match (at / extent).clamp(0.0, 1.0) * (len - thumb) {
        s if s > 0.0 && s < 1.0 => 1.0,
        s => s,
    };
    Some(match axis {
        Axis::X => kurbo::Rect::new(start, h - MARGIN - thickness, start + thumb, h - MARGIN),
        Axis::Y => kurbo::Rect::new(w - MARGIN - thickness, start, w - MARGIN, start + thumb),
    })
}

/// The root's thumb at CSS pixel (`x`, `y`) of the surface, if any.
pub fn root_thumb_at(doc: &BaseDocument, axes: u8, x: f64, y: f64) -> Option<Axis> {
    [Axis::Y, Axis::X]
        .into_iter()
        .find(|&a| root_thumb(doc, axes, a).is_some_and(|r| r.contains(kurbo::Point::new(x, y))))
}

/// Content pixels per pixel a root thumb is dragged along `axis`.
pub fn root_drag_ratio(doc: &BaseDocument, axes: u8, axis: Axis) -> f64 {
    let Some(thumb) = root_thumb(doc, axes, axis) else {
        return 0.0;
    };
    let (w, h) = port(doc, Scroller::Viewport);
    let (_, max) = state(doc, Scroller::Viewport, axes);
    let (extent, play) = match axis {
        Axis::X => (max.0, w - thumb.width()),
        Axis::Y => (max.1, h - thumb.height()),
    };
    if play <= 0.0 { 0.0 } else { extent / play }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_moves_the_least() {
        // In view: stays.
        assert_eq!(nearest(10.0, 40.0, 20.0, 30.0), 10.0);
        // Below: its end at the port's end.
        assert_eq!(nearest(0.0, 40.0, 50.0, 60.0), 20.0);
        // Above: its start at the port's start.
        assert_eq!(nearest(30.0, 40.0, 10.0, 20.0), 10.0);
        // Taller than the port, below: its start at the port's start.
        assert_eq!(nearest(0.0, 40.0, 50.0, 100.0), 50.0);
        // Taller, above with its end in view: its end at the port's end.
        assert_eq!(nearest(30.0, 40.0, 0.0, 60.0), 20.0);
        // Covering the port, or exactly it: stays.
        assert_eq!(nearest(30.0, 40.0, 10.0, 100.0), 30.0);
        assert_eq!(nearest(30.0, 40.0, 30.0, 70.0), 30.0);
    }

    #[test]
    fn the_main_axis_is_the_larger_delta() {
        assert_eq!(main_axis(0.0, 20.0), (Axis::Y, 1.0));
        assert_eq!(main_axis(-30.0, 20.0), (Axis::X, -1.0));
        assert_eq!(main_axis(0.0, 0.0), (Axis::Y, 0.0));
    }
}
