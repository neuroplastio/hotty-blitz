//! Paced events (V11-01, provisional): on a surface placed with `P=1`, the
//! program sets the rate of its frequent events by answering. After a round
//! of events goes out, the next drag, wheel, gesture, hover, caret, view,
//! fit and input are held, and merged, until the program sends the surface
//! anything (`a=ready` when nothing changed). One answer releases all of
//! them. Every other event sends what is held first, then itself, so a
//! merged event never jumps one.
//!
//! Drags merge per element and finger: coalesced, the last step; precise
//! (`path` beside `drag` in the element's `data-on`), every step since the
//! last sent, `pts: [[x, y, t], …]` with `t` the milliseconds since the
//! drag's `dragstart`. A `dragend` carries the steps since the last sent.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use hotty::{Control, Decoder, Fed, Message};
use serde_json::{Value, json};

use crate::Effect;
use crate::trace::{self, Arg};

/// The kinds a paced surface holds while the program hasn't answered.
const HELD: [&str; 8] = [
    "drag", "wheel", "gesture", "hover", "caret", "view", "fit", "input",
];

/// What the device said of the input under way: its event time in ms, on
/// a clock of the platform's, and a pen's pressure.
#[derive(Clone, Copy, Debug, Default)]
pub struct Meta {
    pub time: Option<u32>,
    pub pressure: Option<f32>,
}

/// When a drag started: on the host's clock, and on the device's.
#[derive(Clone, Copy)]
struct Start {
    at: Instant,
    device: Option<u32>,
}

#[derive(Default)]
pub struct Pacer {
    surfaces: HashMap<String, Paced>,
    /// When each drag started, by surface, element and finger: a precise
    /// step's `t` counts from it.
    starts: HashMap<(String, String, i64), Start>,
    decoder: Decoder,
    /// What answers released, to go out first at the next [`Pacer::pace`],
    /// past the holding it was released from.
    released: Vec<Effect>,
}

#[derive(Default)]
struct Paced {
    /// A round went out that the program hasn't answered.
    waiting: bool,
    held: Vec<Held>,
    /// The drags that are precise, by element and finger, with the steps
    /// not yet sent.
    precise: HashSet<(String, i64)>,
}

struct Held {
    control: Control,
    body: Value,
    /// What it merges with: its kind, element and finger.
    key: (String, String, i64),
    /// How many events it stands for.
    merged: u32,
}

impl Pacer {
    /// Whether surface `s` is paced.
    pub fn paced(&self, s: &str) -> bool {
        self.surfaces.contains_key(s)
    }

    /// Effects already paced, to go out first at the next [`Pacer::pace`].
    pub fn pass(&mut self, effects: Vec<Effect>) {
        self.released.extend(effects);
    }

    pub fn any(&self) -> bool {
        !self.surfaces.is_empty() || !self.released.is_empty()
    }

    pub fn is_paced(&self, surface: &str) -> bool {
        self.surfaces.contains_key(surface)
    }

    /// A command from the program. It answers the surface it names, which
    /// releases what it held to the next [`Pacer::pace`]; a placement turns
    /// pacing on or off (`P`).
    pub fn command(&mut self, cmd: &Message) {
        let Some(surface) = cmd.get("s") else {
            return;
        };
        let out = &mut self.released;
        match (cmd.action(), cmd.get("P")) {
            ("place", Some("1")) => {
                self.surfaces.entry(surface.to_string()).or_default();
            }
            ("place", Some("0")) => {
                if let Some(mut p) = self.surfaces.remove(surface) {
                    flush(surface, &mut p, out);
                }
                return;
            }
            _ => {}
        }
        if let Some(p) = self.surfaces.get_mut(surface) {
            p.waiting = false;
            if !p.held.is_empty() {
                flush(surface, p, out);
                p.waiting = true;
            }
        }
    }

    /// The effects the host made, paced: what a paced surface holds stays
    /// here until the program answers. `precise` says whether an element
    /// of a surface asks for precise drags.
    pub fn pace(
        &mut self,
        effects: Vec<Effect>,
        precise: &dyn Fn(&str, &str) -> bool,
        meta: Option<Meta>,
    ) -> Vec<Effect> {
        let meta = meta.unwrap_or_default();
        let mut out = std::mem::take(&mut self.released);
        if self.surfaces.is_empty() {
            out.extend(effects);
            return out;
        }
        out.reserve(effects.len());
        for e in effects {
            let Effect::Reply(bytes) = &e else {
                out.push(e);
                continue;
            };
            let Fed::Complete(m) = self.decoder.feed(bytes) else {
                out.push(e);
                continue;
            };
            let surface = m.get("s").unwrap_or_default().to_string();
            if m.action() != "ev" || !self.surfaces.contains_key(&surface) {
                out.push(e);
                continue;
            }
            let kind = m.get("e").unwrap_or_default().to_string();
            let target = m.get("t").unwrap_or_default().to_string();
            let body: Value = if m.payload.is_empty() {
                Value::Null
            } else {
                rmp_serde::from_slice(&m.payload).unwrap_or(Value::Null)
            };
            let finger = body.get("finger").and_then(Value::as_i64).unwrap_or(-1);
            let now = Instant::now();
            let p = self.surfaces.get_mut(&surface).expect("paced");
            match kind.as_str() {
                "dragstart" => {
                    flush(&surface, p, &mut out);
                    self.starts.insert(
                        (surface.clone(), target.clone(), finger),
                        Start {
                            at: now,
                            device: meta.time,
                        },
                    );
                    if precise(&surface, &target) {
                        p.precise.insert((target.clone(), finger));
                    }
                    out.push(e);
                    p.waiting = true;
                }
                "dragend" => {
                    let start = self
                        .starts
                        .remove(&(surface.clone(), target.clone(), finger));
                    // The held drag of this element and finger goes first,
                    // and the dragend carries the step it ends on.
                    flush(&surface, p, &mut out);
                    if p.precise.remove(&(target.clone(), finger)) {
                        let mut body = body;
                        add_point(&mut body, start, now, meta);
                        out.push(Effect::Reply(encode(&m.control, &body)));
                    } else {
                        out.push(e);
                    }
                    p.waiting = true;
                }
                k if HELD.contains(&k) => {
                    let key = (kind.clone(), target.clone(), finger);
                    let mut body = body;
                    let is_precise = k == "drag" && p.precise.contains(&(target.clone(), finger));
                    if is_precise {
                        let start = self
                            .starts
                            .get(&(surface.clone(), target.clone(), finger))
                            .copied();
                        add_point(&mut body, start, now, meta);
                    }
                    if !p.waiting {
                        out.push(if is_precise {
                            Effect::Reply(encode(&m.control, &body))
                        } else {
                            e
                        });
                        p.waiting = true;
                        continue;
                    }
                    match p.held.iter_mut().find(|h| h.key == key) {
                        Some(h) => {
                            merge(&kind, &mut h.body, body);
                            h.merged += 1;
                        }
                        None => p.held.push(Held {
                            control: m.control.clone(),
                            body,
                            key,
                            merged: 1,
                        }),
                    }
                }
                _ => {
                    flush(&surface, p, &mut out);
                    out.push(e);
                    p.waiting = true;
                }
            }
        }
        out
    }
}

/// Sends what `p` holds, in the order it first came.
fn flush(surface: &str, p: &mut Paced, out: &mut Vec<Effect>) {
    if p.held.is_empty() {
        return;
    }
    let t0 = trace::now();
    let (n, mut merged) = (p.held.len(), 0u64);
    for h in p.held.drain(..) {
        merged += u64::from(h.merged);
        out.push(Effect::Reply(encode(&h.control, &h.body)));
    }
    trace::span(
        "blitz.pace.flush",
        t0,
        &[
            ("s", Arg::S(surface)),
            ("events", Arg::U(n as u64)),
            ("merged", Arg::U(merged)),
        ],
    );
}

/// A precise drag's step into its body: `pts` with its x and y and the
/// milliseconds since `start`, by the device's times where both have one,
/// and `pr` with a pen's pressure.
fn add_point(body: &mut Value, start: Option<Start>, now: Instant, meta: Meta) {
    let (Some(x), Some(y)) = (
        body.get("x").and_then(Value::as_i64),
        body.get("y").and_then(Value::as_i64),
    ) else {
        return;
    };
    let t = match (start, meta.time) {
        (
            Some(Start {
                device: Some(d0), ..
            }),
            Some(d),
        ) => i64::from(d.wrapping_sub(d0)),
        (Some(s), _) => now.duration_since(s.at).as_millis() as i64,
        (None, _) => 0,
    };
    body["pts"] = json!([[x, y, t]]);
    if let Some(p) = meta.pressure {
        body["pr"] = json!([p]);
    }
}

/// `next` merged into `held`: a precise drag's steps add up, a wheel's
/// moves sum, and of everything else the last one stands.
fn merge(kind: &str, held: &mut Value, next: Value) {
    match kind {
        "drag" => {
            let mut pts = held
                .get_mut("pts")
                .map(Value::take)
                .and_then(|v| v.as_array().cloned());
            if let (Some(pts), Some(more)) = (&mut pts, next.get("pts").and_then(Value::as_array)) {
                pts.extend(more.iter().cloned());
            }
            // Pressures go with the steps only while every step has one.
            let mut pr = held
                .get_mut("pr")
                .map(Value::take)
                .and_then(|v| v.as_array().cloned());
            match (&mut pr, next.get("pr").and_then(Value::as_array)) {
                (Some(pr), Some(more)) => pr.extend(more.iter().cloned()),
                _ => pr = None,
            }
            *held = next;
            if let Some(pts) = pts {
                held["pts"] = Value::Array(pts);
            }
            match pr {
                Some(pr) => held["pr"] = Value::Array(pr),
                None => {
                    if let Some(m) = held.as_object_mut() {
                        m.remove("pr");
                    }
                }
            }
        }
        "wheel" => {
            let sum = |k: &str| {
                held.get(k).and_then(Value::as_f64).unwrap_or(0.0)
                    + next.get(k).and_then(Value::as_f64).unwrap_or(0.0)
            };
            let (dx, dy) = (sum("dx"), sum("dy"));
            *held = next;
            held["dx"] = json!(dx);
            held["dy"] = json!(dy);
        }
        _ => *held = next,
    }
}

fn encode(control: &Control, body: &Value) -> Vec<u8> {
    let payload = if body.is_null() {
        Vec::new()
    } else {
        rmp_serde::to_vec_named(body).unwrap_or_default()
    };
    hotty::encode_plain(control, &payload).into_bytes()
}
