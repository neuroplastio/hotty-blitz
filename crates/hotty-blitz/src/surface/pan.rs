//! A pan the host shows (SPEC §9.11) drawn as a move of pixels, as a
//! browser moves a layer it has painted: when the only change since the
//! last frame is the host's translation of one element, and it carries one
//! box by whole device pixels over a backdrop of one colour, the pixels
//! inside that box's clip move with it, and only what the move uncovered
//! and what paints over the box are painted again.
//!
//! A frame with more in it, such as the program's delta that moves its
//! camera by what the answer took out of the host's translation and adds
//! tiles, moves pixels too where what it changed besides is known box by
//! box: the boxes it changed, added and removed are painted where they
//! were and are, and the box that moved, if one did, moves. Anything else
//! paints as before.

use std::collections::{HashMap, HashSet};

use blitz_dom::{BaseDocument, CopyStyleGetters as _, Node, NodeData, NodeId, local_name, ns};
use kurbo::{Affine, Rect as KRect, Vec2};
use style::properties::ComputedValues;
use style::servo_arc::Arc as ServoArc;
use style::values::computed::Overflow;
use style::values::generics::image::GenericImage;

use super::Surface;
use crate::paint::DevRect;
use crate::{Rect, paint};

/// A box of the panned element's subtree as the last frame painted it.
struct Was {
    id: NodeId,
    parent: Option<NodeId>,
    styles: ServoArc<ComputedValues>,
    transform: Option<Affine>,
    /// Where layout put it, its size, border and padding (`boxed`).
    boxed: [f32; 12],
    scroll: (f64, f64),
}

/// The styles and transforms of the panned element's subtree as the last
/// frame painted them, taken before the change is resolved.
pub(super) struct PanStart {
    node: NodeId,
    epoch: u64,
    /// Hover changes recorded before it was taken: their styles may be
    /// resolved already.
    hovers: usize,
    styles: Vec<Was>,
    ids: HashSet<NodeId>,
    /// The touches the damage held when it was taken: they must be the
    /// host's of the element itself, which the subtree's styles show.
    before: usize,
    /// The surface's resolves when it was taken.
    resolves: u64,
    /// Where the children of the subtree's nodes a delta changed painted
    /// before it changed them: what it removes was there.
    kids: HashMap<NodeId, Option<DevRect>>,
    /// The nodes deltas dropped since: Blitz may give their ids to others.
    gone: HashSet<NodeId>,
}

impl PanStart {
    /// A delta is about to change node `id` of `doc`: where its children
    /// paint now, for those it may remove.
    pub(super) fn before_change(&mut self, doc: &BaseDocument, id: NodeId, scale: f64) {
        if !self.ids.contains(&id) {
            return;
        }
        let Some(n) = doc.get_node(id) else {
            return;
        };
        for &c in &n.children {
            self.kids
                .entry(c)
                .or_insert_with(|| paint::extent(doc, c, scale));
        }
    }

    /// The nodes a delta dropped.
    pub(super) fn dropped(&mut self, gone: &[NodeId]) {
        self.gone.extend(gone.iter().copied());
    }
}

/// How a frame moves its pixels for a pan.
struct Moved {
    /// The move, in device pixels.
    by: (i64, i64),
    /// The whole pixels inside the moved box's clip: these move.
    inner: Rect,
    /// The pixels the clip touches.
    outer: Rect,
    /// What paints over the moved box, within `outer`: painted again.
    over: Vec<Rect>,
}

/// How a frame paints a pan: the pixels it moves, if any, and the boxes it
/// paints where they were and are, in device pixels.
pub(super) struct PanPlan {
    moved: Option<Moved>,
    extra: Vec<DevRect>,
    /// More than the host's translation changed (`caught_up`).
    pub caught: bool,
}

impl PanPlan {
    /// What the moved pixels changed: the clip's.
    pub(super) fn changed(&self) -> Option<Rect> {
        self.moved.as_ref().map(|m| m.outer)
    }

    /// The boxes painted where they were and are.
    pub(super) fn extra(&self) -> &[DevRect] {
        &self.extra
    }

    /// Whether it moves pixels.
    #[cfg(test)]
    pub(super) fn moves(&self) -> bool {
        self.moved.is_some()
    }
}

/// What paints before the moved box: none of it may vary where the box
/// moves.
enum Under {
    /// One colour over this rectangle.
    Fill(KRect),
    /// Anything, within this rectangle.
    Ink(KRect),
}

/// Where layout put a box, its size, its border and its padding.
fn boxed(n: &Node) -> [f32; 12] {
    let l = n.final_layout();
    [
        l.location.x,
        l.location.y,
        l.size.width,
        l.size.height,
        l.border.left,
        l.border.right,
        l.border.top,
        l.border.bottom,
        l.padding.left,
        l.padding.right,
        l.padding.top,
        l.padding.bottom,
    ]
}

fn scroll_of(n: &Node) -> (f64, f64) {
    let s = n.scroll_offset();
    (s.x, s.y)
}

/// The move from transform `a` to `b`, in whole device pixels, when it is
/// a translation alone.
fn whole_move(a: Affine, b: Affine) -> Option<(i64, i64)> {
    let [a0, a1, a2, a3, ax, ay] = a.as_coeffs();
    let [b0, b1, b2, b3, bx, by] = b.as_coeffs();
    if [a0, a1, a2, a3] != [b0, b1, b2, b3] {
        return None;
    }
    // Whole device pixels, to within what the style's arithmetic leaves: a
    // move by a fraction would draw edges anew.
    let whole = |v: f64| ((v - v.round()).abs() < 0.01).then_some(v.round() as i64);
    Some((whole(bx - ax)?, whole(by - ay)?))
}

/// Whether `n` is an element of SVG's.
fn in_svg(n: &Node) -> bool {
    n.element_data().is_some_and(|e| e.name.ns == ns!(svg))
}

impl Surface {
    /// After the feedback changed: when what changed since the last frame
    /// is one element's translation alone, its subtree's styles as they
    /// were, unless they were taken already. Styles taken earlier in the
    /// frame, before a delta, stay.
    pub(super) fn note_pan(&mut self) {
        match self.damage.pan() {
            Some(node) => self.take_start(node),
            None => {
                let epoch = self.damage.epoch();
                if !self.pan_start.as_ref().is_some_and(|s| s.epoch == epoch) {
                    self.pan_start = None;
                }
            }
        }
    }

    /// Before the pointer's hover moves: the styles of the element the
    /// host moves, as `note_pan` takes them, while they are as painted.
    pub(super) fn note_hover(&mut self) {
        if let Some(node) = self.held_node() {
            self.take_start(node);
        }
    }

    /// Before a delta: the same, so that a frame whose delta only catches
    /// up with what the host shows may still move pixels (`caught_up`).
    pub(super) fn note_delta(&mut self) {
        if let Some(node) = self.held_node() {
            self.take_start(node);
        }
    }

    /// The element the host holds, when it holds one alone.
    fn held_node(&self) -> Option<NodeId> {
        let mut held = self.feedback.parts.iter().map(|p| p.element.as_str());
        let first = held.next()?;
        if held.any(|e| e != first) {
            return None;
        }
        self.doc.get_element_by_id(first)
    }

    /// The styles of `node`'s subtree, unless they were taken since the
    /// damage was last taken.
    fn take_start(&mut self, node: NodeId) {
        let epoch = self.damage.epoch();
        if self
            .pan_start
            .as_ref()
            .is_some_and(|s| s.node == node && s.epoch == epoch)
        {
            return;
        }
        let doc: &BaseDocument = &self.doc;
        let mut styles = Vec::new();
        let mut stack = vec![(node, None)];
        while let Some((id, parent)) = stack.pop() {
            let Some(n) = doc.get_node(id) else {
                continue;
            };
            if let Some(s) = n.primary_styles() {
                styles.push(Was {
                    id,
                    parent,
                    styles: (*s).clone(),
                    transform: n.transform().as_deref().copied(),
                    boxed: boxed(n),
                    scroll: scroll_of(n),
                });
            }
            stack.extend(n.children.iter().map(|&c| (c, Some(id))));
            stack.extend(
                [n.before(), n.after()]
                    .into_iter()
                    .flatten()
                    .map(|c| (c, Some(id))),
            );
        }
        self.pan_start = Some(PanStart {
            node,
            epoch,
            hovers: self.damage.hovered().len(),
            ids: styles.iter().map(|w| w.id).collect(),
            styles,
            before: self.damage.touched().len(),
            resolves: self.resolves,
            kids: HashMap::new(),
            gone: HashSet::new(),
        });
    }

    /// After the resolve, at the scroll the frame paints at: how the frame
    /// moves its pixels for a pan, or none when it is painted as usual.
    pub(super) fn pan_plan(&mut self, (w, h): (u32, u32), scale: f64) -> Option<PanPlan> {
        let start = self.pan_start.take()?;
        if self.damage.epoch() != start.epoch
            || self.inking()
            || self.frame.width != w
            || self.frame.height != h
        {
            return None;
        }
        // What the pointer moved onto or off is in the subtree, whose
        // styles are compared below.
        if start.hovers > 0 {
            return None;
        }
        if !self.damage.hovered().iter().all(|n| start.ids.contains(n)) {
            return None;
        }
        if self.damage.pan() != Some(start.node) {
            return self.caught_up(&start, (w, h), scale);
        }
        let doc: &BaseDocument = &self.doc;
        // The one box whose translation changed, and nothing else.
        let mut moved = None;
        for was in &start.styles {
            let node = doc.get_node(was.id)?;
            let new = node.primary_styles()?;
            if ServoArc::ptr_eq(&was.styles, &new) {
                continue;
            }
            if translated(&was.styles, &new)? {
                if moved.is_some() {
                    return None;
                }
                moved = Some((was.id, was.transform, node.transform().as_deref().copied()));
            }
        }
        let (mover, Some(a), Some(b)) = moved? else {
            return None;
        };
        let by = whole_move(a, b)?;
        Some(PanPlan {
            moved: Some(self.moved_plan(mover, by, (w, h), scale)?),
            extra: Vec::new(),
            caught: false,
        })
    }

    /// A frame in which more than the host's translation of the held
    /// element changed: a delta, such as one that moves the program's
    /// camera by what the answer took out of the host's translation and
    /// adds tiles. In the held element's subtree, nothing may have changed
    /// what it paints but boxes the frame knows (changed, added or removed,
    /// each painted where it was and is) and the translation of one box by
    /// whole device pixels, whose pixels move with it, as `pan_plan`
    /// moves them; outside it, only boxes that stay where layout had them.
    fn caught_up(&self, start: &PanStart, (w, h): (u32, u32), scale: f64) -> Option<PanPlan> {
        let doc: &BaseDocument = &self.doc;
        let damage = &self.damage;
        if damage.full || damage.has_rects() || self.resolves > start.resolves + 1 {
            return None;
        }
        let touched = damage.touched();
        if touched.len() < start.before || touched[..start.before].iter().any(|&t| t != start.node)
        {
            return None;
        }
        // The subtree as it is now, walked as `take_start` walks it.
        let mut now = HashSet::new();
        let mut stack = vec![start.node];
        while let Some(id) = stack.pop() {
            let Some(n) = doc.get_node(id) else {
                continue;
            };
            if n.primary_styles().is_some() {
                now.insert(id);
            }
            stack.extend(n.children.iter().copied());
            stack.extend([n.before(), n.after()].into_iter().flatten());
        }
        let old: HashMap<NodeId, &Was> = start.styles.iter().map(|w| (w.id, w)).collect();
        let kept = |id: NodeId| now.contains(&id) && !start.gone.contains(&id);
        // Boxes painted where they were and are, and what was touched
        // outside the subtree.
        let mut changed: HashSet<NodeId> = HashSet::new();
        let mut outside = Vec::new();
        for &t in &touched[start.before..] {
            if t == start.node {
                continue;
            }
            let Some(n) = doc.get_node(t).filter(|_| !start.gone.contains(&t)) else {
                // Removed since: found with the others below, if it was
                // in the subtree.
                if old.contains_key(&t) {
                    continue;
                }
                return None;
            };
            let el = if n.is_element() { t } else { n.parent? };
            if !now.contains(&el) && !old.contains_key(&el) {
                outside.push(t);
                continue;
            }
            // What paints it: the box itself where it draws content of its
            // own, or the outermost replaced box, SVG drawing or inline
            // formatting context above it.
            let mut mark = (!n.is_element() || content(n)).then_some(el);
            let mut up = doc.get_node(el)?.parent;
            while let Some(a) = up.filter(|&a| a != start.node) {
                let an = doc.get_node(a)?;
                if special(an) || in_svg(an) || an.flags.is_inline_root() {
                    mark = Some(a);
                }
                up = an.parent;
            }
            if let Some(m) = mark {
                if m == start.node {
                    return None;
                }
                changed.insert(m);
            }
        }
        // The subtree now against what was painted: boxes added, changed
        // in style or layout, and the one translated.
        let mut mover = None;
        let mut added = Vec::new();
        let mut stack = vec![start.node];
        while let Some(id) = stack.pop() {
            if changed.contains(&id) {
                continue;
            }
            let Some(n) = doc.get_node(id) else {
                continue;
            };
            if let Some(new) = n.primary_styles() {
                let Some(was) = old.get(&id).filter(|_| kept(id)) else {
                    if id == start.node {
                        return None;
                    }
                    added.push(id);
                    continue;
                };
                let same_box = was.boxed == boxed(n) && was.scroll == scroll_of(n);
                let paints = if ServoArc::ptr_eq(&was.styles, &new) {
                    Some(false)
                } else {
                    translated(&was.styles, &new)
                };
                match (same_box, paints) {
                    (true, Some(false)) => {}
                    (true, Some(true)) => {
                        if mover.is_some() {
                            return None;
                        }
                        mover = Some((id, was.transform, n.transform().as_deref().copied()));
                    }
                    _ => {
                        if id == start.node {
                            return None;
                        }
                        changed.insert(id);
                        continue;
                    }
                }
            }
            stack.extend(n.children.iter().copied());
            stack.extend([n.before(), n.after()].into_iter().flatten());
        }
        // Where the boxes painted: as recorded before the change.
        let was_at = |id: NodeId| start.kids.get(&id).copied().or_else(|| damage.recorded(id));
        let mut removed = Vec::new();
        for was in &start.styles {
            if kept(was.id) {
                continue;
            }
            // Under a box removed or changed too, it is painted with it.
            let mut up = was.parent;
            let mut covered = false;
            while let Some(p) = up {
                if !kept(p) || changed.contains(&p) {
                    covered = true;
                    break;
                }
                if p == start.node {
                    break;
                }
                up = old.get(&p).and_then(|w| w.parent);
            }
            if !covered {
                removed.push((was.id, was_at(was.id)?));
            }
        }
        let mut changes = Vec::new();
        for &c in &changed {
            changes.push((c, was_at(c)?, paint::extent(doc, c, scale)));
        }
        let mut beside = Vec::new();
        for t in outside {
            let (a, b) = damage.own_damage(doc, t, scale)?;
            beside.extend(a);
            beside.extend(b);
        }
        let mut extra = Vec::new();
        let moved = match mover {
            None => None,
            Some((m, Some(a), Some(b))) => match whole_move(a, b)? {
                (0, 0) => None,
                by => Some(self.moved_plan(m, by, (w, h), scale)?),
            },
            Some(_) => return None,
        };
        match &moved {
            None => {
                for (_, was, is) in changes {
                    extra.extend(was);
                    extra.extend(is);
                }
                extra.extend(added.iter().filter_map(|&a| paint::extent(doc, a, scale)));
                extra.extend(removed.into_iter().filter_map(|r| r.1));
                extra.extend(beside);
            }
            Some(plan) => {
                let m = mover?.0;
                // What changed moves with the box: it is in its subtree,
                // and painted where it was moved to and where it is.
                let under = |mut at: Option<NodeId>, parent: &dyn Fn(NodeId) -> Option<NodeId>| {
                    while let Some(id) = at {
                        if id == m {
                            return true;
                        }
                        if id == start.node {
                            return false;
                        }
                        at = parent(id);
                    }
                    false
                };
                let parent_now = |id: NodeId| doc.get_node(id).and_then(|n| n.parent);
                let parent_was = |id: NodeId| old.get(&id).and_then(|w| w.parent);
                let (dx, dy) = (plan.by.0 as f64, plan.by.1 as f64);
                let carried = |r: DevRect| DevRect {
                    x0: r.x0 + dx,
                    y0: r.y0 + dy,
                    x1: r.x1 + dx,
                    y1: r.y1 + dy,
                };
                for (c, was, is) in changes {
                    if !under(Some(c), &parent_now) {
                        return None;
                    }
                    extra.extend(was.map(carried));
                    extra.extend(is);
                }
                for a in added {
                    if !under(Some(a), &parent_now) {
                        return None;
                    }
                    extra.extend(paint::extent(doc, a, scale));
                }
                for (id, was) in removed {
                    if !under(Some(id), &parent_was) {
                        return None;
                    }
                    extra.extend(was.map(carried));
                }
                let o = plan.outer;
                let outer = KRect::new(
                    o.x as f64,
                    o.y as f64,
                    (o.x + o.w) as f64,
                    (o.y + o.h) as f64,
                );
                for r in beside {
                    if overlaps(KRect::new(r.x0, r.y0, r.x1, r.y1).inflate(1.0, 1.0), outer) {
                        return None;
                    }
                    extra.push(r);
                }
            }
        }
        Some(PanPlan {
            moved,
            extra,
            caught: true,
        })
    }

    /// How `mover`, translated by `by` device pixels, moves its pixels: its
    /// clip's, over a backdrop of one colour where it moves, with what
    /// paints over it painted again. None where the walk can't tell, or
    /// painting as usual costs less.
    fn moved_plan(
        &self,
        mover: NodeId,
        by: (i64, i64),
        (w, h): (u32, u32),
        scale: f64,
    ) -> Option<Moved> {
        let doc: &BaseDocument = &self.doc;
        let mut walk = Walk::new(doc, mover, scale);
        walk.run(w, h);
        if walk.stop {
            return None;
        }
        let clip = walk
            .clip?
            .intersect(KRect::new(0.0, 0.0, w as f64, h as f64));
        let inner = KRect::new(
            clip.x0.ceil(),
            clip.y0.ceil(),
            clip.x1.floor(),
            clip.y1.floor(),
        );
        if inner.width() < 1.0 || inner.height() < 1.0 {
            return None;
        }
        // What paints under the box is one colour where it moves.
        let near = inner.inflate(1.0, 1.0);
        for u in &walk.under {
            match *u {
                Under::Fill(r) if r.contains_rect(inner) => {}
                Under::Fill(r) | Under::Ink(r) if !overlaps(r.inflate(1.0, 1.0), near) => {}
                _ => return None,
            }
        }
        let to_rect = |r: KRect| {
            paint::DevRect {
                x0: r.x0,
                y0: r.y0,
                x1: r.x1,
                y1: r.y1,
            }
            .to_rect(0.0, w, h)
        };
        let outer = to_rect(clip.expand())?;
        let inner = to_rect(inner)?;
        // The root's scrollbars are drawn over the document.
        let mut tops = walk.over.clone();
        let (_, max) =
            crate::scroll::state(doc, crate::scroll::Scroller::Viewport, self.scroll_axes);
        for (vertical, along) in [(true, max.1), (false, max.0)] {
            if along > 0.0 {
                let r = paint::root_bar_strip(doc, vertical);
                tops.push(KRect::new(r.x0, r.y0, r.x1, r.y1));
            }
        }
        // What paints over the box stays where it is, but the move took
        // what it showed along: both are painted again, as one rectangle.
        let d = Vec2::new(by.0 as f64, by.1 as f64);
        let over: Vec<Rect> = tops
            .iter()
            .filter_map(|r| to_rect(r.union(*r + d).inflate(1.0, 1.0).intersect(clip.expand())))
            .collect();
        // Worth it only where the box covers more than the move uncovers:
        // as usual, its old and new extents are painted.
        let area = |r: KRect| r.width().max(0.0) * r.height().max(0.0);
        let moves = |r: Rect| {
            let r = KRect::new(
                r.x as f64,
                r.y as f64,
                (r.x + r.w) as f64,
                (r.y + r.h) as f64,
            );
            r.intersect(r + Vec2::new(by.0 as f64, by.1 as f64))
        };
        let usual = paint::extent(doc, mover, scale).map_or(f64::INFINITY, |e| {
            let e = KRect::new(e.x0, e.y0, e.x1, e.y1).intersect(clip);
            area(
                e.union(e - Vec2::new(by.0 as f64, by.1 as f64))
                    .intersect(clip),
            )
        });
        let kept = area(moves(inner));
        let painted = area(KRect::new(0.0, 0.0, outer.w as f64, outer.h as f64)) - kept
            + over.iter().map(|r| (r.w * r.h) as f64).sum::<f64>();
        // A copied pixel costs about an eighth of a painted one.
        if painted + kept / 8.0 >= usual {
            return None;
        }
        Some(Moved {
            by,
            inner,
            outer,
            over,
        })
    }

    /// Moves the frame's pixels inside the clip as `plan` says. Returns
    /// what is left to paint for the move: what it uncovered, the clip's
    /// edge pixels and what paints over the moved box.
    pub(super) fn shift(&mut self, plan: &PanPlan) -> Vec<Rect> {
        let Some(plan) = &plan.moved else {
            return Vec::new();
        };
        let (dx, dy) = plan.by;
        let s = plan.inner;
        let (x0, y0) = (s.x as i64, s.y as i64);
        let (x1, y1) = (x0 + s.w as i64, y0 + s.h as i64);
        // Where moved pixels land: inside the clip, from inside it.
        let (mx0, my0) = (x0.max(x0 + dx), y0.max(y0 + dy));
        let (mx1, my1) = (x1.min(x1 + dx), y1.min(y1 + dy));
        let o = plan.outer;
        let mut out = plan.over.clone();
        if mx1 <= mx0 || my1 <= my0 {
            out.push(o);
            return out;
        }
        let stride = self.frame.width as usize * 4;
        let len = (mx1 - mx0) as usize * 4;
        let rgba = &mut self.frame.rgba;
        let mut row = |y: i64| {
            let dst = y as usize * stride + mx0 as usize * 4;
            let src = (y - dy) as usize * stride + (mx0 - dx) as usize * 4;
            rgba.copy_within(src..src + len, dst);
        };
        // Rows move towards where they go, so none is overwritten first.
        if dy > 0 {
            (my0..my1).rev().for_each(&mut row);
        } else {
            (my0..my1).for_each(&mut row);
        }
        let (ox0, oy0) = (o.x as i64, o.y as i64);
        let (ox1, oy1) = (ox0 + o.w as i64, oy0 + o.h as i64);
        let mut strip = |x0: i64, y0: i64, x1: i64, y1: i64| {
            if x1 > x0 && y1 > y0 {
                out.push(Rect {
                    x: x0 as u32,
                    y: y0 as u32,
                    w: (x1 - x0) as u32,
                    h: (y1 - y0) as u32,
                });
            }
        };
        strip(ox0, oy0, ox1, my0);
        strip(ox0, my1, ox1, oy1);
        strip(ox0, my0, mx0, my1);
        strip(mx1, my0, ox1, my1);
        out
    }
}

/// Whether `a` and `b` share any area.
fn overlaps(a: KRect, b: KRect) -> bool {
    a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1
}

/// Whether style `new` differs from `old` in `translate` alone: `Some(true)`
/// if it does, `Some(false)` if in nothing but custom properties, `None`
/// if in anything else.
fn translated(old: &ComputedValues, new: &ComputedValues) -> Option<bool> {
    macro_rules! same {
        ($($get:ident),*) => {
            $(if !std::ptr::eq(old.$get(), new.$get()) && old.$get() != new.$get() {
                return None;
            })*
        };
    }
    same!(
        get_background,
        get_border,
        get_column,
        get_counters,
        get_effects,
        get_font,
        get_inherited_box,
        get_inherited_svg,
        get_inherited_table,
        get_inherited_text,
        get_inherited_ui,
        get_list,
        get_margin,
        get_outline,
        get_padding,
        get_position,
        get_svg,
        get_table,
        get_text,
        get_ui
    );
    if old.effective_zoom != new.effective_zoom || old.writing_mode != new.writing_mode {
        return None;
    }
    let (a, b) = (old.get_box(), new.get_box());
    if std::ptr::eq(a, b) || a == b {
        return Some(false);
    }
    let mut c = b.clone();
    c.translate = a.translate.clone();
    (c == *a).then_some(true)
}

/// The document walked in Blitz's paint order (blitz-paint's
/// `render_element` and `draw_children`), down to what each box paints
/// itself: what paints under the moved box, where it can paint, and what
/// paints over it.
struct Walk<'a> {
    doc: &'a BaseDocument,
    mover: NodeId,
    scale: f64,
    root: Option<NodeId>,
    /// The moved box's ancestors, by the DOM and by layout.
    ancestors: std::collections::HashSet<NodeId>,
    /// Where the moved box can paint, in device pixels, once it is met.
    clip: Option<KRect>,
    under: Vec<Under>,
    over: Vec<KRect>,
    /// Something the walk can't tell about: the frame is painted as usual.
    stop: bool,
}

impl<'a> Walk<'a> {
    fn new(doc: &'a BaseDocument, mover: NodeId, scale: f64) -> Self {
        let mut ancestors = std::collections::HashSet::new();
        let mut stack = vec![mover];
        while let Some(id) = stack.pop() {
            let Some(n) = doc.get_node(id) else {
                continue;
            };
            for p in [n.parent, n.layout_parent.get()].into_iter().flatten() {
                if ancestors.insert(p) {
                    stack.push(p);
                }
            }
        }
        Walk {
            doc,
            mover,
            scale,
            root: doc.try_root_element().map(|r| r.id),
            ancestors,
            clip: None,
            under: Vec::new(),
            over: Vec::new(),
            stop: false,
        }
    }

    fn run(&mut self, w: u32, h: u32) {
        let Some(root) = self.root else {
            self.stop = true;
            return;
        };
        let scroll = self.doc.viewport_scroll();
        let at = Affine::translate(Vec2::new(-scroll.x * self.scale, -scroll.y * self.scale));
        self.element(root, at, KRect::new(0.0, 0.0, w as f64, h as f64));
    }

    /// Paints `rect`: under the moved box until it is met, over it after.
    fn ink(&mut self, rect: KRect) {
        if self.clip.is_some() {
            self.over.push(rect);
        } else {
            self.under.push(Under::Ink(rect));
        }
    }

    fn element(&mut self, id: NodeId, parent: Affine, clip: KRect) {
        if self.stop {
            return;
        }
        let Some(node) = self.doc.get_node(id) else {
            return;
        };
        if !matches!(
            node.data,
            NodeData::Element(_) | NodeData::AnonymousBlock(_)
        ) {
            return;
        }
        let Some(styles) = node.primary_styles() else {
            return;
        };
        let styles: ServoArc<ComputedValues> = (*styles).clone();
        if styles.get_box().display.is_none() {
            return;
        }
        if node.data.is_element_with_tag_name(&local_name!("input"))
            && node.attr(local_name!("type")) == Some("hidden")
        {
            return;
        }
        if styles.get_inherited_box().visibility != style::computed_values::visibility::T::Visible {
            return;
        }
        let effects = styles.get_effects();
        if effects.opacity == 0.0 {
            return;
        }
        let scale = self.scale;
        let layout = *node.final_layout();
        let border_box = KRect::new(
            0.0,
            0.0,
            layout.size.width as f64 * scale,
            layout.size.height as f64 * scale,
        );
        let at = Vec2::new(layout.location.x as f64, layout.location.y as f64) * scale;
        let transform = parent
            * Affine::translate(at)
            * node.transform().as_deref().copied().unwrap_or_default();
        let mut inked = border_box + paint::ink_outset(&styles, scale);
        if let Some(ink) = node.svg_ink() {
            inked = inked.union(ink.scale_from_origin(scale));
        }
        let bbox = transform.transform_rect_bbox(node.scrollable_overflow().union(inked));
        if bbox.x1 < clip.x0 || bbox.x0 > clip.x1 || bbox.y1 < clip.y0 || bbox.y0 > clip.y1 {
            return;
        }
        if !bbox.is_finite() {
            return;
        }
        // Blitz paints a box's edges on whole device pixels where it is
        // only translated (`CssBox::snapped`), and clips to them.
        let [l0, l1, l2, l3, tx, ty] = transform.as_coeffs();
        let straight = [l0, l1, l2, l3] == [1.0, 0.0, 0.0, 1.0];
        let frame = if straight {
            let snap = |v: f64, t: f64| (v + t + 0.5).floor() - t;
            KRect::new(
                snap(border_box.x0, tx),
                snap(border_box.y0, ty),
                snap(border_box.x1, tx),
                snap(border_box.y1, ty),
            )
        } else {
            border_box
        };
        let border = layout.border.map(|v| v as f64 * scale);
        let padding_box = KRect::new(
            frame.x0 + border.left,
            frame.y0 + border.top,
            frame.x1 - border.right,
            frame.y1 - border.bottom,
        );
        let box_style = styles.get_box();
        let clips = self.root != Some(id)
            && (special(node)
                || !self.doc.propagates_overflow_to_viewport(id)
                    && (box_style.overflow_x != Overflow::Visible
                        || box_style.overflow_y != Overflow::Visible));
        let child_clip = if clips {
            let mut r = padding_box;
            const REACH: f64 = 1.0e6;
            if !special(node) && box_style.overflow_x == Overflow::Visible {
                r.x0 -= REACH;
                r.x1 += REACH;
            }
            if !special(node) && box_style.overflow_y == Overflow::Visible {
                r.y0 -= REACH;
                r.y1 += REACH;
            }
            clip.intersect(transform.transform_rect_bbox(r))
        } else {
            clip
        };
        if id == self.mover {
            self.clip = Some(clip);
            return;
        }
        let ancestor = self.ancestors.contains(&id);
        if has_effects(&styles) {
            if ancestor {
                self.stop = true;
            } else {
                self.ink(bbox);
            }
            return;
        }
        let rounded = rounded(&styles, layout.size.width, layout.size.height);
        let table = node.collapsed_border().is_some()
            || node.element_data().is_some_and(|e| {
                matches!(
                    e.special_data,
                    blitz_dom::node::SpecialElementData::TableRoot(_)
                )
            });
        if ancestor && (!straight || clips && rounded || table) {
            self.stop = true;
            return;
        }
        if self.clip.is_some() {
            // Over the moved box: a box that paints anything is painted
            // again whole.
            if self.paints(node, &styles) || scrolls(&styles) || outlined(&styles) {
                self.over.push(bbox);
                return;
            }
        } else {
            self.own(
                node,
                &styles,
                transform,
                frame,
                padding_box,
                straight,
                rounded,
            );
        }
        self.children(node, transform, child_clip);
        // Drawn after the children: overlay scrollbars and the outline.
        if scrolls(&styles) || outlined(&styles) {
            self.ink(bbox);
        }
    }

    /// Whether `node` paints anything of its own.
    fn paints(&self, node: &Node, styles: &ComputedValues) -> bool {
        let own_box = !node.is_inline_with_only_block_children();
        own_box && (shadowed(styles) || background(styles).is_some() || bordered(node))
            || content(node)
    }

    /// What `node` paints itself before its children, under the moved box.
    #[allow(clippy::too_many_arguments)]
    fn own(
        &mut self,
        node: &Node,
        styles: &ComputedValues,
        transform: Affine,
        border_box: KRect,
        padding_box: KRect,
        straight: bool,
        rounded: bool,
    ) {
        let own_box = !node.is_inline_with_only_block_children();
        let screen = |r: KRect| transform.transform_rect_bbox(r);
        if own_box {
            if shadowed(styles) {
                let inked = border_box + paint::ink_outset(styles, self.scale);
                self.under.push(Under::Ink(screen(inked)));
            }
            match background(styles) {
                None => {}
                Some(Some(clip)) if straight && !rounded => {
                    let r = match clip {
                        Clip::Border => border_box,
                        Clip::Padding => padding_box,
                    };
                    self.under.push(Under::Fill(screen(r)));
                }
                Some(_) => self.under.push(Under::Ink(screen(border_box))),
            }
            if bordered(node) {
                let b = border_box;
                let p = padding_box;
                for r in [
                    KRect::new(b.x0, b.y0, b.x1, p.y0),
                    KRect::new(b.x0, p.y1, b.x1, b.y1),
                    KRect::new(b.x0, b.y0, p.x0, b.y1),
                    KRect::new(p.x1, b.y0, b.x1, b.y1),
                ] {
                    if r.width() > 0.0 && r.height() > 0.0 {
                        self.under.push(Under::Ink(screen(r)));
                    }
                }
                if rounded {
                    self.under.push(Under::Ink(screen(border_box)));
                }
            }
        }
        if content(node) {
            let overflow = *node.scrollable_overflow();
            self.under
                .push(Under::Ink(screen(overflow.union(border_box))));
        }
    }

    /// `draw_children`: hoisted boxes under, the paint list, hoisted boxes
    /// over.
    fn children(&mut self, node: &Node, transform: Affine, clip: KRect) {
        let scale = self.scale;
        let scroll = node.scroll_offset();
        let transform = transform.then_translate(Vec2::new(-scroll.x * scale, -scroll.y * scale));
        let hoisted = |neg: bool| -> Vec<(NodeId, Vec2)> {
            node.stacking_context
                .as_ref()
                .map(|sc| {
                    let list: Vec<_> = if neg {
                        sc.neg_z_hoisted_children().collect()
                    } else {
                        sc.pos_z_hoisted_children().collect()
                    };
                    list.into_iter()
                        .map(|c| {
                            let p = c.position(node.tree(), node.id);
                            (c.node_id, Vec2::new(p.x as f64, p.y as f64) * scale)
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        for (id, at) in hoisted(true) {
            self.element(id, transform.pre_translate(at), clip);
        }
        let list: Vec<NodeId> = node
            .paint_children
            .borrow()
            .as_ref()
            .map(|c| c.to_vec())
            .unwrap_or_default();
        for id in list {
            let Some(child) = self.doc.get_node(id) else {
                continue;
            };
            let fixed = child.primary_styles().is_some_and(|s| {
                s.get_box().position == style::computed_values::position::T::Fixed
            });
            let at = if fixed && Some(node.id) == self.root {
                let s = self.doc.viewport_scroll();
                transform.pre_translate(Vec2::new(s.x * scale, s.y * scale))
            } else if let Some(o) = child.lifted_paint_offset(node.id) {
                transform.pre_translate(Vec2::new(o.x as f64 * scale, o.y as f64 * scale))
            } else {
                transform
            };
            self.element(id, at, clip);
        }
        for (id, at) in hoisted(false) {
            self.element(id, transform.pre_translate(at), clip);
        }
    }
}

/// The box a background colour fills.
enum Clip {
    Border,
    Padding,
}

/// What an element's background paints: none, a colour over a box, or
/// `Some(None)` for anything else (an image, a gradient, text clipping).
fn background(styles: &ComputedValues) -> Option<Option<Clip>> {
    use style::values::computed::BackgroundClip as B;
    let bg = styles.get_background();
    let images = bg
        .background_image
        .0
        .iter()
        .any(|i| !matches!(i, GenericImage::None));
    let color = bg
        .background_color
        .resolve_to_absolute(&styles.clone_color());
    if images {
        return Some(None);
    }
    if color.alpha <= 0.0 {
        return None;
    }
    let clips = &bg.background_clip.0;
    Some(match clips.last() {
        Some(B::BorderBox) | None => Some(Clip::Border),
        Some(B::PaddingBox) => Some(Clip::Padding),
        _ => None,
    })
}

/// Whether any corner of the element's box is rounded.
fn rounded(styles: &ComputedValues, width: f32, height: f32) -> bool {
    let b = styles.get_border();
    let (w, h) = (
        style::values::computed::CSSPixelLength::new(width),
        style::values::computed::CSSPixelLength::new(height),
    );
    [
        &b.border_top_left_radius,
        &b.border_top_right_radius,
        &b.border_bottom_right_radius,
        &b.border_bottom_left_radius,
    ]
    .iter()
    .any(|r| r.0.width.0.resolve(w).px() > 0.0 || r.0.height.0.resolve(h).px() > 0.0)
}

/// Whether the element has a border.
fn bordered(node: &Node) -> bool {
    let b = node.final_layout().border;
    b.left > 0.0 || b.right > 0.0 || b.top > 0.0 || b.bottom > 0.0
}

/// Whether the element has a box shadow.
fn shadowed(styles: &ComputedValues) -> bool {
    !styles.get_effects().box_shadow.0.is_empty()
}

/// Whether the element draws an outline.
fn outlined(styles: &ComputedValues) -> bool {
    use style::values::computed::{BorderStyle, OutlineStyle};
    matches!(
        styles.get_outline().outline_style,
        OutlineStyle::BorderStyle(b) if !matches!(b, BorderStyle::None | BorderStyle::Hidden)
    ) || matches!(styles.get_outline().outline_style, OutlineStyle::Auto)
}

/// Whether the element may draw scrollbars of its own.
fn scrolls(styles: &ComputedValues) -> bool {
    let b = styles.get_box();
    [b.overflow_x, b.overflow_y]
        .iter()
        .any(|o| matches!(o, Overflow::Scroll | Overflow::Auto))
}

/// Whether the element's subtree is drawn as a group: an opacity, a
/// filter, a blend, a mask or a clip of its own.
pub(super) fn has_effects(styles: &ComputedValues) -> bool {
    use style::values::computed::basic_shape::ClipPath;
    let e = styles.get_effects();
    e.opacity != 1.0
        || !e.filter.0.is_empty()
        || !e.backdrop_filter.0.is_empty()
        || e.mix_blend_mode != style::computed_values::mix_blend_mode::T::Normal
        || !matches!(e.clip, style::values::generics::GenericClipRectOrAuto::Auto)
        || styles.get_box().isolation == style::computed_values::isolation::T::Isolate
        || !matches!(styles.get_svg().clip_path, ClipPath::None)
        || styles
            .get_svg()
            .mask_image
            .0
            .iter()
            .any(|i| !matches!(i, GenericImage::None))
}

/// Whether the element is replaced or a control, which Blitz clips to its
/// box.
fn special(node: &Node) -> bool {
    use blitz_dom::node::SpecialElementData as S;
    node.element_data().is_some_and(|e| {
        e.raster_image_data().is_some()
            || e.sub_doc_data().is_some()
            || e.text_input_data().is_some()
    }) || node
        .element_data()
        .is_some_and(|e| !matches!(e.special_data, S::None | S::Stylesheet(_) | S::TableRoot(_)))
}

/// Whether the element draws content of its own: text, an image, an SVG,
/// a control, a list marker or a table's lines.
fn content(node: &Node) -> bool {
    let Some(e) = node.element_data() else {
        return false;
    };
    if special(node)
        || e.list_item_data.is_some()
        || e.name.local == local_name!("input")
        || matches!(
            e.special_data,
            blitz_dom::node::SpecialElementData::TableRoot(_)
        )
        || node.svg_ink().is_some()
    {
        return true;
    }
    if node.flags.is_inline_root() {
        return e
            .inline_layout_data
            .as_ref()
            .is_none_or(|t| !t.text.trim().is_empty() || t.layout.inline_boxes().len() > 0);
    }
    false
}

#[cfg(test)]
mod tests {
    use crate::{Config, Device, Host, Metrics, Mods, PointerKind, ScrollInput, ScrollUnit};

    fn cmd(pairs: &[(&str, &str)], payload: &[u8]) -> hotty::Message {
        hotty::Message::new(pairs.iter().copied().collect(), payload.to_vec())
    }

    /// A canvas of tiles in a clipping box, moved by the host's
    /// translation, with `extra` in its style and a bar over it.
    fn canvas(extra: &str) -> String {
        let mut html = format!(
            "<style>body{{margin:0;background:#202020;font:14px sans-serif;color:#222}}\
             #c{{position:absolute;left:20px;top:10px;width:700px;height:400px;overflow:hidden;background:#fafafa}}\
             #w{{position:absolute;left:0;top:0;width:0;height:0;\
                translate:calc(var(--hotty-translate-x,0)*1px) calc(var(--hotty-translate-y,0)*1px);\
                scale:var(--hotty-scale,1);transform-origin:0 0}}\
             .t{{position:absolute;width:150px;height:90px;border:1px solid #888;border-radius:8px;\
                background:linear-gradient(#cde,#8ab);box-shadow:0 2px 6px #0006;padding:6px}}\
             #bar{{position:absolute;left:60px;top:30px;width:300px;height:36px;background:#333d;\
                border-radius:6px;color:#eee;z-index:2}}\
             {extra}</style>\
             <div id=c data-on='drag wheel' data-wheel=move><div id=w>"
        );
        for i in 0..40 {
            let (x, y) = ((i % 8) * 170 - 300, (i / 8) * 110 - 120);
            html.push_str(&format!(
                "<div class=t id=t{i} style='left:{x}px;top:{y}px'>tile {i} \
                 <svg width=30 height=30><circle cx=15 cy=15 r=12 fill=#c64 /></svg></div>"
            ));
        }
        html.push_str("</div></div><div id=bar>tools</div>");
        html
    }

    /// Surface `x`, 80 by 24 cells of 10 by 20 device pixels, paced, in a
    /// 0.12 session, showing `doc`.
    fn placed(scale: f32, doc: &str) -> Host {
        let mut h = Host::new(Config {
            metrics: Metrics {
                cell_w: 10,
                cell_h: 20,
                scale,
            },
            ..Config::default()
        });
        let fx = h.handle(&cmd(&[("a", "q"), ("n", "1"), ("v", "0.12")], b""));
        h.pace(fx);
        h.handle(&cmd(&[("a", "doc"), ("s", "x")], doc.as_bytes()));
        h.handle(&cmd(
            &[
                ("a", "place"),
                ("s", "x"),
                ("c", "80"),
                ("r", "24"),
                ("pace", "1"),
            ],
            b"",
        ));
        h.render_dirty(&mut |_, _, _| {});
        h
    }

    fn settle(h: &mut Host, fx: Vec<crate::Effect>) {
        h.pace(fx);
        h.render_dirty(&mut |_, _, _| {});
        let owed = h.take_events();
        h.pace(owed);
    }

    fn pointer(h: &mut Host, kind: PointerKind, x: f32, y: f32) {
        let fx = h.pointer("x", kind, x, y, Mods::default());
        settle(h, fx);
    }

    /// A wheel's move by `dy` at the middle of the canvas, in the gesture
    /// of the one before whatever the clock says: on a loaded machine a
    /// frame can take longer than the wheel's gesture lasts.
    fn wheel(h: &mut Host, dy: f64, ctrl: bool) {
        let now = std::time::Instant::now();
        if let Some(g) = h.gesture.as_mut() {
            g.at = now;
        }
        for s in h.surfaces.values_mut() {
            for p in &mut s.feedback.parts {
                if p.wheeled_at.is_some() {
                    p.wheeled_at = Some(now);
                }
            }
        }
        let out = h.scroll(
            "x",
            &ScrollInput {
                device: Device::Mouse,
                x: 400.0,
                y: 200.0,
                dy,
                unit: ScrollUnit::Pixels,
                precise: true,
                mods: Mods {
                    ctrl,
                    ..Mods::default()
                },
                ..ScrollInput::default()
            },
        );
        settle(h, out.effects);
    }

    /// The pixels of `h`'s frame that differ, by more than 1 a channel,
    /// from a whole repaint of `full`, and their bounds.
    fn unlike(h: &Host, full: &mut Host) -> (usize, Option<(usize, usize, usize, usize)>) {
        // The wheel has not rested since `h` drew, however slow the
        // machine: at rest a pan is shown off whole pixels.
        let now = std::time::Instant::now();
        for s in full.surfaces.values_mut() {
            for p in &mut s.feedback.parts {
                if p.wheeled_at.is_some() {
                    p.wheeled_at = Some(now);
                }
            }
        }
        full.repaint();
        full.render_dirty(&mut |_, _, _| {});
        let (a, b) = (h.frame("x").unwrap(), full.frame("x").unwrap());
        assert_eq!((a.width, a.height), (b.width, b.height));
        let w = a.width as usize;
        let off: Vec<(usize, usize)> = a
            .rgba
            .chunks(4)
            .zip(b.rgba.chunks(4))
            .enumerate()
            .filter(|(_, (p, q))| p.iter().zip(q.iter()).any(|(a, b)| a.abs_diff(*b) > 1))
            .map(|(k, _)| (k % w, k / w))
            .collect();
        let bounds = off
            .iter()
            .fold(None, |b: Option<(usize, usize, usize, usize)>, &(x, y)| {
                Some(b.map_or((x, y, x, y), |(x0, y0, x1, y1)| {
                    (x0.min(x), y0.min(y), x1.max(x), y1.max(y))
                }))
            });
        (off.len(), bounds)
    }

    fn shifts(h: &Host) -> u32 {
        h.surfaces["x"].shifts
    }

    fn painted(h: &Host) -> u64 {
        h.surfaces["x"].painted
    }

    /// Drags the canvas of `doc` on two hosts through `moves` (device
    /// pixels): one renders as it goes, the other paints whole each time,
    /// and every frame must be the same. Returns, for each move, whether
    /// it moved pixels and how many it painted.
    fn drag(scale: f32, doc: &str, moves: &[(f32, f32)]) -> Vec<(bool, u64)> {
        let (mut h, mut full) = (placed(scale, doc), placed(scale, doc));
        let start = (400.0, 300.0);
        for host in [&mut h, &mut full] {
            pointer(host, PointerKind::Move, start.0, start.1);
            pointer(host, PointerKind::Down, start.0, start.1);
        }
        let mut out = Vec::new();
        for &(x, y) in moves {
            let before = shifts(&h);
            pointer(&mut h, PointerKind::Move, x, y);
            pointer(&mut full, PointerKind::Move, x, y);
            out.push((shifts(&h) > before, painted(&h)));
            let (n, bounds) = unlike(&h, &mut full);
            assert_eq!(n, 0, "scale {scale}, moved to {x},{y}: within {bounds:?}");
        }
        out
    }

    const MOVES: &[(f32, f32)] = &[
        (390.0, 300.0),
        (380.0, 296.0),
        (371.0, 280.0),
        (352.0, 285.0),
        (360.0, 301.0),
        (420.0, 330.0),
        (415.0, 333.0),
    ];

    #[test]
    fn a_pan_moves_its_pixels_and_they_are_a_full_paints() {
        for scale in [1.0, 1.6, 2.0] {
            let doc = canvas("");
            let runs = drag(scale, &doc, MOVES);
            let area = (800.0 * 480.0 * scale * scale) as u64;
            // The first move starts the drag, which marks the element.
            for (i, &(shifted, px)) in runs.iter().enumerate().skip(1) {
                assert!(shifted, "scale {scale}: move {i} painted as usual");
                // A move of a few pixels paints a few strips and the bar.
                let (x, y) = (MOVES[i].0 - MOVES[i - 1].0, MOVES[i].1 - MOVES[i - 1].1);
                if x.abs() + y.abs() <= 25.0 {
                    assert!(
                        px * 3 < area,
                        "scale {scale}: move {i} painted {px} of {area}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_move_paints_what_it_uncovered_and_the_bar_over_the_canvas() {
        let runs = drag(1.0, &canvas(""), &[(390.0, 300.0), (380.0, 300.0)]);
        // A strip 10 pixels wide down the canvas, and the bar, a pixel
        // wider for its edges, from where it is to where the move took it,
        // each with a blit's margin of 8 pixels.
        let strip = (10 + 16) * (400 + 16);
        let bar = (300 + 10 + 2 + 16) * (36 + 2 + 16);
        let (shifted, px) = runs[1];
        assert!(shifted);
        assert_eq!(px, strip + bar);
    }

    #[test]
    fn a_move_by_part_of_a_device_pixel_shows_whole_ones_and_moves_pixels() {
        for scale in [1.0, 1.6] {
            let runs = drag(
                scale,
                &canvas(""),
                &[
                    (390.0, 300.0),
                    (380.5, 300.0),
                    (371.3, 300.25),
                    (365.7, 290.6),
                ],
            );
            assert!(runs.iter().skip(1).all(|r| r.0), "{runs:?}");
        }
    }

    #[test]
    fn a_translation_that_changes_more_than_translate_paints_as_usual() {
        let doc = canvas("#w{opacity:calc(0.9 + var(--hotty-translate-x,0) / 1000)}");
        let runs = drag(1.0, &doc, MOVES);
        assert!(runs.iter().all(|r| !r.0), "{runs:?}");
    }

    #[test]
    fn a_backdrop_that_varies_under_the_canvas_paints_as_usual() {
        let doc = canvas("#c{background:linear-gradient(90deg,#fff,#ccc)}");
        let runs = drag(1.6, &doc, MOVES);
        assert!(runs.iter().all(|r| !r.0), "{runs:?}");
    }

    #[test]
    fn a_delta_in_the_same_frame_paints_the_box_it_changed() {
        let doc = canvas("");
        let (mut h, mut full) = (placed(1.0, &doc), placed(1.0, &doc));
        let ops = rmp_serde::to_vec_named(&serde_json::json!({
            "ops": [{"op": "text", "t": "t9", "v": "changed"}]
        }))
        .unwrap();
        for host in [&mut h, &mut full] {
            pointer(host, PointerKind::Move, 400.0, 300.0);
            pointer(host, PointerKind::Down, 400.0, 300.0);
            pointer(host, PointerKind::Move, 390.0, 300.0);
            let fx = host.pointer("x", PointerKind::Move, 380.0, 300.0, Mods::default());
            host.pace(fx);
            host.handle(&cmd(&[("a", "delta"), ("s", "x")], &ops));
        }
        // The pixels move, and the tile whose text changed is painted
        // where it was moved to and where it is.
        let (before, caught_before) = (shifts(&h), caught(&h));
        h.render_dirty(&mut |_, _, _| {});
        assert_eq!((shifts(&h), caught(&h)), (before + 1, caught_before + 1));
        assert_eq!(unlike(&h, &mut full).0, 0);
        // The next move is a pan alone again.
        pointer(&mut h, PointerKind::Move, 370.0, 300.0);
        pointer(&mut full, PointerKind::Move, 370.0, 300.0);
        assert_eq!(shifts(&h), before + 2);
        assert_eq!(unlike(&h, &mut full).0, 0);
    }

    /// The canvas, its world placed by the program's camera (`--cy` on
    /// `#w`, as hotty-surf's canvas does) and moved by the host's
    /// translation, with `extra` in its style.
    fn camera(extra: &str) -> String {
        canvas(&format!(
            "#w{{translate:calc(var(--hotty-translate-x,0)*1px) \
                calc((var(--hotty-translate-y,0) + var(--cy,0))*1px)}}{extra}"
        ))
    }

    fn delta(h: &mut Host, ops: serde_json::Value) {
        let ops = rmp_serde::to_vec_named(&serde_json::json!({ "ops": ops })).unwrap();
        let fx = h.handle(&cmd(&[("a", "delta"), ("s", "x")], &ops));
        h.pace(fx);
    }

    fn ready(h: &mut Host, ack: u64) {
        let ack = ack.to_string();
        let fx = h.handle(&cmd(&[("a", "ready"), ("s", "x"), ("ack", &ack)], b""));
        h.pace(fx);
    }

    fn caught(h: &Host) -> u32 {
        h.surfaces["x"].caught_ups
    }

    /// The program's answer to the wheel's first round, as hotty-surf's
    /// canvas makes it: its camera moved by what the round moved (`cy`),
    /// a tile added and one removed, and the round answered.
    fn catch_up(h: &mut Host, cy: f64) {
        delta(
            h,
            serde_json::json!([
                {"op": "var", "t": "w", "k": "cy", "v": cy.to_string()},
                {"op": "append", "t": "w",
                 "v": "<div class=t id=n1 style='left:230px;top:200px'>new <svg width=30 height=30><circle cx=15 cy=15 r=12 fill=#46c /></svg></div>"},
                {"op": "remove", "t": "t12"},
            ]),
        );
        ready(h, 1);
    }

    #[test]
    fn a_delta_that_catches_up_with_the_wheel_paints_only_what_it_changed() {
        let doc = camera("");
        let (mut h, mut full) = (placed(1.0, &doc), placed(1.0, &doc));
        for host in [&mut h, &mut full] {
            pointer(host, PointerKind::Move, 400.0, 200.0);
            wheel(host, 30.0, false);
            wheel(host, 24.0, false);
        }
        assert_eq!(unlike(&h, &mut full).0, 0);
        // The answer takes 30 out of what the host shows and puts it in
        // the camera: the world stays where it is, and only the tiles that
        // came and went are painted.
        let (shifted, before) = (shifts(&h), caught(&h));
        for host in [&mut h, &mut full] {
            catch_up(host, -30.0);
            host.render_dirty(&mut |_, _, _| {});
        }
        assert_eq!((shifts(&h), caught(&h)), (shifted, before + 1));
        assert!(painted(&h) < 800 * 480 / 4, "painted {}", painted(&h));
        assert_eq!(unlike(&h, &mut full).0, 0);
    }

    #[test]
    fn a_delta_that_catches_up_while_the_wheel_goes_on_moves_pixels() {
        for scale in [1.0, 1.6] {
            let doc = camera("");
            let (mut h, mut full) = (placed(scale, &doc), placed(scale, &doc));
            for host in [&mut h, &mut full] {
                pointer(host, PointerKind::Move, 400.0, 200.0);
                wheel(host, 30.0, false);
                wheel(host, 24.0, false);
            }
            // The answer and the next step of the wheel in one frame: the
            // world moves by the step alone.
            let (shifted, before) = (shifts(&h), caught(&h));
            for host in [&mut h, &mut full] {
                catch_up(host, -30.0);
                wheel(host, 10.0, false);
            }
            assert_eq!(
                (shifts(&h), caught(&h)),
                (shifted + 1, before + 1),
                "scale {scale}"
            );
            let area = (800.0 * 480.0 * scale * scale) as u64;
            assert!(
                painted(&h) * 3 < area,
                "scale {scale}: painted {}",
                painted(&h)
            );
            let (n, bounds) = unlike(&h, &mut full);
            assert_eq!(n, 0, "scale {scale}: within {bounds:?}");
        }
    }

    /// Wheels the canvas of `doc` on two hosts, answers the first round
    /// as `catch_up` does, and checks the frames are the same. Returns
    /// whether the frame was painted box by box.
    fn caught_with(doc: &str) -> bool {
        let (mut h, mut full) = (placed(1.0, doc), placed(1.0, doc));
        for host in [&mut h, &mut full] {
            pointer(host, PointerKind::Move, 400.0, 200.0);
            wheel(host, 30.0, false);
            wheel(host, 24.0, false);
        }
        let before = caught(&h);
        for host in [&mut h, &mut full] {
            catch_up(host, -30.0);
            host.render_dirty(&mut |_, _, _| {});
        }
        assert_eq!(unlike(&h, &mut full).0, 0);
        caught(&h) > before
    }

    #[test]
    fn a_delta_that_restyles_the_tiles_paints_each_where_it_was_and_is() {
        // The camera's property colours every tile, each a child of what
        // the delta changed.
        assert!(caught_with(&camera(
            ".t{background:hsl(calc(var(--cy,0)*3deg) 40% 80%)}"
        )));
    }

    #[test]
    fn a_delta_that_restyles_what_it_did_not_reach_paints_as_usual() {
        // The camera's property shows through each tile's drawing: where
        // that painted is not known.
        assert!(!caught_with(&camera(
            ".t svg{opacity:calc(0.5 + var(--cy,0) / -100)}"
        )));
    }

    #[test]
    fn under_move_hold_every_step_of_a_touchpad_pan_moves_pixels() {
        let doc = canvas("").replace("data-wheel=move", "data-wheel='move hold'");
        let (mut h, mut full) = (placed(1.6, &doc), placed(1.6, &doc));
        for host in [&mut h, &mut full] {
            pointer(host, PointerKind::Move, 400.0, 200.0);
            wheel(host, 12.0, false);
        }
        // The program answers each round without moving anything: what
        // the host holds only grows, and each frame moves pixels.
        for (round, dy) in [7.5, 13.0, -9.0, 21.0, 4.0].into_iter().enumerate() {
            let before = shifts(&h);
            for host in [&mut h, &mut full] {
                ready(host, round as u64 + 1);
                wheel(host, dy, false);
            }
            assert_eq!(shifts(&h), before + 1, "step {round}");
            let (n, bounds) = unlike(&h, &mut full);
            assert_eq!(n, 0, "step {round}: within {bounds:?}");
        }
    }

    #[test]
    fn the_wheel_pans_by_moving_pixels_and_a_zoom_paints_as_usual() {
        let doc = canvas("");
        let steps: [(f64, bool); 3] = [(30.0, false), (24.0, false), (-40.0, true)];
        let mut h = placed(1.0, &doc);
        pointer(&mut h, PointerKind::Move, 400.0, 200.0);
        let mut seen = Vec::new();
        for (dy, ctrl) in steps {
            let before = shifts(&h);
            wheel(&mut h, dy, ctrl);
            seen.push((shifts(&h) > before, h.frame("x").unwrap().rgba.clone()));
        }
        assert_eq!(
            seen.iter().map(|s| s.0).collect::<Vec<_>>(),
            [false, true, false],
            "the first marks the element, the second pans, the third zooms"
        );
        let mut full = placed(1.0, &doc);
        pointer(&mut full, PointerKind::Move, 400.0, 200.0);
        for (i, (dy, ctrl)) in steps.into_iter().enumerate() {
            wheel(&mut full, dy, ctrl);
            full.repaint();
            full.render_dirty(&mut |_, _, _| {});
            let unlike = full
                .frame("x")
                .unwrap()
                .rgba
                .chunks(4)
                .zip(seen[i].1.chunks(4))
                .filter(|(p, q)| p.iter().zip(q.iter()).any(|(a, b)| a.abs_diff(*b) > 1))
                .count();
            assert_eq!(unlike, 0, "step {i}");
        }
    }
}
