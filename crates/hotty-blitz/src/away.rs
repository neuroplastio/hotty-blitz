//! Surfaces that render on threads of their own.
//!
//! A surface whose last frame took longer than a budget renders on a thread
//! of its own, out of the host's map until it is back, so that the host,
//! and the surfaces that draw quickly, never wait for it: a program's
//! small surface (a status line, a field) keeps its frame rate beside one
//! that animates the whole screen. Whatever needs the surface while it is
//! away waits for it to come back ([`crate::Host::home`]), but a delta or
//! a ready for it waits in the inlet, and the pointer's moves and the wheel
//! over it in [`Away::queued`], and they are applied when it is back.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use crate::net::Store;
use crate::surface::{Damage, Renderers, Surface};
use crate::{Metrics, trace};

/// The away budget of a host made through the C ABI ([`crate::Config::away`]):
/// `HOTTY_BLITZ_AWAY_MS`, 3 by default; `off` keeps every render on the
/// caller's thread.
pub(crate) fn budget() -> Option<Duration> {
    static BUDGET: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *BUDGET.get_or_init(|| match std::env::var("HOTTY_BLITZ_AWAY_MS") {
        Ok(v) if v == "off" => None,
        Ok(v) => Some(Duration::from_micros(
            (v.parse::<f64>().unwrap_or(3.0) * 1000.0) as u64,
        )),
        Err(_) => Some(Duration::from_millis(3)),
    })
}

/// Whether a surface away paints in two stages (rec.rs):
/// `HOTTY_BLITZ_PIPE=off` turns it off.
pub(crate) fn piped() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("HOTTY_BLITZ_PIPE").map_or(true, |v| v != "off"))
}

/// Whether a surface rendering away styles on Stylo's thread pool: by
/// default; `HOTTY_BLITZ_AWAY_STYLE=sequential` keeps it on its own thread.
pub(crate) fn parallel_style() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("HOTTY_BLITZ_AWAY_STYLE").map_or(true, |v| v != "sequential"))
}

/// A surface rendering away.
pub(crate) struct Away {
    rx: mpsc::Receiver<Sent<Back>>,
    done: Arc<AtomicBool>,
    /// It had the keyboard when it went: keys wait for it.
    pub focused: bool,
    /// The input that waits for it, in the order it came: the pointer's
    /// and its dragging fingers' moves over it, and the wheel an element of
    /// it takes.
    pub queued: Vec<Queued>,
}

/// Input for a surface rendering away, applied in order when it is back.
pub(crate) enum Queued {
    /// A move of the pointer or of a dragging finger, with when it came:
    /// each one's latest, or every one on a paced surface, whose precise
    /// drags carry each point (SPEC §9.1).
    Move(
        crate::PointerInput,
        crate::input::Stamp,
        /// Where on the screen's cells it was, as the terminal told it
        /// (`Host::input_cells`).
        Option<(f32, f32)>,
    ),
    /// A step of the wheel gesture under way, whose element it already
    /// named (SPEC §9.9).
    Wheel(crate::fingers::WheelStep),
}

/// A surface back from rendering away.
pub(crate) struct Back {
    pub surface: Surface,
    pub renderers: Renderers,
    /// What it painted; a panic if its document panicked.
    pub damage: std::thread::Result<Option<Damage>>,
    pub cost: Duration,
}

/// A surface and its render contexts, sent to its render's thread and
/// back.
struct Sent<T>(T);

// SAFETY: a Surface is Send but for two trait objects declared without
// Send: its documents' HTML parser provider (blitz-html's `HtmlProvider`, a
// unit struct) and their style devices' font metrics provider (Blitz's
// `BlitzFontMetricsProvider`, an `Arc<Mutex<FontContext>>`), each made for
// the surface and both Send + Sync. The surface moves whole to one thread
// and back, and nothing else holds it meanwhile.
unsafe impl<T> Send for Sent<T> {}

impl<T> Sent<T> {
    /// The value, through the whole (Send) wrapper: a closure that named
    /// the field would capture it bare.
    fn into_inner(self) -> T {
        self.0
    }
}

/// A surface's render thread: one per surface that renders away, kept for
/// its next renders, so that what Stylo and the font stack keep per thread
/// stays warm.
pub(crate) struct Worker {
    tx: mpsc::Sender<Sent<Job>>,
}

struct Job {
    surface: Surface,
    renderers: Renderers,
    metrics: Metrics,
    dark: bool,
    moving: bool,
    reply: mpsc::Sender<Sent<Back>>,
    done: Arc<AtomicBool>,
    store: Arc<Store>,
}

impl Worker {
    pub fn new() -> Worker {
        let (tx, rx) = mpsc::channel::<Sent<Job>>();
        std::thread::Builder::new()
            .name("hotty-surface".into())
            .spawn(move || {
                // Ends when the host drops the worker.
                while let Ok(job) = rx.recv() {
                    let Job {
                        mut surface,
                        mut renderers,
                        metrics,
                        dark,
                        moving,
                        reply,
                        done,
                        store,
                    } = job.into_inner();
                    let t0 = Instant::now();
                    let damage = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        surface.render(&metrics, dark, moving, &mut renderers)
                    }));
                    if damage.is_err() {
                        crate::unwound(&mut renderers);
                    }
                    let cost = t0.elapsed();
                    let _ = reply.send(Sent(Back {
                        surface,
                        renderers,
                        damage,
                        cost,
                    }));
                    done.store(true, Ordering::Release);
                    trace::flush();
                    store.wake();
                }
            })
            .expect("a thread for a surface's renders");
        Worker { tx }
    }
}

impl Away {
    /// Renders `surface` on `worker`'s thread, then wakes the host's
    /// embedder through `store`'s waker. A worker whose thread is gone is
    /// replaced.
    #[allow(clippy::too_many_arguments)]
    pub fn send(
        worker: &mut Worker,
        surface: Surface,
        renderers: Renderers,
        metrics: Metrics,
        dark: bool,
        moving: bool,
        focused: bool,
        store: Arc<Store>,
    ) -> Away {
        let (reply, rx) = mpsc::channel();
        let done = Arc::new(AtomicBool::new(false));
        let mut job = Sent(Job {
            surface,
            renderers,
            metrics,
            dark,
            moving,
            reply,
            done: done.clone(),
            store,
        });
        while let Err(mpsc::SendError(back)) = worker.tx.send(job) {
            *worker = Worker::new();
            job = back;
        }
        Away {
            rx,
            done,
            focused,
            queued: Vec::new(),
        }
    }

    /// Its render has ended.
    pub fn done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    /// Waits for it; `None` if its thread died without sending it back.
    pub fn wait(self) -> Option<Back> {
        self.rx.recv().ok().map(Sent::into_inner)
    }
}
