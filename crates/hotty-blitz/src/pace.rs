//! Paced events (V11-01, provisional): on a surface placed with `P=1`, the
//! program sets the rate of its frequent events by answering. After a round
//! of events goes out, the next drag, wheel, gesture, hover, caret, view,
//! fit and input are held, and merged, until the program sends the surface
//! anything (`a=ready` when nothing changed). One answer releases all of
//! them. Every other event, of any surface or none, sends what is held
//! first, then itself, so a merged event never jumps one.
//!
//! Drags merge per element and finger: coalesced, the last step; precise
//! (`path` beside `drag` in the element's `data-on`), every step since the
//! last sent, `pts: [[x, y, t], …]` with `t` the milliseconds since the
//! drag's `dragstart`. A `dragend` carries the steps since the last sent.
//!
//! On a far link one round in flight bounds the input rate by the round
//! trip, so a surface keeps up to a window of rounds in flight ([`Window`]):
//! the shortest answer latency over the pace the program answers at, at
//! most one round a frame. Locally, or for a program slower than its link,
//! that is one.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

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

pub struct Pacer {
    surfaces: HashMap<String, Paced>,
    /// When each drag started, by surface, element and finger: a precise
    /// step's `t` counts from it.
    starts: HashMap<(String, String, i64), Start>,
    decoder: Decoder,
    /// What answers released, to go out first at the next [`Pacer::pace`],
    /// past the holding it was released from.
    released: Vec<Effect>,
    /// How long a frame of the display shows: a surface sends at most one
    /// round a frame while another is in flight.
    frame: Duration,
}

impl Default for Pacer {
    fn default() -> Self {
        Pacer {
            surfaces: HashMap::new(),
            starts: HashMap::new(),
            decoder: Decoder::default(),
            released: Vec::new(),
            frame: crate::surface::DEFAULT_FRAME,
        }
    }
}

#[derive(Default)]
struct Paced {
    /// The rounds out that the program hasn't answered.
    win: Window,
    held: Vec<Held>,
    /// Since when the oldest held event waits.
    since: Option<Instant>,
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

    /// What answers released, up to the first effect that is not a reply.
    pub fn take_replies(&mut self) -> Vec<Effect> {
        let n = self
            .released
            .iter()
            .take_while(|e| matches!(e, Effect::Reply(_)))
            .count();
        self.released.drain(..n).collect()
    }

    /// How long a frame of the display shows.
    pub fn set_frame(&mut self, frame: Duration) {
        self.frame = frame;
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
            let now = Instant::now();
            if let Some(w) = p.win.answer(now, self.frame) {
                trace::instant(
                    "blitz.pace.window",
                    &[
                        ("s", Arg::S(surface)),
                        ("w", Arg::U(u64::from(w))),
                        ("base_us", Arg::U(p.win.base_us())),
                        ("gap_us", Arg::U(p.win.gap_us())),
                    ],
                );
            }
            if !p.held.is_empty() && p.win.room(now, self.frame) {
                flush(surface, p, out);
                p.win.send(now, self.frame);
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
        // What waited out a frame goes now, before anything newer.
        let now = Instant::now();
        for (surface, p) in &mut self.surfaces {
            if !p.held.is_empty() && p.win.room(now, self.frame) {
                flush(surface, p, &mut out);
                p.win.send(now, self.frame);
            }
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
            if m.action() != "ev" {
                out.push(e);
                continue;
            }
            let kind = m.get("e").unwrap_or_default().to_string();
            if !self.surfaces.contains_key(&surface) {
                // An event of no paced surface (a command from a key, one
                // on another surface) goes after what every paced surface
                // holds, so that order is kept across them too.
                if !HELD.contains(&kind.as_str()) {
                    for (name, p) in &mut self.surfaces {
                        if !p.held.is_empty() {
                            flush(name, p, &mut out);
                            p.win.send(now, self.frame);
                        }
                    }
                }
                out.push(e);
                continue;
            }
            let target = m.get("t").unwrap_or_default().to_string();
            let body: Value = if m.payload.is_empty() {
                Value::Null
            } else {
                rmp_serde::from_slice(&m.payload).unwrap_or(Value::Null)
            };
            let finger = body.get("finger").and_then(Value::as_i64).unwrap_or(-1);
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
                    p.win.send(now, self.frame);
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
                    p.win.send(now, self.frame);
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
                    if p.held.is_empty() && p.win.room(now, self.frame) {
                        out.push(if is_precise {
                            Effect::Reply(encode(&m.control, &body))
                        } else {
                            e
                        });
                        p.win.send(now, self.frame);
                        continue;
                    }
                    match p.held.iter_mut().find(|h| h.key == key) {
                        Some(h) => {
                            merge(&kind, &mut h.body, body);
                            h.merged += 1;
                        }
                        None => {
                            p.since.get_or_insert(now);
                            p.held.push(Held {
                                control: m.control.clone(),
                                body,
                                key,
                                merged: 1,
                            });
                        }
                    }
                }
                _ => {
                    flush(&surface, p, &mut out);
                    out.push(e);
                    p.win.send(now, self.frame);
                }
            }
        }
        out
    }
}

/// The rounds a surface has in flight, and how many it may have.
///
/// The window is the answer latency lately over the program's pace, or a
/// frame if that is longer: a far link holds that many rounds, and more
/// would only queue in the program. The pace is measured from rounds out
/// together: an answer more than a frame later than the usual shortest
/// latency waited in the program, so the gap since the answer before is
/// its pace (the median of the latest). While no answer waited lately,
/// the program keeps up, and the window is the latency over a frame (two
/// at least, so a round that waits shows), or one if the latency is under
/// a frame. It grows by one on an answer to a round that went while the
/// window was full, and only then, and shrinks at once.
///
/// Answers are counted in order, one a round, but a program may read
/// several rounds at once and answer them once. So what goes within a
/// frame of the last round is part of it, and a round out longer than
/// any answer could take ([`Window::expired`]) counts as answered. An
/// answer then paired with a later round looks quick, so the latency is
/// the shortest but the quickest few.
#[derive(Default)]
pub struct Window {
    /// The rounds in flight, oldest first: when each went, and whether
    /// the window was full with it.
    sent: VecDeque<(Instant, bool)>,
    /// The rounds that may be in flight (0 counts as 1).
    w: u32,
    /// The latest answer latencies.
    latencies: VecDeque<Duration>,
    /// The program's latest paces, and their median with when the last
    /// was measured.
    paces: VecDeque<Duration>,
    gap: Option<(Duration, Instant)>,
    /// When the last answer came, and its latency.
    last_answer: Option<(Instant, Duration)>,
}

/// How many latencies the latency is taken over, and how many of the
/// quickest it leaves out once it has them all.
const LATENCIES: usize = 32;
const QUICKEST_LEFT_OUT: usize = 3;
/// How many paces the median is taken over, and how many it needs: one
/// slow read is not the program's pace.
const PACES: usize = 8;
const PACES_TRUSTED: usize = 3;
/// The most rounds in flight.
const WINDOW_MAX: u32 = 16;
/// A gap older than this is measured again.
const GAP_STALE: Duration = Duration::from_secs(5);

impl Window {
    /// Whether a round may go at `now`: fewer than the window are in
    /// flight, and while one is, a frame passed since the last went.
    pub fn room(&mut self, now: Instant, frame: Duration) -> bool {
        self.expire(now, frame);
        match self.sent.back() {
            None => true,
            Some(&(last, _)) => {
                self.sent.len() < self.w.max(1) as usize
                    && now.duration_since(last) >= self.gate(frame)
            }
        }
    }

    /// How far apart rounds go while one is out: a frame, or the round
    /// trip when it is shorter, so a near program that answers in less
    /// than a frame isn't held for one. Never under a quarter frame: what
    /// comes at once is one round.
    fn gate(&self, frame: Duration) -> Duration {
        if self.latencies.is_empty() {
            frame
        } else {
            frame.min(self.base()).max(frame / 4)
        }
    }

    /// A round went at `now`, unless it is part of the last.
    pub fn send(&mut self, now: Instant, frame: Duration) {
        if self
            .sent
            .back()
            .is_none_or(|&(last, _)| now.duration_since(last) >= self.gate(frame))
        {
            let full = self.sent.len() + 1 >= self.w.max(1) as usize;
            self.sent.push_back((now, full));
        }
    }

    /// How long a round can be out before its answer must have come: twice
    /// the latency, a queue of a full window at the program's pace, and a
    /// frame. None before the first answer.
    fn expired(&self, frame: Duration) -> Option<Duration> {
        if self.latencies.is_empty() {
            return None;
        }
        let pace = self.gap.map_or(frame, |(g, _)| g.max(frame));
        Some(self.base() * 2 + pace * (self.w.max(1) + 1) + frame)
    }

    /// Rounds out past [`Window::expired`] were answered together with
    /// an earlier one.
    fn expire(&mut self, now: Instant, frame: Duration) {
        let Some(limit) = self.expired(frame) else {
            return;
        };
        while self
            .sent
            .front()
            .is_some_and(|&(at, _)| now.duration_since(at) > limit)
        {
            self.sent.pop_front();
        }
    }

    /// An answer at `now`. Returns the window when it changed.
    pub fn answer(&mut self, now: Instant, frame: Duration) -> Option<u32> {
        self.expire(now, frame);
        let (at, full) = self.sent.pop_front()?;
        let latency = now.duration_since(at);
        self.latencies.push_back(latency);
        if self.latencies.len() > LATENCIES {
            self.latencies.pop_front();
        }
        // Each round that went out before the last answer came says how the
        // program keeps up. One that came back later than that one by more
        // than a frame, and later than the link takes, waited in the program
        // behind it: the time between the two answers is the program's. One
        // that didn't wait shows the program kept up. The median says which
        // most rounds did, so a late answer on a jittery link, or one slow
        // read, does not set the pace.
        if let Some((prev, prev_latency)) = self.last_answer.filter(|&(prev, _)| at < prev) {
            let waited = latency > prev_latency + frame && latency > self.base() + frame;
            let pace = if waited {
                now.duration_since(prev).max(frame)
            } else {
                frame
            };
            self.paces.push_back(pace);
            if self.paces.len() > PACES {
                self.paces.pop_front();
            }
            if self.paces.len() >= PACES_TRUSTED {
                let mut sorted: Vec<Duration> = self.paces.iter().copied().collect();
                sorted.sort();
                self.gap = Some((sorted[sorted.len() / 2], now));
            }
        }
        self.last_answer = Some((now, latency));
        let target = self.target(now, frame);
        let w = if full {
            target.min(self.w.max(1) + 1)
        } else {
            target.min(self.w.max(1))
        };
        (w != self.w).then(|| {
            self.w = w;
            w
        })
    }

    fn base(&self) -> Duration {
        let mut sorted: Vec<Duration> = self.latencies.iter().copied().collect();
        sorted.sort();
        let skip = if sorted.len() >= LATENCIES {
            QUICKEST_LEFT_OUT
        } else {
            0
        };
        sorted.get(skip).copied().unwrap_or_default()
    }

    fn target(&self, now: Instant, frame: Duration) -> u32 {
        let base = self.base();
        let over = |d: Duration| (base.as_secs_f64() / d.as_secs_f64()).round() as u32;
        match self.gap {
            // A program that keeps up has a round waiting while it renders
            // the last, as it would unpaced: it never waits for the host.
            Some((gap, at)) if now.duration_since(at) < GAP_STALE && !gap.is_zero() => {
                let least = if gap <= frame { 2 } else { 1 };
                over(gap).clamp(least, WINDOW_MAX)
            }
            _ => over(frame).clamp(2, WINDOW_MAX),
        }
    }

    fn base_us(&self) -> u64 {
        self.base().as_micros() as u64
    }

    fn gap_us(&self) -> u64 {
        self.gap.map_or(0, |(g, _)| g.as_micros() as u64)
    }
}

/// Sends what `p` holds, in the order it first came.
fn flush(surface: &str, p: &mut Paced, out: &mut Vec<Effect>) {
    if p.held.is_empty() {
        return;
    }
    let t0 = trace::now();
    let (n, mut merged) = (p.held.len(), 0u64);
    let hold = p
        .since
        .take()
        .map_or(0, |at| at.elapsed().as_micros() as u64);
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
            ("hold_us", Arg::U(hold)),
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

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_micros(16_667);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The window after `run`, rounds sent whenever there is room, at
    /// most one a frame, to a program `oneway` away that reads every round
    /// arrived, handles them in `service`, and answers once.
    fn settle(oneway: Duration, service: Duration, run: Duration) -> (u32, Duration) {
        settle_with(oneway, run, |_| service, |_| Duration::ZERO)
    }

    /// As [`settle`], with each read's service time given by how long into
    /// the run it starts.
    fn settle_with(
        oneway: Duration,
        run: Duration,
        service: impl Fn(Duration) -> Duration,
        jitter: impl Fn(u64) -> Duration,
    ) -> (u32, Duration) {
        let mut reads = 0u64;
        let t0 = Instant::now();
        let mut w = Window::default();
        let mut arriving: VecDeque<Instant> = VecDeque::new();
        let mut answers: VecDeque<Instant> = VecDeque::new();
        let mut busy_until = t0;
        let mut worst = Duration::ZERO;
        let mut now = t0;
        while now < t0 + run {
            while answers.front().is_some_and(|&a| a <= now) {
                answers.pop_front();
                w.answer(now, FRAME);
            }
            if now >= busy_until && arriving.front().is_some_and(|&a| a <= now) {
                // Everything arrived is read at once; the oldest waited
                // longest.
                let first = arriving.pop_front().unwrap();
                worst = worst.max(now - first);
                while arriving.front().is_some_and(|&a| a <= now) {
                    arriving.pop_front();
                }
                busy_until = now + service(now - t0);
                reads += 1;
                // The link keeps order: a late answer holds those behind it.
                let back = busy_until + oneway + jitter(reads);
                let back = answers.back().map_or(back, |&last| back.max(last));
                answers.push_back(back);
            }
            if w.room(now, FRAME) {
                w.send(now, FRAME);
                arriving.push_back(now + oneway);
            }
            now += ms(1);
        }
        (w.w.max(1), worst)
    }

    #[test]
    fn one_slow_read_does_not_hold_a_far_window_shut() {
        // A far program that keeps up stalls once, 120 ms on one read: the
        // window gets back what the link holds.
        let (w, _) = settle_with(
            ms(80),
            ms(2000),
            |at| {
                if (ms(300)..ms(310)).contains(&at) {
                    ms(120)
                } else {
                    ms(4)
                }
            },
            |_| Duration::ZERO,
        );
        assert!((9..=11).contains(&w), "{w}");
    }

    #[test]
    fn a_jittery_far_link_is_not_the_programs_pace() {
        // 80 ms away, up to 20 ms late each way back, a program that keeps
        // up: answers are spread by the link, not by the program.
        let (w, _) = settle_with(
            ms(80),
            ms(5000),
            |_| ms(4),
            |k| ms(k.wrapping_mul(2_654_435_761) % 21),
        );
        assert!(w >= 8, "{w}");
    }

    #[test]
    fn a_near_program_is_not_held_a_frame() {
        // Answers in 4 ms: with one round out, the next goes once the
        // round trip has passed, not a frame.
        let t0 = Instant::now();
        let mut w = Window::default();
        for k in 0..40u64 {
            let at = t0 + ms(4 * k);
            w.send(at, FRAME);
            w.answer(at + ms(4), FRAME);
        }
        let at = t0 + ms(200);
        w.send(at, FRAME);
        assert!(w.room(at + ms(5), FRAME));
    }

    /// A command from a key names no surface: what a paced surface holds
    /// goes before it.
    #[test]
    fn an_event_of_no_paced_surface_goes_after_what_is_held() {
        let ev = |pairs: &[(&str, &str)], body: Value| {
            let control: Control = pairs.iter().copied().collect();
            Effect::Reply(encode(&control, &body))
        };
        let kinds = |fx: &[Effect]| -> Vec<String> {
            let mut d = Decoder::default();
            fx.iter()
                .filter_map(|e| match e {
                    Effect::Reply(b) => match d.feed(b) {
                        Fed::Complete(m) => Some(m.get("e").unwrap_or_default().to_string()),
                        _ => None,
                    },
                    _ => None,
                })
                .collect()
        };
        let mut p = Pacer::default();
        p.command(&Message::new(
            [("a", "place"), ("s", "x"), ("P", "1")]
                .into_iter()
                .collect(),
            Vec::new(),
        ));
        let never = |_: &str, _: &str| false;
        let drag = |x: i64| {
            ev(
                &[("a", "ev"), ("s", "x"), ("e", "drag"), ("t", "c")],
                json!({"c": 0, "r": 0, "x": x, "y": 0}),
            )
        };
        assert_eq!(kinds(&p.pace(vec![drag(1)], &never, None)), ["drag"]);
        assert!(p.pace(vec![drag(2)], &never, None).is_empty());
        let out = p.pace(
            vec![ev(
                &[("a", "ev"), ("e", "command")],
                json!({"name": "undo"}),
            )],
            &never,
            None,
        );
        assert_eq!(kinds(&out), ["drag", "command"]);
    }

    #[test]
    fn what_goes_in_one_frame_is_one_round() {
        let t0 = Instant::now();
        let mut w = Window::default();
        for i in 0..4 {
            w.send(t0 + ms(i), FRAME);
        }
        w.answer(t0 + ms(11), FRAME);
        assert!(w.room(t0 + ms(12), FRAME));
    }

    #[test]
    fn rounds_answered_together_do_not_hold_the_window() {
        let t0 = Instant::now();
        let mut w = Window::default();
        w.send(t0, FRAME);
        w.answer(t0 + ms(11), FRAME);
        // Two rounds a frame apart, read and answered once.
        w.send(t0 + ms(20), FRAME);
        w.send(t0 + ms(40), FRAME);
        w.answer(t0 + ms(52), FRAME);
        // The window of two is full again; the round answered with the
        // other one expires rather than hold it.
        w.send(t0 + ms(60), FRAME);
        assert!(!w.room(t0 + ms(70), FRAME));
        assert!(w.room(t0 + ms(150), FRAME));
    }

    #[test]
    fn sparse_rounds_do_not_grow_the_window() {
        // A far program sent a round every 200 ms, as keys and clicks are:
        // the window never fills, so it doesn't grow past the first two.
        let t0 = Instant::now();
        let mut w = Window::default();
        for k in 0..40u64 {
            let at = t0 + ms(200 * k);
            if w.room(at, FRAME) {
                w.send(at, FRAME);
            }
            w.answer(at + ms(163), FRAME);
        }
        assert!(w.w <= 2, "{}", w.w);
    }

    #[test]
    fn a_near_program_that_keeps_up_has_a_round_waiting() {
        assert_eq!(settle(ms(1), ms(3), ms(3000)).0, 2);
    }

    #[test]
    fn a_near_slow_program_has_one_round_out() {
        assert_eq!(settle(ms(1), ms(50), ms(3000)).0, 1);
    }

    #[test]
    fn a_slower_program_than_its_link_queues_at_most_a_round() {
        // 20 ms away and 60 ms a round: rounds must not wait in it.
        let (w, worst) = settle(ms(20), ms(60), ms(5000));
        assert!(w <= 2, "{w}");
        assert!(worst < ms(60 * 2 + 17), "{worst:?}");
    }

    #[test]
    fn a_far_program_that_keeps_up_fills_the_link_a_round_a_frame() {
        let (w, _) = settle(ms(80), ms(3), ms(5000));
        assert!((9..=11).contains(&w), "{w}");
    }

    #[test]
    fn a_far_slow_program_gets_what_the_link_holds_at_its_pace() {
        // A program that reads every round arrived takes a round more
        // than the link holds into its next read: the wait is what counts.
        let (w, worst) = settle(ms(80), ms(50), ms(5000));
        assert!((3..=8).contains(&w), "{w} {worst:?}");
        assert!(worst < ms(50 * 2 + 17), "{worst:?}");
    }
}
