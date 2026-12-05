//! A frame's moves taken as one (`Host::input_moves`): a 1000 Hz pointer
//! costs one round of hit testing, hover and events a frame, and every point
//! it reported still reaches a drag's path, its ink and its velocity (SPEC
//! §9.1, §9.11).

mod common;
use common::body;
use hotty::Message;
use hotty::host::{Output, Splitter};
use hotty_blitz::{Config, Device, Effect, Host, Metrics, Phase, PointerInput};
use serde_json::Value;

fn cmd(pairs: &[(&str, &str)], payload: &str) -> Message {
    Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
}

/// Surface `x`, 40 by 8 cells of 10 by 20 pixels, showing `#c`, 400 by 50
/// at the top left, with `data-on="{on}"` and `extra` attributes; paced
/// (its window one round) or not.
fn host(on: &str, extra: &str, paced: bool) -> Host {
    let mut h = Host::new(Config {
        metrics: Metrics {
            cell_w: 10,
            cell_h: 20,
            scale: 1.0,
        },
        ..Config::default()
    });
    h.set_pace_window_one(true);
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        &format!(
            "<style>body{{margin:0;background:#222}} #c{{width:400px;height:50px;background:#333;\
             --hotty-ink:3px #fc0}}</style><div id=c data-on=\"{on}\" {extra}></div>"
        ),
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "40"),
            ("r", "8"),
            ("pace", if paced { "1" } else { "0" }),
            ("q", "2"),
        ],
        "",
    ));
    h.render_dirty(&mut |_, _, _| {});
    h
}

/// The events in `fx` after pacing, kind and body.
fn events(h: &mut Host, fx: Vec<Effect>) -> Vec<(String, Value)> {
    let fx = h.pace(fx);
    let mut out = Vec::new();
    let mut s = Splitter::with_max(hotty_blitz::MAX_COMMAND_BYTES);
    for e in &fx {
        if let Effect::Reply(b) = e {
            s.feed(b, &mut |ev| {
                if let Output::Command(c) = ev
                    && c.get("a") == Some("ev")
                {
                    out.push((c.get("e").unwrap_or("").to_string(), body(&c.payload)));
                }
            });
        }
    }
    out
}

fn input(h: &mut Host, p: PointerInput) -> Vec<(String, Value)> {
    let fx = h.input(Some("x"), &p).effects;
    events(h, fx)
}

fn moves(h: &mut Host, ps: &[PointerInput]) -> Vec<(String, Value)> {
    let fx = h.input_moves(Some("x"), ps).effects;
    events(h, fx)
}

/// A pen at (`x`, `y`) at device time `time`, its pressure following x.
fn pen(phase: Phase, x: f32, y: f32, time: u32) -> PointerInput {
    PointerInput {
        device: Device::Pen,
        phase,
        x,
        y,
        time: Some(time),
        pressure: Some((x / 400.0).clamp(0.0, 1.0)),
        ..PointerInput::default()
    }
}

/// A stroke of 60 points a millisecond apart, as a 1000 Hz pen makes,
/// from (20, 25), wavy, so that it crosses steps on both axes.
fn stroke() -> Vec<PointerInput> {
    (1..=60)
        .map(|i| {
            let f = i as f32;
            pen(
                Phase::Move,
                20.0 + f * 5.5,
                25.0 + 18.0 * (f / 6.0).sin(),
                1000 + i,
            )
        })
        .collect()
}

/// What a drag's events carry of its points and its end, concatenated:
/// every `pts` point, every pressure, and the `dragend`'s translation and
/// velocity.
#[derive(Debug, PartialEq)]
struct Carried {
    pts: Vec<Value>,
    pressure: Vec<Value>,
    translation: Value,
    velocity: Value,
}

fn carried(evs: &[(String, Value)]) -> Carried {
    let mut c = Carried {
        pts: Vec::new(),
        pressure: Vec::new(),
        translation: Value::Null,
        velocity: Value::Null,
    };
    for (kind, b) in evs {
        if kind != "drag" && kind != "dragend" {
            continue;
        }
        if let Some(p) = b.get("pts").and_then(Value::as_array) {
            c.pts.extend(p.iter().cloned());
        }
        if let Some(p) = b.get("pressure").and_then(Value::as_array) {
            c.pressure.extend(p.iter().cloned());
        }
        if kind == "dragend" {
            c.translation = b["translation"].clone();
            c.velocity = b["velocity"].clone();
        }
    }
    c
}

/// Moves a frame apart, one round each: on a surface that sends every
/// move, each frame's moves make one `drag`, and reach its document once.
#[test]
fn a_frames_moves_make_one_round() {
    let mut h = host("drag", "data-steps=\"400 50\"", false);
    input(&mut h, pen(Phase::Move, 20.0, 25.0, 1000));
    input(&mut h, pen(Phase::Down, 20.0, 25.0, 1000));
    let all = stroke();
    for frame in all.chunks(7) {
        let before = h.pointer_rounds();
        let got = moves(&mut h, frame);
        assert_eq!(
            h.pointer_rounds(),
            before + 1,
            "one round for {} moves",
            frame.len()
        );
        let last = frame.last().unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, "drag");
        assert_eq!(got[0].1["x"], last.x.round() as i64);
    }
    // The same moves one by one: a round, and a drag, each.
    let mut h = host("drag", "data-steps=\"400 50\"", false);
    input(&mut h, pen(Phase::Move, 20.0, 25.0, 1000));
    input(&mut h, pen(Phase::Down, 20.0, 25.0, 1000));
    let before = h.pointer_rounds();
    let n: usize = all.iter().map(|p| input(&mut h, *p).len()).sum();
    assert_eq!(h.pointer_rounds(), before + all.len() as u64);
    assert_eq!(n, all.len());
}

/// Hover, with no button down: a frame's moves hover once, where the last
/// one is.
#[test]
fn a_frames_hovering_moves_hover_once() {
    let mut h = host("move", "data-steps=\"400 50\"", false);
    let frame: Vec<PointerInput> = (0..8)
        .map(|i| pen(Phase::Move, 10.0 + 10.0 * i as f32, 20.0, 1000 + i))
        .collect();
    let before = h.pointer_rounds();
    let got = moves(&mut h, &frame);
    assert_eq!(h.pointer_rounds(), before + 1);
    let moved: Vec<_> = got.iter().filter(|(k, _)| k == "move").collect();
    assert_eq!(moved.len(), 1, "{got:?}");
    assert_eq!(moved[0].1["c"], 8);
}

/// A precise drag with ink, on a paced surface (local feedback): taken a
/// frame at a time, it carries the same points, pressures, translation and
/// velocity as one move at a time, and shows the same ink.
#[test]
fn a_frames_moves_keep_every_point_ink_and_velocity() {
    let extra = "data-steps=\"4000 500\" data-ink";
    let all = stroke();
    let end = pen(
        Phase::Up,
        all.last().unwrap().x,
        all.last().unwrap().y,
        1061,
    );
    let run = |batched: bool| {
        let mut h = host("drag path", extra, true);
        let clean = h.frame("x").unwrap().rgba.clone();
        let mut evs = Vec::new();
        evs.extend(input(&mut h, pen(Phase::Move, 20.0, 25.0, 1000)));
        evs.extend(input(&mut h, pen(Phase::Down, 20.0, 25.0, 1000)));
        if batched {
            for frame in all.chunks(7) {
                evs.extend(moves(&mut h, frame));
            }
        } else {
            for p in &all {
                evs.extend(input(&mut h, *p));
            }
        }
        h.render_dirty(&mut |_, _, _| {});
        let inked = h.frame("x").unwrap().rgba.clone();
        assert_ne!(inked, clean, "ink shows");
        evs.extend(input(&mut h, end));
        h.render_dirty(&mut |_, _, _| {});
        let fx = h.take_events();
        evs.extend(events(&mut h, fx));
        (carried(&evs), inked, h.frame("x").unwrap().rgba.clone())
    };
    let (one, one_inked, one_end) = run(false);
    let (batch, batch_inked, batch_end) = run(true);
    assert_eq!(one.pts.len(), all.len(), "every move a point");
    assert_eq!(one.pressure.len(), one.pts.len());
    assert!(
        one.velocity
            .as_array()
            .is_some_and(|v| v[0].as_f64() != Some(0.0))
    );
    assert_eq!(batch, one);
    assert!(batch_inked == one_inked, "the same ink while dragging");
    assert!(batch_end == one_end, "the same ink after the release");
}

/// A release after a frame's moves comes after them, and a run of moves
/// with a release in it is taken one by one, in order: either way the
/// `dragend` comes last and the points are those of the moves one by one.
#[test]
fn a_release_after_a_frames_moves_keeps_their_order() {
    let all = stroke();
    let frame = &all[..9];
    let last = frame.last().unwrap();
    let end = pen(Phase::Up, last.x, last.y, last.time.unwrap() + 1);
    let start = |h: &mut Host| {
        input(h, pen(Phase::Move, 20.0, 25.0, 1000));
        input(h, pen(Phase::Down, 20.0, 25.0, 1000));
    };
    let mut h = host("drag path", "data-steps=\"4000 500\"", false);
    start(&mut h);
    let mut one = Vec::new();
    for p in frame {
        one.extend(input(&mut h, *p));
    }
    one.extend(input(&mut h, end));

    let mut h = host("drag path", "data-steps=\"4000 500\"", false);
    start(&mut h);
    let mut then = moves(&mut h, frame);
    then.extend(input(&mut h, end));
    let kinds: Vec<_> = then.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(kinds, ["drag", "dragend"]);
    assert_eq!(carried(&then), carried(&one));

    let mut h = host("drag path", "data-steps=\"4000 500\"", false);
    start(&mut h);
    let mut run = frame.to_vec();
    run.push(end);
    let mixed = moves(&mut h, &run);
    assert_eq!(mixed.last().unwrap().0, "dragend");
    assert!(mixed[..mixed.len() - 1].iter().all(|e| e.0 == "drag"));
    assert_eq!(carried(&mixed), carried(&one));
}
