//! What painting costs a surface where many small sprites move each frame,
//! as a game's or motion's particles do: `n` sprites, 14 CSS px, each moved
//! a little every frame by a `var` op, over a plain background. Prints the
//! paint per frame and the pixels painted.
//!
//!   cargo run --release -p hotty-blitz --example sprites -- [sprites] [frames]
//!
//! SPRITES_SHADOW=0 drops each sprite's glow; SPRITES_FIELD=plain paints
//! the field one colour, as motion's program scene does, so that a whole
//! paint is cheap; SPRITES_SCALE sets the scale (1.6).

use hotty::Message;
use hotty_blitz::{Config, Damage, Host, Metrics};
use std::time::Instant;

fn cmd(pairs: &[(&str, &str)], payload: Vec<u8>) -> Message {
    Message::new(pairs.iter().copied().collect(), payload)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let n: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(180);
    let frames: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(300);
    // SPRITES_SHADOW=0: no glow around each sprite.
    let shadow = if std::env::var("SPRITES_SHADOW").is_ok_and(|v| v == "0") {
        ""
    } else {
        "box-shadow: 0 0 6px #ffd070;"
    };
    let field = if std::env::var("SPRITES_FIELD").is_ok_and(|v| v == "plain") {
        "#0b0e16"
    } else {
        "linear-gradient(#101830, #070a12)"
    };
    let scale: f32 = std::env::var("SPRITES_SCALE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1.6);
    let mut body = String::new();
    for i in 0..n {
        body.push_str(&format!("<b id=s{i} class=s></b>"));
    }
    let html = format!(
        "<style>
          html, body {{ margin: 0; height: 100%; overflow: hidden; background: #070a12; }}
          .field {{ position: absolute; inset: 0; overflow: hidden;
                    background: {field}; }}
          .s {{ position: absolute; left: 0; top: 0; width: 14px; height: 14px; border-radius: 50%;
                background: #ffd070; {shadow}
                transform: var(--t, translate(-100px, -100px)); }}
        </style>
        <div class=field>{body}</div>"
    );
    let mut h = Host::new(Config {
        metrics: Metrics {
            cell_w: 16,
            cell_h: 34,
            scale,
        },
        ..Config::default()
    });
    h.handle(&cmd(&[("a", "doc"), ("s", "f")], html.into_bytes()));
    h.handle(&cmd(
        &[("a", "place"), ("s", "f"), ("c", "160"), ("r", "42")],
        Vec::new(),
    ));
    let (fw, fh) = (2560.0 / scale as f64, 1428.0 / scale as f64);
    let mut paint = Vec::new();
    let mut px = Vec::new();
    let mut total = Vec::new();
    let warm = 20;
    for f in 0..frames + warm {
        let mut ops = Vec::with_capacity(n);
        for i in 0..n {
            // Scattered over the surface, each drifting on its own circle.
            let cx = (i as f64 * 0.618_034).fract() * (fw - 60.0) + 30.0;
            let cy = (i as f64 * 0.754_877).fract() * (fh - 60.0) + 30.0;
            let a = i as f64 + f as f64 * 0.08;
            let (x, y) = (cx + 12.0 * a.cos(), cy + 12.0 * a.sin());
            ops.push(serde_json::json!({
                "op": "var", "t": format!("s{i}"), "k": "t",
                "v": format!("translate({x:.1}px, {y:.1}px)"),
            }));
        }
        let payload = rmp_serde::to_vec_named(&serde_json::json!({ "ops": ops })).unwrap();
        h.handle(&cmd(&[("a", "delta"), ("s", "f")], payload));
        let t0 = Instant::now();
        let mut got = None;
        h.render_dirty(&mut |_, fr, d| {
            let p: u64 = match d {
                Damage::Full => fr.width as u64 * fr.height as u64,
                Damage::Rects(r) => r.iter().map(|r| r.w as u64 * r.h as u64).sum(),
            };
            got = Some((fr.timings, p));
        });
        let took = t0.elapsed().as_micros() as u32;
        if f >= warm
            && let Some((t, p)) = got
        {
            paint.push(t.paint_us);
            px.push(p as u32);
            total.push(took);
        }
    }
    let q = |v: &mut Vec<u32>, q: f64| {
        v.sort_unstable();
        v[((v.len() as f64 * q) as usize).min(v.len() - 1)] as f64
    };
    println!(
        "sprites={n} frames={}: render p50 {:.2} ms; paint p50 {:.2} p95 {:.2} ms; painted p50 {:.0} kpx",
        paint.len(),
        q(&mut total, 0.5) / 1000.0,
        q(&mut paint, 0.5) / 1000.0,
        q(&mut paint, 0.95) / 1000.0,
        q(&mut px, 0.5) / 1000.0,
    );
}
