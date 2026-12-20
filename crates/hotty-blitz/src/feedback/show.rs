//! What the document shows of the hold (SPEC §9.11): the properties,
//! `data-hotty-moving` and `aria-busy`, set as the host's on the element
//! (blitz-dom's `set_host_property`, `set_host_attribute`), and `:active`
//! held from the press to the release.

use std::collections::BTreeMap;

use blitz_dom::{BaseDocument, LocalName, NodeId, QualName, ns};

use super::hold::{Feedback, Part, What};
use super::moves::{Composed, WheelOp};
use crate::paint::Tracker;
use crate::scroll::root_scale;

const TRANSLATE: [&str; 2] = ["--hotty-translate-x", "--hotty-translate-y"];
const ORIGIN: [&str; 2] = ["--hotty-origin-x", "--hotty-origin-y"];

/// What is set on one element.
#[derive(Default, PartialEq)]
pub(crate) struct Shown {
    node: Option<NodeId>,
    properties: BTreeMap<String, String>,
    attributes: BTreeMap<&'static str, &'static str>,
}

/// An element's parts taken together.
#[derive(Default)]
struct Sum {
    moved: Composed,
    gesture: bool,
    shown: Shown,
}

impl Part {
    fn moving_attribute(&self) -> bool {
        self.coast.is_some()
            || match self.what {
                What::Drag | What::Gesture => !self.released && self.cut.is_none(),
                What::Wheel => !self.released,
                What::Bounce => false,
            }
    }

    /// Moves `moved` as this part does, after those that began before it.
    fn moves(&self, moved: &mut Composed) {
        match self.what {
            What::Drag => moved.pan([0, 1].map(|i| self.translate[i] - self.committed[i])),
            What::Gesture => {
                if let Some(c) = &self.centre {
                    moved.pan(c.carried);
                    moved.turn((c.pivot[0], c.pivot[1]).into(), self.scale, self.rotation);
                    moved.pan(self.translate);
                }
                if let Some((at, by)) = self.settled {
                    moved.settle(at, by);
                }
            }
            What::Wheel if self.hold => {
                // The program scales the element round by round and moves
                // it by the held moves only at the rest: its scaling shows
                // beneath what is held, about the point under the pointer.
                for w in &self.wheels {
                    if let WheelOp::Zoom { at, by } = w.op {
                        moved.turn(at, by, 0.0);
                    }
                }
                moved.pan(self.held());
                if let Some((at, by)) = self.settled {
                    moved.settle(at, by);
                }
            }
            What::Wheel => {
                // A policy that settles the rest holds the moves as a drag
                // does; otherwise they stand one by one until answered.
                let stays = self.release.stays();
                for w in &self.wheels {
                    match w.op {
                        WheelOp::Pan(by) if stays => moved.pan(by),
                        WheelOp::Pan(_) => {}
                        WheelOp::Zoom { at, by } => moved.turn(at, by, 0.0),
                    }
                }
                if !stays {
                    moved.pan(if self.released {
                        self.translate
                    } else {
                        self.release.dragged(self.total)
                    });
                }
                if let Some((at, by)) = self.settled {
                    moved.settle(at, by);
                }
            }
            What::Bounce => {
                if let Some((at, by)) = self.settled {
                    moved.settle(at, by);
                }
            }
        }
    }
}

impl Part {
    /// The plain wheel's moves the host holds under `data-wheel="move
    /// hold"`, which the program has not made: all of them, or where a
    /// policy settles the rest, where it takes them.
    pub fn held(&self) -> [f64; 2] {
        if !self.release.stays() {
            return if self.released {
                self.translate
            } else {
                self.release.dragged(self.total)
            };
        }
        self.wheels.iter().fold([0.0, 0.0], |t, w| match w.op {
            WheelOp::Pan(by) => [t[0] + by[0], t[1] + by[1]],
            WheelOp::Zoom { .. } => t,
        })
    }
}

/// A number as `calc()` takes it, to a thousandth.
fn css_number(v: f64) -> String {
    let v = (v * 1000.0).round() / 1000.0;
    format!("{}", if v == 0.0 { 0.0 } else { v })
}

fn attribute(name: &str) -> QualName {
    QualName::new(None, ns!(), LocalName::from(name))
}

impl Feedback {
    /// What each element of `doc` should show: its parts' transforms
    /// composed.
    fn wanted(&self, doc: &BaseDocument, scale: f64) -> BTreeMap<String, Shown> {
        let mut elements: BTreeMap<&str, Sum> = BTreeMap::new();
        for part in &self.parts {
            let Sum {
                moved,
                gesture,
                shown,
            } = elements.entry(&part.element).or_default();
            part.moves(moved);
            *gesture |= part.what == What::Gesture;
            if let Some((name, value)) = &part.snap {
                shown.properties.insert(name.clone(), value.clone());
            }
            if part.released {
                shown.attributes.insert("aria-busy", "true");
            }
            if part.moving_attribute() {
                shown.attributes.insert("data-hotty-moving", "");
            }
        }
        elements
            .into_iter()
            .map(|(id, sum)| {
                let Sum {
                    moved,
                    gesture,
                    mut shown,
                } = sum;
                shown.node = doc.get_element_by_id(id);
                let root = shown.node.map_or([1.0, 1.0], |n| root_scale(doc, n));
                let mut set = |name: &str, value: String| {
                    shown.properties.insert(name.into(), value);
                };
                // A pan alone, while it moves, is shown in whole device
                // pixels, as a browser scrolls: the next frame can then move
                // the last one's pixels (`surface/pan.rs`). At rest it shows
                // where the pointer or the coast put it.
                let whole = moved.origin.is_none()
                    && !gesture
                    && scale > 0.0
                    && root == [1.0, 1.0]
                    && shown.attributes.contains_key("data-hotty-moving");
                let translate = moved.translate();
                for (name, v) in TRANSLATE
                    .into_iter()
                    .zip([0, 1].map(|i| translate[i] / root[i]))
                {
                    let v = if whole {
                        (v * scale).round() / scale
                    } else {
                        v
                    };
                    set(name, css_number(v));
                }
                if let Some(origin) = moved.origin {
                    for (name, v) in ORIGIN
                        .into_iter()
                        .zip([origin.x / root[0], origin.y / root[1]])
                    {
                        set(name, css_number(v));
                    }
                    set("--hotty-scale", css_number(moved.scale));
                }
                if gesture {
                    set("--hotty-rotate", css_number(moved.rotation));
                }
                (id.to_string(), shown)
            })
            .collect()
    }

    /// The parts of the element with id `id` composed, but for what shows
    /// past a zoom limit.
    pub fn composed(&self, id: &str) -> Composed {
        let mut moved = Composed::default();
        for part in self
            .parts
            .iter()
            .filter(|p| p.element == id && p.what != What::Bounce)
        {
            part.moves(&mut moved);
        }
        moved
    }

    /// Translation can bypass writing style only while everything else the
    /// document sees is identical to what was resolved at promotion.
    pub(crate) fn layer_travel(&self, doc: &BaseDocument) -> Option<(NodeId, [f64; 2])> {
        let [part] = self.parts.as_slice() else {
            return None;
        };
        if part.ink.is_some() || !self.inked.is_empty() || self.shown.len() != 1 {
            return None;
        }
        let old = self.shown.get(&part.element)?;
        let node = old.node?;
        if doc.get_element_by_id(&part.element) != Some(node) {
            return None;
        }
        if !(part.what == What::Drag || part.what == What::Wheel && part.hold)
            || !part.moving_attribute()
            || part.snap.is_some()
            || !old.attributes.contains_key("data-hotty-moving")
            || old.attributes.contains_key("aria-busy") != part.released
            || old.properties.len() != TRANSLATE.len()
            || !TRANSLATE.iter().all(|&k| old.properties.contains_key(k))
        {
            return None;
        }
        let mut moved = Composed::default();
        part.moves(&mut moved);
        moved.origin.is_none().then(|| (node, moved.translate()))
    }

    /// Brings the document up to what the parts say, after they changed or
    /// the document did: an element is found again by its id. Returns
    /// whether it changed anything.
    pub fn show(&mut self, doc: &mut BaseDocument, damage: &mut Tracker, scale: f64) -> bool {
        if self.parts.is_empty() && self.shown.is_empty() {
            return false;
        }
        let wanted = self.wanted(doc, scale);
        let mut changed = false;
        // What was set on an element that no longer wants it, or that is
        // no longer the one with its id.
        for (id, old) in std::mem::take(&mut self.shown) {
            let new = wanted.get(&id);
            let Some(node) = old.node.filter(|&n| doc.get_node(n).is_some()) else {
                continue;
            };
            let same = new.is_some_and(|n| n.node == Some(node));
            let gone: Vec<&String> = old
                .properties
                .keys()
                .filter(|k| !same || !new.is_some_and(|n| n.properties.contains_key(*k)))
                .collect();
            let unset: Vec<&str> = old
                .attributes
                .keys()
                .copied()
                .filter(|k| !same || !new.is_some_and(|n| n.attributes.contains_key(k)))
                .collect();
            if gone.is_empty() && unset.is_empty() {
                if same {
                    self.shown.insert(id, old);
                }
                continue;
            }
            changed = true;
            damage.touch(doc, node, scale);
            let mut doc = doc.mutate();
            for name in gone {
                doc.set_host_property(node, name, None);
            }
            for name in unset {
                doc.set_host_attribute(node, attribute(name), None);
            }
        }
        for (id, new) in wanted {
            let Some(node) = new.node else {
                continue;
            };
            let old = self.shown.get(&id).filter(|o| o.node == Some(node));
            let set: Vec<(&String, &String)> = new
                .properties
                .iter()
                .filter(|(k, v)| old.and_then(|o| o.properties.get(*k)) != Some(*v))
                .collect();
            let add: Vec<(&str, &str)> = new
                .attributes
                .iter()
                .filter(|(k, _)| !old.is_some_and(|o| o.attributes.contains_key(*k)))
                .map(|(k, v)| (*k, *v))
                .collect();
            if !set.is_empty() || !add.is_empty() {
                changed = true;
                // A move of the translation alone may be a pan whose pixels
                // the next frame moves rather than paints (`Surface::pan_plan`).
                let pan =
                    add.is_empty() && set.iter().all(|(k, _)| TRANSLATE.contains(&k.as_str()));
                if pan {
                    damage.touch_pan(doc, node, scale);
                } else {
                    damage.touch(doc, node, scale);
                }
                let mut doc = doc.mutate();
                for (name, value) in set {
                    doc.set_host_property(node, name, Some(value));
                }
                for (name, value) in add {
                    doc.set_host_attribute(node, attribute(name), Some(value));
                }
            }
            self.shown.insert(id, new);
        }
        changed
    }

    /// Pointer `slot` pressed what it drags: `:active` until it releases.
    pub fn press(
        &mut self,
        doc: &mut BaseDocument,
        damage: &mut Tracker,
        scale: f64,
        slot: u64,
        node: NodeId,
    ) {
        self.release_press(doc, damage, scale, slot);
        damage.touch(doc, node, scale);
        let chain = doc.hold_active(node);
        self.active.push((slot, chain));
    }

    /// Pointer `slot` was released, or lost. Returns whether it held.
    pub fn release_press(
        &mut self,
        doc: &mut BaseDocument,
        damage: &mut Tracker,
        scale: f64,
        slot: u64,
    ) -> bool {
        let Some(i) = self.active.iter().position(|a| a.0 == slot) else {
            return false;
        };
        let (_, chain) = self.active.remove(i);
        if let Some(&node) = chain.last()
            && doc.get_node(node).is_some()
        {
            damage.touch(doc, node, scale);
        }
        doc.release_active(&chain);
        true
    }
}
