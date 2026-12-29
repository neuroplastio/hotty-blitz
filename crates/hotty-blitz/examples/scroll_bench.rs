//! What a scroll costs a host, without a terminal: a document scrolled by
//! a wheel's notches and by a touchpad under the hand, then a coast's
//! frames and a band's, held and springing back (SPEC §5.3). Each input
//! and each frame is drawn at once, as a host that keeps up would. Prints
//! how long a frame took to make, how much of that its input took, how
//! much of the frame changed, moved or painted, and a checksum of the last
//! one of each case. A scrollbar fades by the real clock, so the held
//! band's last frame, where nothing scrolls, differs on a slow run.
//!
//!   cargo run --release -p hotty-blitz --example scroll_bench -- \
//!       [--doc DIR] [--size 1920x1190] [--scale 2] [--hz 120] [--rounds 5] [--root] [--png FILE]
//!
//! DIR holds a document, its one `.html`, and the sheets it links by
//! `cid:`, each `.css` under its file's stem. Without it the document is a
//! conversation's look-alike: a box as high as its place that scrolls, 400
//! turns of text and code; with `--root` the same turns scroll at the root.
//! The pointer is at the surface's centre.

use hotty::Message;
use hotty_blitz::{
    Config, Damage, Device, Effect, Host, Metrics, Mods, ScrollInput, ScrollPhase, ScrollUnit,
};
use std::path::Path;
use std::time::{Duration, Instant};

const CELL: (u32, u32) = (9, 18);
/// A wheel's notch: three lines.
const NOTCH: f32 = 3.0 * CELL.1 as f32;
/// A touchpad's step under the hand, in CSS pixels a frame.
const STEP: f64 = 12.0;
/// The speed the fingers lift at, in CSS pixels a second.
const LIFT: f32 = 3000.0;
/// How long the frames of a coast at that speed, or of a band springing
/// back, are counted for, in ms: both are over a little later.
const PLAYS: f64 = 700.0;

#[derive(Default)]
struct Case {
    /// How long each frame took to make, in ms, its input included.
    frames: Vec<f64>,
    /// How long the input of each took, in ms.
    inputs: Vec<f64>,
    /// The device pixels that changed, moved or painted, of all the
    /// frames': what a terminal takes over.
    painted: u64,
    /// Inputs and ticks that changed nothing.
    idle: u32,
    last: u64,
}

struct Bench {
    host: Host,
    /// The frame's size in device pixels.
    size: (u32, u32),
    scale: f32,
    /// The surface's time: ahead of the clock, a frame on with each drawn.
    /// The host takes the later of the two, and a run with large frames
    /// is slower than its frames' times: so it starts an hour ahead.
    at: Instant,
    frame: Duration,
    cases: Vec<(&'static str, Case)>,
}

/// FNV-1a.
fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn lookalike(root: bool) -> String {
    let turns: String = (0..400)
        .map(|i| {
            let said = "The quick brown fox jumps over the lazy dog, and the dog, \
                        who has heard it before, does not look up. ";
            let code = "fn main() {\n    let fox = Fox::quick();\n    fox.jump(&mut dog);\n}";
            format!(
                "<article><h4>Turn {i}</h4><p>{}</p><pre><code>{code}</code></pre>\
                 <ul><li>one thing</li><li>and <b>another</b></li></ul></article>",
                said.repeat(1 + i % 4)
            )
        })
        .collect();
    let scroller = if root {
        "html{overscroll-behavior:contain}"
    } else {
        "html,body{height:100%}main{height:100%;overflow-y:auto;overscroll-behavior:contain}"
    };
    format!(
        "<style>body{{margin:0;background:#16181d;color:#d8dae0;font:14px/1.5 sans-serif}}\
         {scroller}article{{padding:8px 16px;border-bottom:1px solid #333}}h4{{margin:0;color:#8cf}}\
         pre{{background:#0e0f12;border-radius:6px;padding:8px;font:12px/1.4 monospace}}</style>\
         <main>{turns}</main>"
    )
}

impl Bench {
    fn new(scale: f32, (w, h): (u32, u32), hz: f64) -> Bench {
        let px = |n: u32| (n as f32 * scale).round() as u32;
        let mut host = Host::new(Config {
            metrics: Metrics {
                cell_w: px(CELL.0),
                cell_h: px(CELL.1),
                scale,
            },
            ..Config::default()
        });
        // A program that draws the whole screen has the alternate one.
        host.set_screen(true);
        host.set_cursor(0, 0);
        host.set_refresh_rate((hz * 1000.0) as u32);
        let (cols, rows) = (w / CELL.0, h / CELL.1);
        Bench {
            host,
            size: (cols * px(CELL.0), rows * px(CELL.1)),
            scale,
            at: Instant::now() + Duration::from_secs(3600),
            frame: Duration::from_secs_f64(1.0 / hz),
            cases: Vec::new(),
        }
    }

    fn send(&mut self, fields: &[(&str, &str)], body: &[u8]) {
        let cmd = Message::new(fields.iter().copied().collect(), body.to_vec());
        for e in self.host.handle(&cmd) {
            if let Effect::Reply(b) = e {
                let reply = String::from_utf8_lossy(&b);
                assert!(!reply.contains("a=err"), "{fields:?}: {reply}");
            }
        }
    }

    /// The document of `dir` with its sheets, or the look-alike.
    fn show(&mut self, dir: Option<&str>, root: bool) {
        let mut html = lookalike(root).into_bytes();
        if let Some(dir) = dir {
            let mut files: Vec<_> = std::fs::read_dir(dir)
                .expect("--doc DIR")
                .map(|f| f.expect("an entry").path())
                .collect();
            files.sort();
            for f in files {
                let (stem, is) = (
                    f.file_stem().unwrap().to_string_lossy().to_string(),
                    |ext: &str| f.extension().is_some_and(|e| e == ext),
                );
                let bytes = std::fs::read(&f).expect("a file of DIR");
                if is("css") {
                    self.send(&[("a", "res"), ("id", &stem), ("type", "text/css")], &bytes);
                } else if is("html") {
                    html = bytes;
                }
            }
        }
        self.send(&[("a", "doc"), ("s", "x"), ("scroll", "3")], &html);
        let px = |n: u32| (n as f32 * self.scale).round() as u32;
        let c = (self.size.0 / px(CELL.0)).to_string();
        let r = (self.size.1 / px(CELL.1)).to_string();
        self.send(&[("a", "place"), ("s", "x"), ("c", &c), ("r", &r)], b"");
        self.tick(None);
    }

    /// The next frame, drawn at once: into `case` how long it took from
    /// `start`, an input's or now.
    fn tick_from(&mut self, case: Option<usize>, start: Instant) {
        let input = start.elapsed();
        self.at += self.frame;
        self.host.animate(self.at);
        let mut drawn = None;
        let all = u64::from(self.size.0) * u64::from(self.size.1);
        self.host.render_dirty(&mut |_, f, d| {
            let painted = match d {
                Damage::Full => all,
                Damage::Rects(r) => r.iter().map(|r| u64::from(r.w) * u64::from(r.h)).sum(),
            };
            drawn = Some((start.elapsed(), painted, checksum(&f.rgba)));
        });
        // The events wait for a program that reads them.
        self.host.take_events();
        let Some(case) = case.map(|i| &mut self.cases[i].1) else {
            return;
        };
        match drawn {
            Some((took, painted, sum)) => {
                case.frames.push(took.as_secs_f64() * 1e3);
                case.inputs.push(input.as_secs_f64() * 1e3);
                case.painted += painted;
                case.last = sum;
            }
            None => case.idle += 1,
        }
    }

    fn tick(&mut self, case: Option<usize>) {
        self.tick_from(case, Instant::now());
    }

    fn case(&mut self, name: &'static str) -> usize {
        match self.cases.iter().position(|(n, _)| *n == name) {
            Some(i) => i,
            None => {
                self.cases.push((name, Case::default()));
                self.cases.len() - 1
            }
        }
    }

    fn centre(&self) -> (f32, f32) {
        (self.size.0 as f32 / 2.0, self.size.1 as f32 / 2.0)
    }

    fn pad(&mut self, phase: ScrollPhase, dy: f64, lift: f32) {
        let (x, y) = self.centre();
        let s = ScrollInput {
            device: Device::Touchpad,
            x,
            y,
            dy,
            unit: ScrollUnit::Pixels,
            precise: true,
            phase,
            velocity: (0.0, lift),
            ..ScrollInput::default()
        };
        self.host.scroll("x", &s);
    }

    /// A wheel turned `n` notches, each drawn.
    fn notches(&mut self, name: &'static str, n: u32, sign: f32) {
        let case = self.case(name);
        let (x, y) = self.centre();
        for _ in 0..n {
            let start = Instant::now();
            let by = sign * NOTCH * self.scale;
            self.host.wheel("x", x, y, 0.0, by, Mods::default());
            self.tick_from(Some(case), start);
        }
        self.host.end_gesture();
    }

    /// The fingers on the touchpad move `n` steps of `by`, each drawn, and
    /// lift at `lift`.
    fn hand(&mut self, name: Option<&'static str>, n: u32, by: f64, lift: f32) {
        let case = name.map(|n| self.case(n));
        for i in 0..n {
            let start = Instant::now();
            let phase = if i == 0 {
                ScrollPhase::Begin
            } else {
                ScrollPhase::Update
            };
            self.pad(phase, by, 0.0);
            self.tick_from(case, start);
        }
        self.pad(ScrollPhase::End, 0.0, lift);
    }

    /// What plays by itself, for `ms`: each frame into `name`.
    fn plays(&mut self, name: Option<&'static str>, ms: f64) {
        let case = name.map(|n| self.case(n));
        let n = (ms / (self.frame.as_secs_f64() * 1e3)) as u32;
        for _ in 0..n {
            self.tick(case);
        }
    }

    /// One round, from the document's start and back to it.
    fn round(&mut self, png: Option<&str>) {
        // Past the start: taken a step in, then back and on, the band
        // held under the hand, and let go.
        let held = self.case("band, held");
        self.pad(ScrollPhase::Begin, STEP, 0.0);
        self.tick(None);
        self.pad(ScrollPhase::Update, -STEP, 0.0);
        self.tick(None);
        for _ in 0..40 {
            let start = Instant::now();
            self.pad(ScrollPhase::Update, -STEP, 0.0);
            self.tick_from(Some(held), start);
        }
        if let Some(png) = png {
            self.picture(&format!("{png}.band.png"));
        }
        self.pad(ScrollPhase::End, 0.0, 0.0);
        self.plays(Some("band, back"), PLAYS);
        self.plays(None, 2000.0);
        // As today: a wheel's notches, and the touchpad under the hand.
        self.notches("notch", 20, 1.0);
        self.hand(Some("hand"), 60, STEP, 0.0);
        self.plays(None, 300.0);
        // A coast down, and one back up.
        for sign in [1.0, -1.0] {
            self.hand(None, 3, STEP * f64::from(sign), LIFT * sign);
            self.plays(Some("coast"), PLAYS);
            self.plays(None, 600.0);
        }
        self.hand(Some("hand"), 60, -STEP, 0.0);
        self.notches("notch", 20, -1.0);
        // Back to the start, and at rest.
        self.hand(None, 40, -200.0, 0.0);
        self.plays(None, 2500.0);
    }

    fn picture(&self, path: &str) {
        let f = self.host.frame("x").expect("a frame");
        let file = std::fs::File::create(Path::new(path)).expect("--png FILE");
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), f.width, f.height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().expect("a PNG");
        w.write_image_data(&f.rgba).expect("a PNG");
    }

    fn report(&mut self) {
        let all = (u64::from(self.size.0) * u64::from(self.size.1)) as f64;
        for (name, c) in &mut self.cases {
            c.frames.sort_by(f64::total_cmp);
            c.inputs.sort_by(f64::total_cmp);
            let n = c.frames.len();
            if n == 0 {
                println!("{name:<11} no frames, {} idle", c.idle);
                continue;
            }
            let at = |q: f64| c.frames[((n - 1) as f64 * q).round() as usize];
            println!(
                "{name:<11} {n:>5} frames  p50 {:>6.2} ms  p95 {:>6.2}  max {:>6.2}  input p50 {:>5.2}  changed {:>5.1}%  idle {:>3}  sum {:016x}",
                at(0.5),
                at(0.95),
                at(1.0),
                c.inputs[(n - 1) / 2],
                c.painted as f64 / n as f64 / all * 100.0,
                c.idle,
                c.last,
            );
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let has = |name: &str| args.iter().any(|a| a == name);
    let given = |name: &str| {
        let i = args.iter().position(|a| a == name);
        i.and_then(|i| args.get(i + 1)).cloned()
    };
    let option = |name: &str, default: &str| given(name).unwrap_or(default.to_string());
    let scale: f32 = option("--scale", "2").parse().expect("--scale");
    let hz: f64 = option("--hz", "120").parse().expect("--hz");
    let rounds: u32 = option("--rounds", "5").parse().expect("--rounds");
    let size = option("--size", "1920x1190");
    let (w, h) = size.split_once('x').expect("--size WxH");
    let size = (w.parse().expect("width"), h.parse().expect("height"));
    let (doc, png) = (given("--doc"), given("--png"));
    let mut b = Bench::new(scale, size, hz);
    b.show(doc.as_deref(), has("--root"));
    println!(
        "{}x{} CSS px at scale {scale}: a frame of {}x{}, {hz} Hz, {rounds} rounds, {}",
        size.0,
        size.1,
        b.size.0,
        b.size.1,
        match (&doc, has("--root")) {
            (Some(_), _) => "the document given",
            (None, false) => "the look-alike's box",
            (None, true) => "the look-alike's root",
        }
    );
    if let Some(png) = &png {
        b.picture(png);
    }
    // One round unmeasured: fonts, glyphs and layers are made once.
    b.round(png.as_deref());
    b.cases.clear();
    for _ in 0..rounds {
        b.round(None);
    }
    b.report();
}
