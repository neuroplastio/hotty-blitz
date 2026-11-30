//! Paced events (V11-01's vertical, provisional): on a surface placed with
//! P=1, a drag's moves are held while the program hasn't answered, and go
//! merged at its answer: the last step, or every step for a precise drag.

mod common;
use common::body;
use hotty::Message;
use hotty::host::{Output, Splitter};
use hotty_blitz::{Config, Effect, Host, Metrics, Mods, PointerKind};
use serde_json::Value;

fn cmd(pairs: &[(&str, &str)], payload: &str) -> Message {
    Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
}

fn events(fx: &[Effect]) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    let mut s = Splitter::with_max(hotty_blitz::MAX_COMMAND_BYTES);
    for e in fx {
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

fn host(on: &str, paced: &str) -> Host {
    let mut h = Host::new(Config {
        metrics: Metrics {
            cell_w: 10,
            cell_h: 20,
            scale: 1.0,
        },
        ..Config::default()
    });
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        &format!(
            r#"<style>body{{margin:0}} #c{{width:200px;height:80px}}</style><div id="c" data-on="{on}" data-steps="200 80"></div>"#
        ),
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", "4"),
            ("P", paced),
            ("q", "2"),
        ],
        "",
    ));
    h.render_dirty(&mut |_, _, _| {});
    h
}

fn pointer(h: &mut Host, kind: PointerKind, x: f32) -> Vec<(String, Value)> {
    let fx = h.pointer("x", kind, x, 40.0, Mods::default());
    events(&h.pace(fx))
}

/// The program's answer, as an embedder passes the host's effects on:
/// through `Host::pace`, which the released events go out by.
fn ready(h: &mut Host) -> Vec<(String, Value)> {
    let fx = h.handle(&cmd(&[("a", "ready"), ("s", "x"), ("q", "2")], ""));
    events(&h.pace(fx))
}

/// After an answer, moves go out one round at a time: each answer sends
/// what came since, then holds again.
#[test]
fn every_answer_sends_what_came_since() {
    let mut h = host("drag", "1");
    pointer(&mut h, PointerKind::Move, 10.0);
    pointer(&mut h, PointerKind::Down, 10.0);
    for round in 0..5 {
        let base = 11 + round * 10;
        for x in base..base + 10 {
            pointer(&mut h, PointerKind::Move, x as f32);
        }
        let got = ready(&mut h);
        assert_eq!(got.len(), 1, "round {round}: {got:?}");
        assert_eq!(got[0].1["x"], base + 9, "round {round}");
    }
    // Nothing held: the answer sends nothing, and the next move goes at once.
    assert!(ready(&mut h).is_empty());
    assert_eq!(pointer(&mut h, PointerKind::Move, 70.0).len(), 1);
}

#[test]
fn a_coalesced_drag_sends_the_last_step_at_each_answer() {
    let mut h = host("drag", "1");
    pointer(&mut h, PointerKind::Move, 10.0);
    let start = pointer(&mut h, PointerKind::Down, 10.0);
    assert_eq!(start[0].0, "dragstart");
    // The dragstart is the round in flight: the moves wait for an answer.
    let mut sent = Vec::new();
    for x in 11..60 {
        sent.extend(pointer(&mut h, PointerKind::Move, x as f32));
    }
    assert!(sent.is_empty(), "moves went before an answer: {sent:?}");
    let got = ready(&mut h);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, "drag");
    assert_eq!(got[0].1["x"], 59);
    assert!(got[0].1.get("pts").is_none());
    // The end sends what is held first.
    for x in 60..70 {
        pointer(&mut h, PointerKind::Move, x as f32);
    }
    let end = pointer(&mut h, PointerKind::Up, 69.0);
    let kinds: Vec<_> = end.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(kinds, ["drag", "dragend"]);
}

#[test]
fn a_precise_drag_sends_every_step_with_its_time() {
    let mut h = host("drag path", "1");
    pointer(&mut h, PointerKind::Move, 10.0);
    pointer(&mut h, PointerKind::Down, 10.0);
    for x in 11..60 {
        pointer(&mut h, PointerKind::Move, x as f32);
    }
    let got = ready(&mut h);
    assert_eq!(got.len(), 1, "{got:?}");
    let pts = got[0].1["pts"].as_array().expect("pts");
    let xs: Vec<i64> = pts.iter().map(|p| p[0].as_i64().unwrap()).collect();
    assert_eq!(xs, (11..60).collect::<Vec<i64>>());
    assert!(pts.iter().all(|p| p[1] == 40 && p[2].as_i64().is_some()));
    let end = pointer(&mut h, PointerKind::Up, 59.0);
    assert_eq!(end.last().unwrap().0, "dragend");
    assert!(end.last().unwrap().1["pts"].is_array());
}

/// With the device's times, a precise drag's steps are timed by them, and
/// a pen's pressures go with them.
#[test]
fn a_precise_drag_takes_the_device_time_and_pressure() {
    use hotty_blitz::pace::Meta;
    let mut h = host("drag path", "1");
    let mut at = |h: &mut Host, kind, x: f32, time: u32| {
        let fx = h.pointer("x", kind, x, 40.0, Mods::default());
        let meta = Meta {
            time: Some(time),
            pressure: Some(x / 100.0),
        };
        events(&h.pace_input(fx, meta))
    };
    at(&mut h, PointerKind::Move, 10.0, 1000);
    at(&mut h, PointerKind::Down, 10.0, 1000);
    // The first step starts the drag, which goes at once; the steps are held.
    at(&mut h, PointerKind::Move, 20.0, 1004);
    for (i, x) in (21..25).enumerate() {
        at(&mut h, PointerKind::Move, x as f32, 1005 + i as u32);
    }
    let got = ready(&mut h);
    assert_eq!(got.len(), 1, "{got:?}");
    let ts: Vec<i64> = got[0].1["pts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p[2].as_i64().unwrap())
        .collect();
    // Since the press at 1000, by the device's clock.
    assert_eq!(ts, vec![4, 5, 6, 7, 8]);
    let pr = got[0].1["pr"].as_array().expect("pr");
    assert_eq!(pr.len(), 5);
    assert!((pr[0].as_f64().unwrap() - 0.2).abs() < 1e-6);
}

#[test]
fn an_unpaced_surface_sends_every_move() {
    let mut h = host("drag", "0");
    pointer(&mut h, PointerKind::Move, 10.0);
    pointer(&mut h, PointerKind::Down, 10.0);
    let mut n = 0;
    for x in 11..60 {
        n += pointer(&mut h, PointerKind::Move, x as f32).len();
    }
    assert_eq!(n, 49);
}
