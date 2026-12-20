//! What a moving stage costs a host, without a terminal (docs/motion.md):
//! two panes of a split scrubbed by their divider and let go, and a world
//! of 40 cards panned and zoomed. Each input is drawn at once, as a host
//! that keeps up would. Prints how long a frame took to make and a checksum
//! of the last one of each case, which a faster compositor keeps.
//!
//!   cargo run --release -p hotty-blitz --example motion_bench -- [--scale 2] [--size 1440x900] [--rounds 5]

use hotty::Message;
use hotty_blitz::{
    Config, Device, Effect, Host, Metrics, Mods, Phase, PointerInput, ScrollInput, ScrollPhase,
    ScrollUnit,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const CELL: (u32, u32) = (9, 18);

struct Bench {
    host: Host,
    cols: u32,
    rows: u32,
    scale: f32,
    /// How long each frame took to make, in ms.
    frames: Vec<f64>,
    last: u64,
}

impl Bench {
    fn new(scale: f32, (w, h): (u32, u32)) -> Bench {
        let px = |n: u32| (n as f32 * scale).round() as u32;
        let mut host = Host::new(Config {
            metrics: Metrics {
                cell_w: px(CELL.0),
                cell_h: px(CELL.1),
                scale,
            },
            ..Config::default()
        });
        host.set_screen(true);
        host.set_cursor(0, 0);
        let mut b = Bench {
            host,
            cols: w / CELL.0,
            rows: h / CELL.1,
            scale,
            frames: Vec::new(),
            last: 0,
        };
        b.send(&[("a", "q"), ("v", "0.13")], b"");
        b.send(&[("a", "doc"), ("s", "scene")], b"<body></body>");
        b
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

    /// A pane of text, `cols` by `rows`.
    fn source(&mut self, name: &str, cols: u32, rows: u32) {
        let lines: String = (0..rows)
            .map(|i| {
                format!("<p><b>{i:>3}</b> {name}: the quick brown fox jumps over the lazy dog</p>")
            })
            .collect();
        let html = format!(
            "<style>body{{margin:0;background:#20242c;color:#dde;font:13px/18px monospace;
             border:1px solid #567}}p{{margin:0;white-space:pre}}b{{color:#8cf}}</style>{lines}"
        );
        let (c, r) = (cols.to_string(), rows.to_string());
        let fields = [
            ("a", "doc"),
            ("s", name),
            ("source", "scene"),
            ("c", &c),
            ("r", &r),
        ];
        self.send(&fields, html.as_bytes());
    }

    fn plan(&mut self, plan: &Value) {
        let (c, r) = (self.cols.to_string(), self.rows.to_string());
        let fields = [
            ("a", "place"),
            ("s", "scene"),
            ("c", &c),
            ("r", &r),
            ("C", "1"),
            ("motion", "1"),
        ];
        self.send(&fields, &rmp_serde::to_vec_named(plan).unwrap());
    }

    /// Draws what is due, and says whether anything was.
    fn draw(&mut self) -> bool {
        let start = Instant::now();
        let mut last = None;
        self.host.render_dirty(&mut |_, f, _| {
            last = Some((start.elapsed(), checksum(&f.rgba)));
        });
        // The events wait for a program that reads them.
        self.host.take_events();
        let Some((took, sum)) = last else {
            return false;
        };
        self.frames.push(took.as_secs_f64() * 1e3);
        self.last = sum;
        true
    }

    /// Draws until nothing more comes.
    fn settle(&mut self) {
        let started = Instant::now();
        while let Some(at) = self.host.next_frame() {
            assert!(started.elapsed() < Duration::from_secs(10), "no rest");
            std::thread::sleep(at.saturating_duration_since(Instant::now()));
            self.draw();
        }
    }

    fn pointer(&mut self, phase: Phase, x: f32, y: f32) {
        let p = PointerInput {
            device: Device::Mouse,
            phase,
            x: x * self.scale,
            y: y * self.scale,
            ..PointerInput::default()
        };
        self.host.input(Some("scene"), &p);
        self.draw();
    }

    fn report(&mut self, case: &str) {
        self.frames.sort_by(f64::total_cmp);
        let at = |q: f64| self.frames[((self.frames.len() - 1) as f64 * q).round() as usize];
        println!(
            "{case:<7} {:>5} frames  p50 {:>6.2} ms  p90 {:>6.2}  p99 {:>6.2}  max {:>6.2}  sum {:016x}",
            self.frames.len(),
            at(0.5),
            at(0.9),
            at(0.99),
            at(1.0),
            self.last,
        );
    }
}

/// FNV-1a.
fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn pin(scale: f32, size: (u32, u32), rounds: u32) {
    let mut b = Bench::new(scale, size);
    let (w, h) = ((b.cols * CELL.0) as f32, (b.rows * CELL.1) as f32);
    let rows = b.rows;
    b.source("left", (w * 0.6) as u32 / CELL.0, rows);
    b.source("right", (w * 0.4) as u32 / CELL.0, rows);
    let split = |at: f32| {
        json!([
            {"id": "left", "src": "left", "r": [0, 0, at, h]},
            {"id": "right", "src": "right", "r": [at, 0, w - at, h]},
        ])
    };
    let (at, reach) = ((w * 0.6).round(), (w * 0.25).round());
    let mut views = split(at);
    views.as_array_mut().unwrap().push(json!(
        {"id": "divider", "r": [at - 6.0, 0, 12, h], "hit": {"resize": "size"}}
    ));
    for rev in 1..=rounds {
        b.plan(&json!({
            "rev": rev, "ms": 0, "views": views,
            "routes": {
                "sizeL": {"views": split(at - reach), "distance": reach},
                "sizeR": {"views": split(at + reach), "distance": reach},
            },
        }));
        b.settle();
        if rev == 1 {
            // The sources' own first frames are not the stage's.
            b.frames.clear();
        }
        let mid = h / 2.0;
        b.pointer(Phase::Down, at, mid);
        for i in 1..=120 {
            let x = (i as f32 / 120.0 * std::f32::consts::TAU).sin() * reach * 0.9;
            b.pointer(Phase::Move, at + x, mid);
        }
        b.pointer(Phase::Move, at + reach * 0.5, mid);
        b.pointer(Phase::Up, at + reach * 0.5, mid);
        b.settle();
    }
    b.report("pin");
}

fn forest(scale: f32, size: (u32, u32), rounds: u32) {
    let mut b = Bench::new(scale, size);
    let (w, h) = ((b.cols * CELL.0) as f32, (b.rows * CELL.1) as f32);
    let mut views = vec![json!({"id": "ground", "src": "ground", "r": [0, 0, w, h], "hit": {}})];
    let (cols, rows) = (b.cols, b.rows);
    b.source("ground", cols, rows);
    for i in 0..40 {
        let name = format!("card{i}");
        b.source(&name, 40, 16);
        let (x, y) = ((i % 8) * 400, (i / 8) * 320);
        views.push(
            json!({"id": name, "src": name, "r": [x, y, 360, 288], "world": true, "hit": {}}),
        );
    }
    for rev in 1..=rounds {
        b.plan(&json!({"rev": rev, "ms": 0, "views": views, "camera": [20, 20, 0.4]}));
        b.settle();
        if rev == 1 {
            b.frames.clear();
        }
        b.pointer(Phase::Down, w / 2.0, h / 2.0);
        for i in 1..=60 {
            let t = i as f32 / 60.0 * std::f32::consts::TAU;
            b.pointer(
                Phase::Move,
                w / 2.0 + t.sin() * 200.0,
                h / 2.0 + t.cos() * 90.0,
            );
        }
        b.pointer(Phase::Up, w / 2.0, h / 2.0);
        for i in 0..40 {
            let out = b.host.scroll(
                "scene",
                &ScrollInput {
                    x: w / 2.0 * scale,
                    y: h / 2.0 * scale,
                    dy: if i < 20 { -8.0 } else { 8.0 },
                    unit: ScrollUnit::Pixels,
                    precise: true,
                    phase: ScrollPhase::Update,
                    mods: Mods {
                        ctrl: true,
                        ..Mods::default()
                    },
                    ..ScrollInput::default()
                },
            );
            assert!(out.taken);
            b.draw();
        }
        b.settle();
    }
    // Where a gesture leaves the camera depends on the clock.
    let end = json!({"rev": rounds + 1, "ms": 0, "views": views, "camera": [35, 25, 0.45]});
    b.plan(&end);
    b.settle();
    b.report("forest");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let option = |name: &str, default: &str| {
        let i = args.iter().position(|a| a == name);
        i.and_then(|i| args.get(i + 1))
            .map_or(default, String::as_str)
            .to_string()
    };
    let scale: f32 = option("--scale", "2").parse().expect("--scale");
    let rounds: u32 = option("--rounds", "5").parse().expect("--rounds");
    let size = option("--size", "1440x900");
    let (w, h) = size.split_once('x').expect("--size WxH");
    let size = (w.parse().expect("width"), h.parse().expect("height"));
    println!(
        "{}x{} CSS px at scale {scale}, {rounds} rounds",
        size.0, size.1
    );
    pin(scale, size, rounds);
    forest(scale, size, rounds);
}
