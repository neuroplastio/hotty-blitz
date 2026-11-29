//! What styling costs a surface whose program moves many elements by CSS
//! custom properties every frame, as herd (hotty-stress) does: `n` dots,
//! each `transform: var(--t)` and a `color-mix` of `var(--w)`, every dot's
//! `--t` set each frame by a delta of `var` ops. Renders inline, frame
//! after frame, and prints style + layout (`resolve`) and paint per frame,
//! and resolve per dot. Count instructions around it with `perf stat`.
//!
//!   cargo run --release -p hotty-blitz --example var_cost -- [dots] [frames] [var|inline|attr]
//!
//! `var` sets `--t` (and `--w` every 8th frame); `inline` sets `transform`
//! itself, through the style attribute; `attr` moves dots by an attribute
//! a rule matches, which restyles without a custom property.

use hotty::Message;
use hotty_blitz::{Config, Host, Metrics};
use std::time::Instant;

fn cmd(pairs: &[(&str, &str)], payload: Vec<u8>) -> Message {
    Message::new(pairs.iter().copied().collect(), payload)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dots: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1600);
    let frames: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(300);
    let mode = args.get(3).map(String::as_str).unwrap_or("var");
    // `VAR_COST_BG`: how a dot's colour is written: `shorthand` (herd's
    // `background: color-mix(… var(--w) …)`), `longhand`
    // (`background-color:` the same), or `plain` (no var).
    // `VAR_COST_APPLY_ONLY=1`: apply the deltas and render nothing, to
    // profile applying them alone.
    let apply_only = std::env::var("VAR_COST_APPLY_ONLY").is_ok_and(|v| v == "1");
    let bg = match std::env::var("VAR_COST_BG").as_deref() {
        Ok("longhand") => {
            "background-color: color-mix(in srgb, #ffe8a0 calc(var(--w, 0) * 100%), #2a8ad0);"
        }
        Ok("plain") => "background: #2a8ad0;",
        _ => "background: color-mix(in srgb, #ffe8a0 calc(var(--w, 0) * 100%), #2a8ad0);",
    };

    let mut body = String::new();
    for i in 0..dots {
        body.push_str(&format!("<b id=m{i} class=\"e m\"></b>"));
    }
    let html = format!(
        "<style>
          html, body {{ margin: 0; height: 100%; overflow: hidden; background: #070a12; }}
          .field {{ position: absolute; inset: 0; overflow: hidden; }}
          .e {{ position: absolute; left: 0; top: 0; transform: var(--t, translate(-300px, -300px)); }}
          .m {{ width: 5px; height: 5px; margin: -2.5px 0 0 -2.5px; border-radius: 50%; {bg} }}
          .m[data-h] {{ background: #ffe8a0; }}
        </style>
        <div class=field>{body}</div>"
    );
    // hottyterm at 2560x1440, scale 1.6: cells 16x34 (as yaga's bench).
    let mut h = Host::new(Config {
        metrics: Metrics {
            cell_w: 16,
            cell_h: 34,
            scale: 1.6,
        },
        ..Config::default()
    });
    h.handle(&cmd(&[("a", "doc"), ("s", "f")], html.into_bytes()));
    h.handle(&cmd(
        &[("a", "place"), ("s", "f"), ("c", "160"), ("r", "42")],
        Vec::new(),
    ));

    let mut resolve = Vec::with_capacity(frames);
    let mut paint = Vec::with_capacity(frames);
    let mut apply = Vec::with_capacity(frames);
    let warm = 20;
    for f in 0..frames + warm {
        let mut ops = Vec::with_capacity(dots * 2);
        for i in 0..dots {
            let a = (i as f64) * 0.37 + f as f64 * 0.05;
            let x = 800.0 + (a.cos() * (200.0 + i as f64 % 600.0)).round() / 1.0;
            let y = 450.0 + (a.sin() * (100.0 + i as f64 % 300.0)).round() / 1.0;
            let id = format!("m{i}");
            match mode {
                "inline" => ops.push(serde_json::json!({
                    "op": "attr", "t": id, "k": "style",
                    "v": format!("transform: translate({x}px, {y}px)"),
                })),
                "attr" => {
                    ops.push(serde_json::json!({
                        "op": "attr", "t": id, "k": "style",
                        "v": format!("left: {x}px; top: {y}px"),
                    }));
                    if f % 8 == 0 {
                        ops.push(
                            serde_json::json!({"op": "attr", "t": id, "k": "data-h", "v": ""}),
                        );
                    }
                }
                _ => {
                    ops.push(serde_json::json!({
                        "op": "var", "t": id, "k": "t",
                        "v": format!("translate({x}px, {y}px)"),
                    }));
                    if f % 8 == 0 {
                        let w = ((i + f) % 5) as f64 / 4.0;
                        ops.push(serde_json::json!({"op": "var", "t": id, "k": "w", "v": format!("{w}")}));
                    }
                }
            }
        }
        let payload = rmp_serde::to_vec_named(&serde_json::json!({ "ops": ops })).unwrap();
        let t0 = Instant::now();
        h.handle(&cmd(&[("a", "delta"), ("s", "f")], payload));
        let applied = t0.elapsed().as_micros() as u32;
        let mut got = None;
        if apply_only {
            if f >= warm {
                apply.push(applied);
            }
            continue;
        }
        h.render_dirty(&mut |_, fr, _| got = Some(fr.timings));
        if f >= warm
            && let Some(t) = got
        {
            resolve.push(t.resolve_us);
            paint.push(t.paint_us);
            apply.push(applied);
        }
    }
    let p = |v: &mut Vec<u32>, q: f64| {
        v.sort_unstable();
        v.get(((v.len() as f64 * q) as usize).min(v.len().saturating_sub(1)))
            .copied()
            .unwrap_or(0) as f64
            / 1000.0
    };
    let r50 = p(&mut resolve, 0.5);
    println!(
        "mode={mode} dots={dots} frames={}: apply p50 {:.2} ms; resolve p50 {r50:.2} p95 {:.2} ms ({:.2} us/dot); paint p50 {:.2} ms",
        resolve.len(),
        p(&mut apply, 0.5),
        p(&mut resolve, 0.95),
        r50 * 1000.0 / dots as f64,
        p(&mut paint, 0.5),
    );
}
