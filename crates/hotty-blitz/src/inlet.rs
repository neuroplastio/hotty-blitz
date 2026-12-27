//! What the program sends, decoded where it arrives: chunks joined, a
//! command's `ack` answered (pace.rs), and a delta for a surface rendering
//! away queued for it. The embedder's stream thread uses it while another
//! thread holds the host (a paint), and waits for the host only for a
//! command the host must handle.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use hotty::{Decoder, Fed, Message};

use crate::Effect;
use crate::pace::Pacer;

pub(crate) struct Inlet {
    decoder: Decoder,
    /// Per surface rendering away, the deltas for it since it went, in
    /// order.
    away: HashMap<String, Vec<Message>>,
    /// Whole commands decoded without the host, for it to handle next, in
    /// order.
    pub held: VecDeque<Message>,
    /// Paced surfaces' held events: every command decoded here answers by
    /// its `ack`, before the host sees it.
    pub pacer: Pacer,
    /// A synchronized update is open (`set_updating`), the surfaces that
    /// its commands named so far, and whether one of them changed where
    /// or whether a surface shows (`moved`).
    updating: bool,
    named: Vec<String>,
    moved: bool,
    /// How many updates ended, and those that changed a layout, for the
    /// host to take (`Host::update_owed`).
    ended: u64,
    pub closed: Vec<Update>,
}

/// A synchronized update that ended and changed a layout: its number, from
/// 1, when it ended and the surfaces that its commands named.
pub(crate) struct Update {
    pub number: u64,
    pub at: Instant,
    pub names: Vec<String>,
}

/// The most updates kept for a host that doesn't take them, and the most
/// surfaces noted for one update: past it the oldest go, and a surface
/// isn't waited for.
pub(crate) const UPDATES_MAX: usize = 64;
const NAMED_MAX: usize = 1024;

/// An inlet the host and the embedder's stream thread share.
#[derive(Clone)]
pub(crate) struct Shared(Arc<Mutex<Inlet>>);

impl Shared {
    pub fn new(max: usize) -> Shared {
        Shared(Arc::new(Mutex::new(Inlet {
            decoder: Decoder::with_max(max),
            away: HashMap::new(),
            held: VecDeque::new(),
            pacer: Pacer::default(),
            updating: false,
            named: Vec::new(),
            moved: false,
            ended: 0,
            closed: Vec::new(),
        })))
    }

    pub fn lock(&self) -> MutexGuard<'_, Inlet> {
        // A panic while it was held left nothing half done: each call
        // changes it at most once, at its end.
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Inlet {
    /// Decodes one OSC body, `ESC ] 7279 ;` and its terminator left out:
    /// the command, once it is whole, which answers by its `ack`.
    pub fn feed(&mut self, body: &[u8]) -> Option<Message> {
        let mut framed = Vec::with_capacity(body.len() + 12);
        framed.extend_from_slice(b"\x1b]");
        framed.extend_from_slice(hotty::NUMBER.as_bytes());
        framed.push(b';');
        framed.extend_from_slice(body);
        framed.extend_from_slice(b"\x1b\\");
        match self.decoder.feed(&framed) {
            Fed::Complete(c) => {
                self.pacer.answer(&c);
                if self.updating
                    && self.named.len() < NAMED_MAX
                    && let Some(s) = c.get("s")
                    && !self.named.iter().any(|n| n == s)
                {
                    self.named.push(s.to_owned());
                }
                Some(c)
            }
            _ => None,
        }
    }

    /// Whether a synchronized update (DEC mode 2026) is open, as the stream
    /// reads its begin and its end. At an end: the update's number, from
    /// 1; otherwise 0.
    pub fn set_updating(&mut self, open: bool) -> u64 {
        if open == self.updating {
            return 0;
        }
        self.updating = open;
        if open {
            return 0;
        }
        self.ended += 1;
        let names = std::mem::take(&mut self.named);
        // One that changed content alone is shown as it comes: nobody
        // waits for it.
        if std::mem::take(&mut self.moved) && !names.is_empty() {
            if self.closed.len() == UPDATES_MAX {
                self.closed.remove(0);
            }
            self.closed.push(Update {
                number: self.ended,
                at: Instant::now(),
                names,
            });
        }
        self.ended
    }

    /// A command changed where or whether a surface shows: placed anew,
    /// moved, resized, hidden or deleted. The host says so as
    /// it handles the command, which the stream hands it at once, so the
    /// update that is open is the command's. That update's surfaces are
    /// waited for (`Host::update_owed`): its cells are drawn for the new
    /// layout, and beside a surface at its old place they are a picture
    /// that the program never made.
    pub fn moved(&mut self) {
        if self.updating {
            self.moved = true;
        }
    }

    /// Whether the stream is inside a synchronized update.
    pub fn open(&self) -> bool {
        self.updating
    }

    /// Whether a delta for surface `name` waits here for the host.
    pub fn holds(&self, name: &str) -> bool {
        self.held.iter().any(|c| c.get("s") == Some(name))
            || self.away.get(name).is_some_and(|q| !q.is_empty())
    }

    /// Takes one OSC body without the host: true if the host need not see
    /// it now (a chunk, a malformed command, an `a=ready` that only
    /// answers, or a delta: queued for a surface rendering away, else held
    /// for the host's next call or render); false if a command is held
    /// that the host must handle before anything else.
    pub fn take(&mut self, body: &[u8]) -> bool {
        let Some(c) = self.feed(body) else {
            return true;
        };
        if self.only_answers(&c) {
            return true;
        }
        // Nothing passes a command already held.
        if self.held.is_empty() && self.queue(&c) {
            return true;
        }
        let delta = c.action() == "delta";
        self.held.push_back(c);
        delta
    }

    /// Whether `c` is an `a=ready` the host would reply nothing to: with a
    /// well-formed `ack`, to the stream or to a
    /// surface that is there, asking for no reply but an error (SPEC §3.6,
    /// §9.10).
    fn only_answers(&self, c: &Message) -> bool {
        if c.action() != "ready" || hotty::host::answer_of(c).is_err() {
            return false;
        }
        match hotty::host::quiet_of(c) {
            hotty::Quiet::NoReply => true,
            hotty::Quiet::ReplyOnError => c.get("s").is_none_or(|s| self.pacer.knows(s)),
            hotty::Quiet::ReplyAlways => false,
        }
    }

    /// The deltas held before any other command: what a render may apply.
    /// A command for the host itself waits for the thread that fed it,
    /// which places at its cursor (SPEC §5.2) and hands it over at once.
    pub fn deltas(&mut self) -> Vec<Message> {
        let n = self
            .held
            .iter()
            .take_while(|c| c.action() == "delta")
            .count();
        self.held.drain(..n).collect()
    }

    /// Whether a render has held deltas to apply.
    pub fn has_deltas(&self) -> bool {
        self.held.front().is_some_and(|c| c.action() == "delta")
    }

    /// Queues `cmd` if it is a delta or a ready for a surface rendering
    /// away.
    pub fn queue(&mut self, cmd: &Message) -> bool {
        if !matches!(cmd.action(), "delta" | "ready") {
            return false;
        }
        let Some(q) = cmd.get("s").and_then(|s| self.away.get_mut(s)) else {
            return false;
        };
        q.push(cmd.clone());
        true
    }

    /// What answers released for the program, up to the first effect
    /// that is not for it: the stream thread sends them at once, while a
    /// paint has the host.
    pub fn replies(&mut self) -> Vec<Effect> {
        self.pacer.take_replies()
    }

    /// Surface `name` went away: deltas and readies for it queue from now.
    pub fn went(&mut self, name: &str) {
        self.away.entry(name.to_string()).or_default();
    }

    /// Surface `name` is back: the deltas queued for it.
    pub fn back(&mut self, name: &str) -> Vec<Message> {
        self.away.remove(name).unwrap_or_default()
    }

    #[cfg(test)]
    pub fn queued(&self, name: &str) -> Option<usize> {
        self.away.get(name).map(Vec::len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The OSC bodies (after `7279;`) of one command.
    fn bodies(pairs: &[(&str, &str)], payload: &[u8]) -> Vec<Vec<u8>> {
        let control: hotty::Control = pairs.iter().copied().collect();
        hotty::encode(&control, payload)
            .split("\x1b\\")
            .filter(|s| !s.is_empty())
            .map(|s| s.strip_prefix("\x1b]7279;").unwrap().as_bytes().to_vec())
            .collect()
    }

    fn inlet() -> Inlet {
        Inlet {
            decoder: Decoder::with_max(1 << 20),
            away: HashMap::new(),
            held: VecDeque::new(),
            pacer: Pacer::default(),
            updating: false,
            named: Vec::new(),
            moved: false,
            ended: 0,
            closed: Vec::new(),
        }
    }

    #[test]
    fn a_delta_for_a_surface_away_is_queued_for_it() {
        let mut i = inlet();
        i.went("x");
        for b in bodies(&[("a", "delta"), ("s", "x")], b"ops") {
            assert!(i.take(&b));
        }
        assert!(i.held.is_empty());
        let back = i.back("x");
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].payload, b"ops");
        // Back home: the next is held for the host.
        assert!(i.take(&bodies(&[("a", "delta"), ("s", "x")], b"")[0]));
        assert_eq!(i.held.len(), 1);
    }

    #[test]
    fn a_chunked_delta_is_taken_whole() {
        let mut i = inlet();
        i.went("x");
        // Bytes that do not compress, so that they take several chunks.
        let mut x = 1u32;
        let big: Vec<u8> = (0..9000)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect();
        let bs = bodies(&[("a", "delta"), ("s", "x")], &big);
        assert!(bs.len() > 1, "{} chunks", bs.len());
        for b in &bs {
            assert!(i.take(b));
        }
        assert_eq!(i.back("x")[0].payload, big);
    }

    /// An inlet whose pacer paces `x` a round at a time, with a drag out
    /// and the next held.
    fn holding() -> Inlet {
        let mut i = inlet();
        i.pacer.set_window_one(true);
        i.pacer.created("x");
        i.pacer.set_paced("x", true);
        let drag = |x: i64| {
            let e = hotty::Event {
                kind: "drag".into(),
                surface: Some("x".into()),
                target: "a".into(),
                drag: Some(hotty::Drag {
                    c: x,
                    x: Some(x),
                    ..hotty::Drag::default()
                }),
                ..hotty::Event::default()
            };
            Effect::Reply(hotty::host::encode_event(&e).into_bytes())
        };
        assert_eq!(i.pacer.pace(vec![drag(1)]).len(), 1);
        assert!(i.pacer.pace(vec![drag(2)]).is_empty());
        i
    }

    #[test]
    fn a_commands_ack_answers_at_its_last_chunk_before_the_host_handles_it() {
        let mut i = holding();
        let mut x = 7u32;
        let big: Vec<u8> = (0..9000)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect();
        let bs = bodies(&[("a", "delta"), ("s", "x"), ("ack", "1")], &big);
        assert!(bs.len() > 1, "{} chunks", bs.len());
        let (last, chunks) = bs.split_last().expect("chunks");
        for b in chunks {
            assert!(i.take(b));
            assert!(i.replies().is_empty());
        }
        assert!(i.take(last));
        // The held drag goes now, while the delta still waits for the host.
        assert_eq!(i.replies().len(), 1);
        assert_eq!(i.held.len(), 1);
    }

    #[test]
    fn an_ack_that_is_no_count_answers_nothing() {
        let mut i = holding();
        assert!(i.take(&bodies(&[("a", "delta"), ("s", "x"), ("ack", "07")], b"")[0]));
        assert!(i.replies().is_empty());
        assert!(i.take(&bodies(&[("a", "delta"), ("s", "x"), ("ack", "1")], b"")[0]));
        assert_eq!(i.replies().len(), 1);
    }

    #[test]
    fn a_command_for_the_host_waits_and_nothing_passes_it() {
        let mut i = inlet();
        i.went("x");
        assert!(!i.take(&bodies(&[("a", "place"), ("s", "x"), ("c", "4")], b"")[0]));
        // A delta after it is held behind it, not queued ahead.
        assert!(i.take(&bodies(&[("a", "delta"), ("s", "x")], b"")[0]));
        let held: Vec<&str> = i.held.iter().map(|m| m.action()).collect();
        assert_eq!(held, ["place", "delta"]);
        assert!(i.back("x").is_empty());
    }
}
