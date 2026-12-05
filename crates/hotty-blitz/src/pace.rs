//! Pacing (SPEC §9.10): a surface placed with `pace=1`, and the terminal's
//! stream while the screen's `a=edit` asked for `pace=1`, has its frequent
//! events paced by the program's answers.
//!
//! Every event the host sends is counted, under its surface or, with none,
//! under the terminal's stream, from the `a=doc` that creates the surface
//! and from each reply to a query. A command's `ack` says how many of them
//! the program is done with, and answers every round whose events it
//! covers. While a paced surface has as many rounds out as its window
//! allows, or sent its last less than its gate ago, its held kinds wait
//! here, and a new one merges into the newest held for its surface and
//! finger where the two are alike. Every other event, and anything else
//! written to the program's input, sends what is held first, for every
//! paced surface and the stream, in the order held.
//!
//! How many rounds a surface keeps out is [`Window`]'s estimate (HOST.md
//! §6).

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use hotty::host::{Output, Splitter};
use hotty::{Event, Message};

use crate::Effect;
use crate::feedback::{Sent, Went};
use crate::trace::{self, Arg};

/// The kinds a paced surface holds while its window is full (SPEC §9.10).
const HELD: [&str; 10] = [
    "drag",
    "move",
    "wheel",
    "gesture",
    "hover",
    "caret",
    "view",
    "fit",
    "input",
    hotty::kind::AIM,
];

/// The terminal's stream among the counts: no surface name is empty.
const STREAM: &str = "";

pub struct Pacer {
    /// The version the session speaks, which a held event is written in.
    version: &'static str,
    /// Each surface's count, and the stream's, paced or not.
    counts: HashMap<String, Count>,
    /// What paced surfaces and the stream hold, in the order held.
    held: Vec<Held>,
    /// What answers and settings released, to go out first at the next
    /// [`Pacer::pace`], or at once through the inlet ([`Pacer::take_replies`]).
    released: Vec<Effect>,
    /// How long a frame of the display shows: the gate's measure.
    frame: Duration,
    /// The test interface's window of one round (SPEC §16).
    one: bool,
    /// What each screen's `a=edit` took and whether it paces repeats, the
    /// main screen's then the alternate one's (SPEC §10.6), and which
    /// screen is in use.
    edit: [(Vec<String>, bool); 2],
    alt: bool,
    /// The paced surfaces' events the hold and ink follow (SPEC §9.11),
    /// gone to the program since [`Pacer::take_sent`].
    went: Vec<Sent>,
}

impl Default for Pacer {
    fn default() -> Self {
        Pacer {
            version: hotty::VERSION,
            counts: HashMap::new(),
            held: Vec::new(),
            released: Vec::new(),
            frame: crate::surface::DEFAULT_FRAME,
            one: false,
            edit: Default::default(),
            alt: false,
            went: Vec::new(),
        }
    }
}

/// The events sent to one surface, or to the stream, since its count
/// started, and what the program answered of them.
#[derive(Default)]
struct Count {
    sent: u64,
    /// The last `ack` heard, at most `sent`.
    heard: u64,
    /// The rounds out and the window, while paced.
    paced: Option<Window>,
    /// The `t` of the `hover` the program last heard; none after an out.
    hover: Option<String>,
}

struct Held {
    key: String,
    finger: Option<u32>,
    event: Event,
    /// How many events it stands for.
    merged: u32,
    since: Instant,
}

/// What an effect's bytes are to the program.
enum Read {
    /// One event.
    Event(Message),
    /// Replies, events among them or not: none of it is held.
    Replies(Vec<Message>),
    /// Bytes for its input that are not hotty's: a key's, a paste, a mouse
    /// report.
    Input(Vec<Message>),
}

fn read(bytes: &[u8]) -> Read {
    if !bytes.starts_with(b"\x1b]7279;") {
        return Read::Input(Vec::new());
    }
    let mut msgs = Vec::new();
    let mut raw = false;
    Splitter::new().feed(bytes, &mut |o| match o {
        Output::Command(m) => msgs.push(m),
        Output::Invalid(_) => {}
        _ => raw = true,
    });
    if raw {
        Read::Input(msgs)
    } else if msgs.len() == 1 && msgs[0].action() == "ev" {
        Read::Event(msgs.pop().expect("one"))
    } else {
        Read::Replies(msgs)
    }
}

/// Whether `m` is a reply to a query (SPEC §4).
fn answers_query(m: &Message) -> bool {
    matches!(m.action(), "ok" | "err") && m.get("re") == Some("q")
}

fn encode(event: &Event, version: &str) -> Vec<u8> {
    let mut e = event.clone();
    // Written from its fields, which merging changed, not as it came.
    e.message = Message::default();
    hotty::host::encode_event_in(&e, version).into_bytes()
}

impl Pacer {
    /// Whether surface `s` is paced.
    pub fn paced(&self, s: &str) -> bool {
        self.counts.get(s).is_some_and(|c| c.paced.is_some())
    }

    /// Whether the host counts surface `s`: it exists.
    pub fn knows(&self, s: &str) -> bool {
        self.counts.contains_key(s)
    }

    /// When what a paced surface or the stream holds may go without an
    /// answer: its window has room once the gate since its last round has
    /// passed. None while every one waits for an answer, or none holds.
    pub fn due_at(&self) -> Option<Instant> {
        self.held
            .iter()
            .filter_map(|h| {
                self.counts
                    .get(&h.key)?
                    .paced
                    .as_ref()?
                    .opens_at(self.frame)
            })
            .min()
    }

    /// Effects already paced, to go out first at the next [`Pacer::pace`].
    pub fn pass(&mut self, effects: Vec<Effect>) {
        self.released.extend(effects);
    }

    /// What went whose rounds the hold and ink follow, in the order sent.
    pub(crate) fn take_sent(&mut self) -> Vec<Sent> {
        std::mem::take(&mut self.went)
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

    /// The test interface's window of one round (SPEC §16): what a paced
    /// surface holds does not depend on the estimate.
    pub fn set_window_one(&mut self, one: bool) {
        self.one = one;
        for c in self.counts.values_mut() {
            if let Some(w) = &mut c.paced {
                w.one = one;
            }
        }
    }

    /// The session's version, as a query answered it.
    pub fn set_session(&mut self, version: &'static str) {
        self.version = version;
    }

    /// Everything starts again: a full reset, or the program's session
    /// ended. What was held is dropped with its surfaces.
    pub fn reset(&mut self) {
        *self = Pacer {
            frame: self.frame,
            one: self.one,
            alt: self.alt,
            ..Pacer::default()
        };
    }

    /// Surface `s` was created: its count starts at 0, with nothing out.
    pub fn created(&mut self, s: &str) {
        self.held.retain(|h| h.key != s);
        self.counts.insert(s.to_string(), Count::default());
    }

    /// Surface `s` is gone, and what it held with it.
    pub fn gone(&mut self, s: &str) {
        self.held.retain(|h| h.key != s);
        self.counts.remove(s);
    }

    /// A placement's `pace` (SPEC §5.2): on, the surface's held kinds wait
    /// for answers; off, what it holds goes at once, as a round that needs
    /// no answer, and nothing is held after.
    pub fn set_paced(&mut self, s: &str, on: bool) {
        let Some(c) = self.counts.get_mut(s) else {
            return;
        };
        match (on, c.paced.is_some()) {
            (true, false) => {
                c.paced = Some(Window {
                    one: self.one,
                    ..Window::default()
                })
            }
            (false, true) => {
                c.paced = None;
                self.release_where(|k| k == s);
            }
            _ => {}
        }
    }

    /// An `a=edit` on the screen in use (SPEC §10.6): what it takes, and
    /// whether a held key's repeats are paced. One that changes `take` or
    /// turns `pace` off sends the held command.
    pub fn set_edit(&mut self, take: Vec<String>, pace: bool) {
        let screen = usize::from(self.alt);
        let (old, was) = &self.edit[screen];
        if *old != take || (*was && !pace) {
            self.release_where(|k| k == STREAM);
        }
        self.edit[screen] = (take, pace);
        self.sync_stream();
    }

    /// The screen in use: a switch sends the held command. Leaving the
    /// alternate screen drops what its `a=edit` asked for.
    pub fn set_screen(&mut self, alt: bool) {
        if alt == self.alt {
            return;
        }
        self.release_where(|k| k == STREAM);
        if self.alt {
            self.edit[1] = Default::default();
        }
        self.alt = alt;
        self.sync_stream();
    }

    /// The stream is paced while the screen in use asked for it.
    fn sync_stream(&mut self) {
        let on = self.edit[usize::from(self.alt)].1;
        let one = self.one;
        let c = self.counts.entry(STREAM.to_string()).or_default();
        match (on, c.paced.is_some()) {
            (true, false) => {
                c.paced = Some(Window {
                    one,
                    ..Window::default()
                })
            }
            (false, true) => c.paced = None,
            _ => {}
        }
    }

    /// A command from the program, whole: its `ack` answers its surface,
    /// or the stream, which releases what that held once its window has
    /// room. A malformed `ack` answers nothing; the host refuses the
    /// command (`EINVAL`).
    pub fn answer(&mut self, cmd: &Message) {
        let Ok(Some(a)) = hotty::host::answer_of(cmd) else {
            return;
        };
        let key = a.surface.unwrap_or_default();
        let now = Instant::now();
        let frame = self.frame;
        let Some(c) = self.counts.get_mut(&key) else {
            return;
        };
        let Some(w) = &mut c.paced else {
            return;
        };
        // Past what was sent, it is all of it.
        let ack = a.ack.min(c.sent);
        if ack <= c.heard {
            return;
        }
        c.heard = ack;
        let (rounds, changed) = w.answer(now, frame, ack);
        if let Some(n) = changed {
            trace::instant(
                "blitz.pace.window",
                &[
                    ("s", Arg::S(&key)),
                    ("w", Arg::U(u64::from(n))),
                    ("base_us", Arg::U(w.base_us())),
                    ("gap_us", Arg::U(w.gap_us())),
                ],
            );
        }
        trace::instant(
            "blitz.pace.answer",
            &[
                ("s", Arg::S(&key)),
                ("ack", Arg::U(ack)),
                ("rounds", Arg::U(rounds as u64)),
            ],
        );
        if rounds > 0 && w.room(now, frame) && self.held.iter().any(|h| h.key == key) {
            let mut out = std::mem::take(&mut self.released);
            self.flush(now, &mut out, |k| k == key, true);
            self.released = out;
        }
    }

    /// Everything held, at once: before the embedder writes to the
    /// program's input itself (a key's bytes, a paste, a mouse report).
    pub fn flush_all(&mut self) -> Vec<Effect> {
        let now = Instant::now();
        let mut out = std::mem::take(&mut self.released);
        self.flush(now, &mut out, |_| true, true);
        out
    }

    /// The effects the host made, paced: each event counted, a paced
    /// surface's held kinds held while its window is full, and everything
    /// else after what is held. The embedder passes every effect through
    /// here once on the way to the program.
    pub fn pace(&mut self, effects: Vec<Effect>) -> Vec<Effect> {
        self.pace_with(effects, false)
    }

    /// [`Pacer::pace`], where a `command` is a held key's repeat (SPEC
    /// §10.6): the stream's held kind while it is paced.
    pub fn pace_with(&mut self, effects: Vec<Effect>, repeat: bool) -> Vec<Effect> {
        let now = Instant::now();
        let mut out = std::mem::take(&mut self.released);
        // What waited out its gate goes now, before anything newer.
        self.due(now, &mut out);
        out.reserve(effects.len());
        for e in effects {
            let Effect::Reply(bytes) = &e else {
                out.push(e);
                continue;
            };
            match read(bytes) {
                Read::Event(m) => self.event(m, e, repeat, now, &mut out),
                Read::Replies(msgs) => {
                    // Order: what is held goes before a reply too, every
                    // surface's and the stream's; a reply to a query then
                    // starts the stream's count again.
                    self.flush(now, &mut out, |_| true, true);
                    self.sent(&msgs, now);
                    out.push(e);
                }
                Read::Input(msgs) => {
                    self.flush(now, &mut out, |_| true, true);
                    self.sent(&msgs, now);
                    out.push(e);
                }
            }
        }
        out
    }

    /// Counts what goes out among `msgs`, and starts the stream's count
    /// again at a reply to a query.
    fn sent(&mut self, msgs: &[Message], now: Instant) {
        for m in msgs {
            match m.action() {
                "ev" => {
                    let key = m.get("s").unwrap_or_default().to_string();
                    let event = (m.get("e") == Some("hover")).then(|| m.event()).flatten();
                    self.count(&key, event.as_ref(), now);
                }
                _ if answers_query(m) => {
                    let c = self.counts.entry(STREAM.to_string()).or_default();
                    c.sent = 0;
                    c.heard = 0;
                    if let Some(w) = &mut c.paced {
                        w.rounds.clear();
                    }
                }
                _ => {}
            }
        }
    }

    /// One event `m` of the host's, its bytes in `e`.
    fn event(&mut self, m: Message, e: Effect, repeat: bool, now: Instant, out: &mut Vec<Effect>) {
        let key = m.get("s").unwrap_or_default().to_string();
        let kind = m.get("e").unwrap_or_default();
        let paced = self.paced(&key);
        let held_kind = if key == STREAM {
            kind == "command" && repeat && paced
        } else {
            HELD.contains(&kind)
        };
        let typed = (paced && held_kind || kind == "hover")
            .then(|| m.event())
            .flatten();
        let out_of = typed
            .as_ref()
            .is_some_and(|t| t.hover.is_some_and(|h| h.out) || t.move_.is_some_and(|m| m.out));
        if paced
            && held_kind
            && !out_of
            && let Some(event) = typed.clone()
        {
            let room = self
                .counts
                .get_mut(&key)
                .and_then(|c| c.paced.as_mut())
                .is_some_and(|w| {
                    // An `aim` goes in the round of the move that changed
                    // it (SPEC §9.11).
                    w.room(now, self.frame) || kind == hotty::kind::AIM && w.went_at(now)
                });
            if !room || self.held.iter().any(|h| h.key == key) {
                self.hold(key, event, now);
                return;
            }
        } else if !held_kind || out_of {
            // Order: what is held goes first, every surface's and the
            // stream's, before anything not held, an out included.
            self.flush(now, out, |_| true, true);
        }
        out.push(e);
        self.count(&key, typed.as_ref(), now);
        if paced
            && let Some(went) = went_of(kind)
            && let Some(event) = typed.or_else(|| m.event())
        {
            self.note(&key, &event.target, went, event.finger, 1);
        }
    }

    /// An event of paced surface `key` went, the last counted.
    fn note(&mut self, key: &str, target: &str, went: Went, finger: Option<u32>, merged: u32) {
        let count = self.counts.get(key).map_or(0, |c| c.sent);
        self.went.push(Sent {
            surface: key.to_string(),
            target: target.to_string(),
            went,
            finger,
            count,
            merged,
        });
    }

    /// One event sent under `key`: counted, and a round of a paced one.
    fn count(&mut self, key: &str, event: Option<&Event>, now: Instant) {
        let frame = self.frame;
        let c = self.counts.entry(key.to_string()).or_default();
        c.sent += 1;
        if let Some(e) = event
            && let Some(h) = e.hover
        {
            c.hover = (!h.out).then(|| e.target.clone());
        }
        if let Some(w) = &mut c.paced {
            w.send(now, frame, c.sent);
        }
    }

    /// Holds `event` of `key`: merged into the newest held for its surface
    /// and finger where the two are alike, else after it.
    fn hold(&mut self, key: String, event: Event, now: Instant) {
        let newest = self
            .held
            .iter_mut()
            .rev()
            .find(|h| h.key == key && h.finger == event.finger);
        if let Some(h) = newest {
            if alike(&h.event, &event) {
                merge(&mut h.event, event);
                h.merged += 1;
                return;
            }
            // A caret merges into its field's input, as its `sel`.
            if event.kind == "caret" && h.event.kind == "input" && h.event.target == event.target {
                h.event.sel = event.sel;
                h.merged += 1;
                return;
            }
        }
        self.held.push(Held {
            key,
            finger: event.finger,
            event,
            merged: 1,
            since: now,
        });
    }

    /// Sends what is held of the keys whose gate has passed with room in
    /// their window.
    fn due(&mut self, now: Instant, out: &mut Vec<Effect>) {
        if self.held.is_empty() {
            return;
        }
        let frame = self.frame;
        let mut keys: Vec<String> = Vec::new();
        for h in &self.held {
            if !keys.contains(&h.key) {
                keys.push(h.key.clone());
            }
        }
        for key in keys {
            let room = self
                .counts
                .get_mut(&key)
                .and_then(|c| c.paced.as_mut())
                .is_some_and(|w| w.room(now, frame));
            if room {
                self.flush(now, out, |k| k == key, true);
            }
        }
    }

    /// Sends what is held of the keys `which` takes, in the order held, each
    /// key's as one round, which is out when `round` and the key is paced.
    fn flush(
        &mut self,
        now: Instant,
        out: &mut Vec<Effect>,
        which: impl Fn(&str) -> bool,
        round: bool,
    ) {
        if self.held.is_empty() {
            return;
        }
        let t0 = trace::now();
        let (go, keep): (Vec<Held>, Vec<Held>) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(|h| which(&h.key));
        self.held = keep;
        if go.is_empty() {
            return;
        }
        let mut keys: Vec<(String, u64, u64, u64)> = Vec::new();
        let frame = self.frame;
        for h in go {
            let c = self.counts.entry(h.key.clone()).or_default();
            let i = match keys.iter().position(|k| k.0 == h.key) {
                Some(i) => i,
                None => {
                    keys.push((h.key.clone(), 0, 0, h.since.elapsed().as_micros() as u64));
                    keys.len() - 1
                }
            };
            keys[i].2 += u64::from(h.merged);
            // A merged hover naming what the program last heard says
            // nothing new (SPEC §9.4).
            if let Some(hv) = h.event.hover
                && !hv.out
                && c.hover.as_deref() == Some(h.event.target.as_str())
            {
                continue;
            }
            out.push(Effect::Reply(encode(&h.event, self.version)));
            keys[i].1 += 1;
            c.sent += 1;
            if let Some(hv) = h.event.hover {
                c.hover = (!hv.out).then(|| h.event.target.clone());
            }
            if let Some(went) = went_of(&h.event.kind) {
                self.note(&h.key, &h.event.target, went, h.event.finger, h.merged);
            }
        }
        for (key, events, merged, hold) in keys {
            if round
                && events > 0
                && let Some(c) = self.counts.get_mut(&key)
                && let Some(w) = &mut c.paced
            {
                w.send(now, frame, c.sent);
            }
            trace::span(
                "blitz.pace.flush",
                t0,
                &[
                    ("s", Arg::S(&key)),
                    ("events", Arg::U(events)),
                    ("merged", Arg::U(merged)),
                    ("hold_us", Arg::U(hold)),
                ],
            );
        }
    }

    /// What `which` keys hold goes out at the next chance, as a round that
    /// needs no answer.
    fn release_where(&mut self, which: impl Fn(&str) -> bool) {
        let mut out = std::mem::take(&mut self.released);
        self.flush(Instant::now(), &mut out, which, false);
        self.released = out;
    }
}

fn went_of(kind: &str) -> Option<Went> {
    match kind {
        "drag" => Some(Went::Drag),
        "dragend" => Some(Went::DragEnd),
        "gestureend" => Some(Went::GestureEnd),
        "wheel" => Some(Went::Wheel),
        "coastcancel" => Some(Went::CoastCancel),
        "wheelend" => Some(Went::WheelEnd),
        _ => None,
    }
}

/// Whether `next` merges into `held` (SPEC §9.10): the same kind and
/// element (a hover's any element), the same keys held, a wheel's the same
/// `precise`, a command's the same name and key.
fn alike(held: &Event, next: &Event) -> bool {
    held.kind == next.kind
        && (held.kind == "hover" || held.target == next.target)
        && held.mods == next.mods
        && match (&held.wheel, &next.wheel) {
            (Some(a), Some(b)) => a.precise == b.precise,
            _ => true,
        }
        && match (&held.command, &next.command) {
            (Some(a), Some(b)) => a.name == b.name && a.key == b.key,
            _ => true,
        }
}

/// `next` merged into `held`: a precise drag's points add up, with their
/// pressures while every point has one, a wheel's moves sum, a command's
/// presses add up, and of everything else the last one stands.
fn merge(held: &mut Event, next: Event) {
    let old = std::mem::replace(held, next);
    if let (Some(a), Some(b)) = (old.drag, &mut held.drag) {
        let whole = |d: &hotty::Drag| d.pressure.len() == d.points.len();
        let pressure = if whole(&a) && whole(b) {
            [a.pressure, std::mem::take(&mut b.pressure)].concat()
        } else {
            Vec::new()
        };
        b.points = [a.points, std::mem::take(&mut b.points)].concat();
        b.pressure = if pressure.len() == b.points.len() {
            pressure
        } else {
            Vec::new()
        };
    }
    if let (Some(a), Some(b)) = (old.wheel, &mut held.wheel) {
        b.dx += a.dx;
        b.dy += a.dy;
    }
    if let (Some(a), Some(b)) = (old.command, &mut held.command) {
        b.times = a.times.max(1) + b.times.max(1);
    }
}

/// The rounds a paced surface has out, and how many it may have (HOST.md
/// §6).
///
/// The base is the 4th shortest latency of the last 32 answered rounds,
/// from when each went to the answer whose `ack` covers it. An answer's
/// round waited at the program when its latency passes the base by more
/// than half a frame. The pace is measured from answers: one whose round
/// waited, after one whose round waited too, gives the gap between the two
/// as a sample, the program busy across both; one to a round that went
/// while the window was full and did not wait gives 0, the program keeping
/// up. The pace is the median of the last 8 samples, once there are 3. The
/// window is the base over the larger of the pace
/// and a frame. On a link longer than a frame it is two at least while the
/// program keeps up, a round waiting while it renders the last; where the
/// base is under a frame it is one. It grows by one on an answer to a round
/// that went while the window was full, and shrinks at once. With a round out,
/// the next goes at most once a gate.
#[derive(Default)]
pub struct Window {
    /// The rounds out, oldest first.
    rounds: VecDeque<Round>,
    /// The rounds that may be out (0 counts as 1).
    w: u32,
    /// The latest answer latencies.
    latencies: VecDeque<Duration>,
    /// The program's latest paces, and their median with when the last
    /// was measured.
    paces: VecDeque<Duration>,
    gap: Option<(Duration, Instant)>,
    /// When the last answer came, and whether its round waited.
    last_answer: Option<Instant>,
    waited: bool,
    /// The test interface's window of one round.
    one: bool,
}

/// A round out: when it went, the count its last event made, and whether
/// the window was full with it.
struct Round {
    at: Instant,
    last: u64,
    full: bool,
}

/// How many latencies the base is taken over, and how many of the quickest
/// it leaves out once it has them all.
const LATENCIES: usize = 32;
const QUICKEST_LEFT_OUT: usize = 3;
/// How many paces the median is taken over, and how many it needs: one
/// slow read is not the program's pace.
const PACES: usize = 8;
const PACES_TRUSTED: usize = 3;
/// The most rounds out.
const WINDOW_MAX: u32 = 16;
/// A pace older than this is measured again.
const GAP_STALE: Duration = Duration::from_secs(5);

impl Window {
    fn limit(&self) -> usize {
        if self.one { 1 } else { self.w.max(1) as usize }
    }

    /// Whether a round may go at `now`: fewer than the window are out, and
    /// while one is, its gate has passed since the last went.
    pub fn room(&self, now: Instant, frame: Duration) -> bool {
        match self.rounds.back() {
            None => true,
            Some(r) => {
                self.rounds.len() < self.limit() && now.duration_since(r.at) >= self.gate(frame)
            }
        }
    }

    /// When a round may go with the window not full: the gate after the
    /// last; none while it is full.
    fn opens_at(&self, frame: Duration) -> Option<Instant> {
        match self.rounds.back() {
            None => Some(Instant::now()),
            Some(r) if self.rounds.len() < self.limit() => Some(r.at + self.gate(frame)),
            Some(_) => None,
        }
    }

    /// How far apart rounds go while one is out: a frame, or the base when
    /// it is shorter, so a near program that answers in less than a frame
    /// isn't held for one; never under a quarter frame.
    fn gate(&self, frame: Duration) -> Duration {
        if self.latencies.is_empty() {
            frame
        } else {
            frame.min(self.base()).max(frame / 4)
        }
    }

    /// Events went at `now`, the last of them making the count `last`:
    /// one round with what else went at that instant.
    /// Whether a round went at `now`.
    fn went_at(&self, now: Instant) -> bool {
        self.rounds.back().is_some_and(|r| r.at == now)
    }

    pub fn send(&mut self, now: Instant, _frame: Duration, last: u64) {
        if let Some(r) = self.rounds.back_mut()
            && r.at == now
        {
            r.last = last;
            return;
        }
        let full = self.rounds.len() + 1 >= self.limit();
        self.rounds.push_back(Round {
            at: now,
            last,
            full,
        });
    }

    /// An answer at `now` whose `ack` is `ack`: the rounds it covers are
    /// answered. Returns how many, and the window when it changed.
    pub fn answer(&mut self, now: Instant, frame: Duration, ack: u64) -> (usize, Option<u32>) {
        let mut answered = 0;
        let mut oldest = None;
        let mut full = false;
        while let Some(r) = self.rounds.front()
            && r.last <= ack
        {
            let r = self.rounds.pop_front().expect("front");
            oldest.get_or_insert(r.at);
            full |= r.full;
            answered += 1;
            self.latencies.push_back(now.duration_since(r.at));
            if self.latencies.len() > LATENCIES {
                self.latencies.pop_front();
            }
        }
        let Some(oldest) = oldest else {
            return (0, None);
        };
        // Between two answers whose rounds both waited, the program was
        // busy: their gap is its pace. A round that went while the window
        // was full and did not wait was read at once. Any other gap is the
        // host's own spacing.
        let waited = now.duration_since(oldest) > self.base() + frame / 2;
        let sample = match self.last_answer {
            Some(prev) if waited && self.waited => Some(now.duration_since(prev)),
            _ if full && !waited => Some(Duration::ZERO),
            _ => None,
        };
        self.waited = waited;
        if let Some(sample) = sample {
            self.paces.push_back(sample);
            if self.paces.len() > PACES {
                self.paces.pop_front();
            }
            if self.paces.len() >= PACES_TRUSTED {
                let mut sorted: Vec<Duration> = self.paces.iter().copied().collect();
                sorted.sort();
                self.gap = Some((sorted[sorted.len() / 2], now));
            }
        }
        self.last_answer = Some(now);
        let target = self.target(now, frame);
        let w = if full {
            target.min(self.w.max(1) + 1)
        } else {
            target.min(self.w.max(1))
        };
        let changed = (w != self.w).then(|| {
            self.w = w;
            w
        });
        (answered, changed)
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
        let over = |d: Duration| (base.as_secs_f64() / d.max(frame).as_secs_f64()).round() as u32;
        // On a link longer than a frame, a program that keeps up has a round
        // waiting while it renders the last, as it would unpaced. Where the
        // base is under a frame, one round out is answered within it.
        let far = base > frame;
        match self.gap {
            Some((gap, at)) if now.duration_since(at) < GAP_STALE => {
                let least = if far && gap <= frame { 2 } else { 1 };
                over(gap).clamp(least, WINDOW_MAX)
            }
            _ => over(frame).clamp(if far { 2 } else { 1 }, WINDOW_MAX),
        }
    }

    fn base_us(&self) -> u64 {
        self.base().as_micros() as u64
    }

    fn gap_us(&self) -> u64 {
        self.gap.map_or(0, |(g, _)| g.as_micros() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_micros(16_667);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The window over the last 2 s of `run` (its median: a window probes
    /// up and back), rounds sent whenever there is room, at most one a
    /// frame, to a program `oneway` away that reads every round arrived,
    /// handles them in `service`, and answers once; and the longest a round
    /// waited at the program.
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
        let mut count = 0u64;
        let t0 = Instant::now();
        let mut w = Window::default();
        // Each round as it arrives, with the count of its last event.
        let mut arriving: VecDeque<(Instant, u64)> = VecDeque::new();
        let mut answers: VecDeque<(Instant, u64)> = VecDeque::new();
        let mut busy_until = t0;
        let mut worst = Duration::ZERO;
        let mut now = t0;
        let mut windows = Vec::new();
        while now < t0 + run {
            while answers.front().is_some_and(|&(a, _)| a <= now) {
                let (_, ack) = answers.pop_front().unwrap();
                w.answer(now, FRAME, ack);
            }
            if now >= busy_until && arriving.front().is_some_and(|&(a, _)| a <= now) {
                // Everything arrived is read at once; the oldest waited
                // longest.
                let (first, mut ack) = arriving.pop_front().unwrap();
                worst = worst.max(now - first);
                while arriving.front().is_some_and(|&(a, _)| a <= now) {
                    ack = arriving.pop_front().unwrap().1;
                }
                busy_until = now + service(now - t0);
                reads += 1;
                // The link keeps order: a late answer holds those behind it.
                let back = busy_until + oneway + jitter(reads);
                let back = answers.back().map_or(back, |&(last, _)| back.max(last));
                answers.push_back((back, ack));
            }
            if w.room(now, FRAME) {
                count += 1;
                w.send(now, FRAME, count);
                arriving.push_back((now + oneway, count));
            }
            if now + ms(2000) >= t0 + run {
                windows.push(w.w.max(1));
            }
            now += ms(1);
        }
        windows.sort();
        (windows[windows.len() / 2], worst)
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

    /// The window after rounds sent one at a time, each answered `latency`
    /// later before the next goes: a base and no pace.
    fn window_at(latency: Duration) -> u32 {
        let t0 = Instant::now();
        let mut w = Window::default();
        for k in 0..40u64 {
            let at = t0 + ms(100 * k);
            w.send(at, FRAME, k + 1);
            w.answer(at + latency, FRAME, k + 1);
        }
        w.w
    }

    #[test]
    fn the_window_is_one_where_the_base_is_under_a_frame_and_two_past_it() {
        assert_eq!(window_at(ms(4)), 1);
        assert_eq!(window_at(ms(14)), 1);
        // The base over a frame rounds to one past a frame: two all the same.
        assert_eq!(window_at(ms(22)), 2);
    }

    /// Up to `max` ms late each way back, the same lateness for the same
    /// read.
    fn late(max: u64) -> impl Fn(u64) -> Duration {
        move |k| ms(k.wrapping_mul(2_654_435_761) % (max + 1))
    }

    #[test]
    fn a_link_jittering_past_two_frames_is_not_the_programs_pace() {
        // Answers that come late together with the ones behind them are
        // the link's, not the program's: the window still fills the link.
        let (w, _) = settle_with(ms(80), ms(8000), |_| ms(4), late(40));
        assert!((9..=11).contains(&w), "{w}");
        let (w, _) = settle_with(ms(20), ms(8000), |_| ms(4), late(40));
        assert_eq!(w, 3);
    }

    #[test]
    fn a_far_window_grows_back_once_the_program_keeps_up() {
        // 50 ms a read for 2 s, then 3 ms: answers that no longer wait
        // are the program keeping up, though they come as the host sent.
        let service = |at: Duration| if at < ms(2000) { ms(50) } else { ms(3) };
        let (w, _) = settle_with(ms(80), ms(5000), service, |_| Duration::ZERO);
        assert!((9..=11).contains(&w), "{w}");
        let (w, _) = settle_with(ms(80), ms(5000), service, late(20));
        assert!((9..=11).contains(&w), "{w}");
    }

    #[test]
    fn a_far_window_shrinks_once_the_program_slows() {
        let service = |at: Duration| if at < ms(2000) { ms(3) } else { ms(50) };
        let (w, worst) = settle_with(ms(80), ms(5000), service, |_| Duration::ZERO);
        assert!((3..=5).contains(&w), "{w}");
        assert!(worst < ms(50 * 2 + 17), "{worst:?}");
    }

    #[test]
    fn a_near_program_gets_its_next_round_at_its_answer() {
        let t0 = Instant::now();
        let mut w = Window::default();
        for k in 0..40u64 {
            let at = t0 + ms(4 * k);
            w.send(at, FRAME, k + 1);
            w.answer(at + ms(4), FRAME, k + 1);
        }
        let at = t0 + ms(200);
        w.send(at, FRAME, 41);
        assert!(!w.room(at + ms(1), FRAME));
        w.answer(at + ms(4), FRAME, 41);
        assert!(w.room(at + ms(4), FRAME));
    }

    #[test]
    fn an_answer_covers_the_rounds_its_count_does() {
        let t0 = Instant::now();
        let mut w = Window {
            w: 4,
            ..Window::default()
        };
        w.send(t0, FRAME, 2);
        w.send(t0 + ms(20), FRAME, 5);
        // An ack within the second round answers the first only.
        assert_eq!(w.answer(t0 + ms(30), FRAME, 4).0, 1);
        assert_eq!(w.rounds.len(), 1);
        // One past it answers it too.
        assert_eq!(w.answer(t0 + ms(40), FRAME, 9).0, 1);
        assert!(w.rounds.is_empty());
    }

    #[test]
    fn what_goes_at_once_is_one_round() {
        let t0 = Instant::now();
        let mut w = Window::default();
        for i in 1..=4 {
            w.send(t0, FRAME, i);
        }
        assert_eq!(w.rounds.len(), 1);
        w.answer(t0 + ms(11), FRAME, 4);
        assert!(w.room(t0 + ms(12), FRAME));
    }

    #[test]
    fn rounds_answered_together_do_not_hold_the_window() {
        let t0 = Instant::now();
        let mut w = Window::default();
        w.send(t0, FRAME, 1);
        w.answer(t0 + ms(11), FRAME, 1);
        // Two rounds a frame apart, read and answered once.
        w.send(t0 + ms(20), FRAME, 2);
        w.send(t0 + ms(40), FRAME, 3);
        w.answer(t0 + ms(52), FRAME, 3);
        assert!(w.rounds.is_empty());
        assert!(w.room(t0 + ms(60), FRAME));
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
                w.send(at, FRAME, k + 1);
            }
            w.answer(at + ms(163), FRAME, k + 1);
        }
        assert!(w.w <= 2, "{}", w.w);
    }

    #[test]
    fn a_program_answering_within_a_frame_has_one_round_out() {
        // A base of about 5 ms, and of about 14 ms: both under a frame.
        assert_eq!(settle(ms(1), ms(3), ms(3000)).0, 1);
        assert_eq!(settle(ms(5), ms(4), ms(3000)).0, 1);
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
        assert!((3..=5).contains(&w), "{w} {worst:?}");
        assert!(worst < ms(50 * 2 + 17), "{worst:?}");
    }

    /// A pacer with surface `x` created and paced, its window kept at one.
    fn paced() -> Pacer {
        let mut p = Pacer::default();
        p.set_window_one(true);
        p.created("x");
        p.set_paced("x", true);
        p
    }

    fn ev(pairs: &[(&str, &str)], e: &Event) -> Effect {
        let mut e = e.clone();
        e.kind = pairs
            .iter()
            .find(|(k, _)| *k == "e")
            .map(|(_, v)| v.to_string())
            .unwrap_or(e.kind);
        e.surface = pairs
            .iter()
            .find(|(k, _)| *k == "s")
            .map(|(_, v)| v.to_string());
        e.target = pairs
            .iter()
            .find(|(k, _)| *k == "t")
            .map(|(_, v)| v.to_string())
            .unwrap_or_default();
        Effect::Reply(hotty::host::encode_event(&e).into_bytes())
    }

    fn drag(t: &str, x: i64, mods: u32) -> Effect {
        let e = Event {
            drag: Some(hotty::Drag {
                c: x,
                x: Some(x),
                points: vec![hotty::Point { x, y: 0, ms: x }],
                ..hotty::Drag::default()
            }),
            mods,
            ..Event::default()
        };
        ev(&[("s", "x"), ("e", "drag"), ("t", t)], &e)
    }

    fn events(fx: &[Effect]) -> Vec<Event> {
        fx.iter()
            .filter_map(|e| match e {
                Effect::Reply(b) => match read(b) {
                    Read::Event(m) => m.event(),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    fn ready(s: Option<&str>, ack: &str) -> Message {
        let mut c = hotty::Control::from([("a", "ready"), ("ack", ack)]);
        if let Some(s) = s {
            c.set("s", s);
        }
        Message::new(c, Vec::new())
    }

    fn command(name: &str, key: &str) -> Effect {
        let e = Event {
            kind: "command".into(),
            command: Some(hotty::Command {
                name: name.into(),
                key: key.into(),
                text: String::new(),
                has_text: false,
                times: 1,
            }),
            ..Event::default()
        };
        Effect::Reply(hotty::host::encode_event(&e).into_bytes())
    }

    #[test]
    fn a_precise_drag_merges_its_points_and_a_held_one_waits_for_its_round() {
        let mut p = paced();
        assert_eq!(events(&p.pace(vec![drag("a", 1, 0)])).len(), 1);
        assert!(p.pace(vec![drag("a", 2, 0), drag("a", 3, 0)]).is_empty());
        p.answer(&ready(Some("x"), "1"));
        let out = events(&p.pace(Vec::new()));
        assert_eq!(out.len(), 1);
        let d = out[0].drag.as_ref().unwrap();
        assert_eq!(d.x, Some(3));
        let xs: Vec<i64> = d.points.iter().map(|p| p.x).collect();
        assert_eq!(xs, [2, 3]);
    }

    #[test]
    fn a_drag_merges_only_into_the_newest_of_its_element_and_keys() {
        let mut p = paced();
        p.pace(vec![drag("a", 1, 0)]);
        p.pace(vec![
            drag("a", 2, 0),
            drag("b", 3, 0),
            drag("b", 4, 1),
            drag("b", 5, 1),
        ]);
        p.answer(&ready(Some("x"), "1"));
        let out = events(&p.pace(Vec::new()));
        let got: Vec<(String, u32, Option<i64>)> = out
            .iter()
            .map(|e| (e.target.clone(), e.mods, e.drag.as_ref().unwrap().x))
            .collect();
        assert_eq!(
            got,
            [
                ("a".into(), 0, Some(2)),
                ("b".into(), 0, Some(3)),
                ("b".into(), 1, Some(5))
            ]
        );
        // The round is 2 to 4: an ack within it answers nothing.
        p.pace(vec![drag("b", 6, 1)]);
        p.answer(&ready(Some("x"), "3"));
        assert!(p.pace(Vec::new()).is_empty());
        p.answer(&ready(Some("x"), "4"));
        assert_eq!(events(&p.pace(Vec::new())).len(), 1);
    }

    #[test]
    fn an_ack_past_what_was_sent_is_all_of_it_and_no_greater_than_the_last_answers_nothing() {
        let mut p = paced();
        p.pace(vec![drag("a", 1, 0)]);
        p.pace(vec![drag("a", 2, 0)]);
        p.answer(&ready(Some("x"), "99"));
        assert_eq!(events(&p.pace(Vec::new())).len(), 1);
        p.pace(vec![drag("a", 3, 0)]);
        // Heard is 1, the count sent, not 99: 2 answers the round.
        p.answer(&ready(Some("x"), "2"));
        assert_eq!(events(&p.pace(Vec::new())).len(), 1);
        p.pace(vec![drag("a", 4, 0)]);
        p.answer(&ready(Some("x"), "2"));
        assert!(p.pace(Vec::new()).is_empty());
    }

    #[test]
    fn a_malformed_ack_and_one_to_an_unpaced_surface_answer_nothing() {
        let mut p = paced();
        p.created("y");
        p.pace(vec![drag("a", 1, 0)]);
        p.pace(vec![drag("a", 2, 0)]);
        p.answer(&ready(Some("x"), "01"));
        p.answer(&ready(Some("y"), "1"));
        assert!(p.pace(Vec::new()).is_empty());
    }

    /// A command from a key names no surface: what a paced surface holds
    /// goes before it, and so does what an embedder writes itself.
    #[test]
    fn what_is_held_goes_before_any_other_event_and_the_programs_input() {
        let mut p = paced();
        p.pace(vec![drag("a", 1, 0)]);
        p.pace(vec![drag("a", 2, 0)]);
        let out = events(&p.pace(vec![command("undo", "ctrl+z")]));
        let kinds: Vec<&str> = out.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, ["drag", "command"]);
        p.answer(&ready(Some("x"), "2"));
        p.pace(vec![drag("a", 3, 0)]);
        p.pace(vec![drag("a", 4, 0)]);
        assert_eq!(events(&p.flush_all()).len(), 1);
        p.answer(&ready(Some("x"), "4"));
        p.pace(vec![drag("a", 5, 0)]);
        p.pace(vec![drag("a", 6, 0)]);
        let out = p.pace(vec![Effect::Reply(b"\x1b[A".to_vec())]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[1], Effect::Reply(b"\x1b[A".to_vec()));
    }

    #[test]
    fn pace_off_sends_what_is_held_as_a_round_that_needs_no_answer() {
        let mut p = paced();
        p.pace(vec![drag("a", 1, 0)]);
        p.pace(vec![drag("a", 2, 0)]);
        p.set_paced("x", false);
        assert_eq!(events(&p.pace(Vec::new())).len(), 1);
        assert_eq!(events(&p.pace(vec![drag("a", 3, 0)])).len(), 1);
    }

    #[test]
    fn a_hover_merges_across_elements_and_one_naming_what_was_heard_is_not_sent() {
        let mut p = paced();
        let hover = |t: &str| {
            let e = Event {
                hover: Some(hotty::Hover {
                    c: Some(0),
                    r: Some(0),
                    out: false,
                }),
                ..Event::default()
            };
            ev(&[("s", "x"), ("e", "hover"), ("t", t)], &e)
        };
        assert_eq!(events(&p.pace(vec![hover("h1")])).len(), 1);
        p.pace(vec![hover("h2"), hover("h1")]);
        p.answer(&ready(Some("x"), "1"));
        assert!(p.pace(Vec::new()).is_empty());
        // Nothing went, so nothing is out: the next goes at once.
        assert_eq!(events(&p.pace(vec![hover("h3")])).len(), 1);
    }

    #[test]
    fn a_held_keys_repeats_merge_into_one_command_with_times() {
        let mut p = Pacer::default();
        p.set_window_one(true);
        p.set_edit(vec!["undo".into()], true);
        let out = events(&p.pace_with(vec![command("undo", "ctrl+z")], true));
        assert_eq!(out.len(), 1);
        assert!(
            p.pace_with(
                vec![command("undo", "ctrl+z"), command("undo", "ctrl+z")],
                true
            )
            .is_empty()
        );
        p.answer(&ready(None, "1"));
        let out = events(&p.pace(Vec::new()));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].command.as_ref().unwrap().times, 2);
        // Another key's repeat holds after it; a switch of screen sends both.
        p.pace_with(vec![command("undo", "ctrl+z")], true);
        p.pace_with(vec![command("undo", "super+z")], true);
        p.set_screen(true);
        assert_eq!(events(&p.pace(Vec::new())).len(), 2);
    }

    /// A drag of element `t` on surface `s`, at `x`.
    fn drag_on(s: &str, t: &str, x: i64) -> Effect {
        let e = Event {
            drag: Some(hotty::Drag {
                c: x,
                x: Some(x),
                ..hotty::Drag::default()
            }),
            ..Event::default()
        };
        ev(&[("s", s), ("e", "drag"), ("t", t)], &e)
    }

    /// A reply of the host's, `a=ok` to `re`.
    fn reply(re: &str) -> Effect {
        let c = hotty::Control::from([("a", "ok"), ("re", re)]);
        Effect::Reply(hotty::encode(&c, b"").into_bytes())
    }

    /// Surfaces `x` and `y` paced, each holding a drag behind its round
    /// out, and the stream a held key's repeat behind its own.
    fn holding() -> Pacer {
        let mut p = paced();
        p.created("y");
        p.set_paced("y", true);
        p.set_edit(vec!["undo".into()], true);
        for s in ["x", "y"] {
            p.pace(vec![drag_on(s, "a", 1)]);
            assert!(p.pace(vec![drag_on(s, "a", 2)]).is_empty());
        }
        p.pace_with(vec![command("undo", "ctrl+z")], true);
        assert!(
            p.pace_with(vec![command("undo", "ctrl+z")], true)
                .is_empty()
        );
        p
    }

    #[test]
    fn a_reply_sends_everything_held_first() {
        let mut p = holding();
        let out = p.pace(vec![reply("place")]);
        assert_eq!(out.len(), 4);
        assert_eq!(out[3], reply("place"));
        let got: Vec<(Option<String>, String)> = events(&out[..3])
            .into_iter()
            .map(|e| (e.surface, e.kind))
            .collect();
        assert_eq!(
            got,
            [
                (Some("x".into()), "drag".into()),
                (Some("y".into()), "drag".into()),
                (None, "command".into())
            ]
        );
        assert!(p.flush_all().is_empty());
    }

    #[test]
    fn a_query_reply_sends_what_is_held_then_starts_the_streams_count() {
        let mut p = holding();
        let out = p.pace(vec![reply("q")]);
        assert_eq!(out.len(), 4);
        assert_eq!(out[3], reply("q"));
        // The count starts again with nothing out: a repeat goes at once,
        // as the first of the new count, and an ack of 1 answers it.
        assert_eq!(
            events(&p.pace_with(vec![command("undo", "ctrl+z")], true)).len(),
            1
        );
        assert!(
            p.pace_with(vec![command("undo", "ctrl+z")], true)
                .is_empty()
        );
        p.answer(&ready(None, "1"));
        assert_eq!(events(&p.pace(Vec::new())).len(), 1);
    }

    #[test]
    fn an_out_sends_everything_held_first() {
        let mut p = holding();
        let out_of = Event {
            hover: Some(hotty::Hover {
                c: None,
                r: None,
                out: true,
            }),
            ..Event::default()
        };
        let out = events(&p.pace(vec![ev(&[("s", "x"), ("e", "hover")], &out_of)]));
        let got: Vec<(Option<String>, String)> =
            out.into_iter().map(|e| (e.surface, e.kind)).collect();
        assert_eq!(
            got,
            [
                (Some("x".into()), "drag".into()),
                (Some("y".into()), "drag".into()),
                (None, "command".into()),
                (Some("x".into()), "hover".into())
            ]
        );
    }
}
