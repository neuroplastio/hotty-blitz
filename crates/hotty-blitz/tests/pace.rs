//! Paced events (SPEC §9.10): on a surface placed with pace=1, a drag's
//! moves are held while the program hasn't answered by `ack`, and go merged
//! at its answer: the last step, and every point for a precise drag.

mod common;
use common::body;
use hotty::Message;
use hotty::host::{Output, Splitter};
use hotty_blitz::{Config, Device, Effect, Host, Metrics, Phase, PointerInput};
use serde_json::Value;

fn cmd(pairs: &[(&str, &str)], payload: &str) -> Message {
    Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
}

/// A host with surface `x` paced or not, its window of rounds at one, and
/// how many events it sent `x`.
struct Paced {
    h: Host,
    sent: u64,
}

impl Paced {
    fn new(on: &str, paced: &str) -> Paced {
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
                r#"<style>body{{margin:0}} #c{{width:200px;height:80px}}</style><div id="c" data-on="{on}" data-steps="200 80"></div>"#
            ),
        ));
        h.handle(&cmd(
            &[
                ("a", "place"),
                ("s", "x"),
                ("c", "20"),
                ("r", "4"),
                ("pace", paced),
                ("q", "2"),
            ],
            "",
        ));
        h.render_dirty(&mut |_, _, _| {});
        Paced { h, sent: 0 }
    }

    fn events(&mut self, fx: &[Effect]) -> Vec<(String, Value)> {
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
        self.sent += out.len() as u64;
        out
    }

    fn input(&mut self, p: PointerInput) -> Vec<(String, Value)> {
        let fx = self.h.input(Some("x"), &p).effects;
        let fx = self.h.pace(fx);
        self.events(&fx)
    }

    fn pointer(&mut self, phase: Phase, x: f32) -> Vec<(String, Value)> {
        self.input(PointerInput {
            phase,
            x,
            y: 40.0,
            ..PointerInput::default()
        })
    }

    /// The program's answer to everything it heard, as an embedder passes
    /// the host's effects on: through `Host::pace`, which the released
    /// events go out by.
    fn ready(&mut self) -> Vec<(String, Value)> {
        let ack = self.sent.to_string();
        let fx = self
            .h
            .handle(&cmd(&[("a", "ready"), ("s", "x"), ("ack", &ack)], ""));
        let fx = self.h.pace(fx);
        self.events(&fx)
    }
}

/// After an answer, moves go out one round at a time: each answer sends
/// what came since, then holds again.
#[test]
fn every_answer_sends_what_came_since() {
    let mut p = Paced::new("drag", "1");
    p.pointer(Phase::Move, 10.0);
    p.pointer(Phase::Down, 10.0);
    for round in 0..5 {
        let base = 11 + round * 10;
        for x in base..base + 10 {
            p.pointer(Phase::Move, x as f32);
        }
        let got = p.ready();
        assert_eq!(got.len(), 1, "round {round}: {got:?}");
        assert_eq!(got[0].1["x"], base + 9, "round {round}");
    }
    // An answer to the last round leaves nothing out: the next move goes
    // at once.
    assert!(p.ready().is_empty());
    assert_eq!(p.pointer(Phase::Move, 70.0).len(), 1);
}

#[test]
fn a_coalesced_drag_sends_the_last_step_at_each_answer() {
    let mut p = Paced::new("drag", "1");
    p.pointer(Phase::Move, 10.0);
    let start = p.pointer(Phase::Down, 10.0);
    assert_eq!(start[0].0, "dragstart");
    // The dragstart is the round out: the moves wait for an answer.
    let mut sent = Vec::new();
    for x in 11..60 {
        sent.extend(p.pointer(Phase::Move, x as f32));
    }
    assert!(sent.is_empty(), "moves went before an answer: {sent:?}");
    let got = p.ready();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, "drag");
    assert_eq!(got[0].1["x"], 59);
    assert!(got[0].1.get("pts").is_none());
    // The end sends what is held first.
    for x in 60..70 {
        p.pointer(Phase::Move, x as f32);
    }
    let end = p.pointer(Phase::Up, 69.0);
    let kinds: Vec<_> = end.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(kinds, ["drag", "dragend"]);
}

#[test]
fn a_precise_drag_sends_every_point_with_its_time() {
    let mut p = Paced::new("drag path", "1");
    p.pointer(Phase::Move, 10.0);
    p.pointer(Phase::Down, 10.0);
    for x in 11..60 {
        p.pointer(Phase::Move, x as f32);
    }
    let got = p.ready();
    assert_eq!(got.len(), 1, "{got:?}");
    let pts = got[0].1["pts"].as_array().expect("pts");
    let xs: Vec<i64> = pts.iter().map(|p| p[0].as_i64().unwrap()).collect();
    assert_eq!(xs, (11..60).collect::<Vec<i64>>());
    assert!(pts.iter().all(|p| p[1] == 40 && p[2].as_i64().is_some()));
    let ms: Vec<i64> = pts.iter().map(|p| p[2].as_i64().unwrap()).collect();
    assert!(ms.windows(2).all(|w| w[0] <= w[1]), "{ms:?}");
    // A mouse's points have no pressure.
    assert!(got[0].1.get("pressure").is_none());
    // The release at the last move's step adds no point: the dragend has
    // none since the drag before it.
    let end = p.pointer(Phase::Up, 59.0);
    assert_eq!(end.last().unwrap().0, "dragend");
    assert!(end.last().unwrap().1.get("pts").is_none());
}

/// With the device's times, a precise drag's points are timed by them from
/// the press, and a pen's pressures go with them.
#[test]
fn a_precise_drag_takes_the_device_time_and_pressure() {
    let mut p = Paced::new("drag path", "1");
    let pen = |phase, x: f32, time: u32| PointerInput {
        device: Device::Pen,
        phase,
        x,
        y: 40.0,
        time: Some(time),
        pressure: Some(x / 100.0),
        ..PointerInput::default()
    };
    p.input(pen(Phase::Move, 10.0, 1000));
    p.input(pen(Phase::Down, 10.0, 1000));
    // The dragstart is out; the moves are held.
    p.input(pen(Phase::Move, 20.0, 1004));
    for (i, x) in (21..25).enumerate() {
        p.input(pen(Phase::Move, x as f32, 1005 + i as u32));
    }
    let got = p.ready();
    assert_eq!(got.len(), 1, "{got:?}");
    let ts: Vec<i64> = got[0].1["pts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p[2].as_i64().unwrap())
        .collect();
    // Since the press at 1000, by the device's clock.
    assert_eq!(ts, vec![4, 5, 6, 7, 8]);
    let pr = got[0].1["pressure"].as_array().expect("pressure");
    assert_eq!(pr.len(), 5);
    assert!((pr[0].as_f64().unwrap() - 0.2).abs() < 1e-6);
}

#[test]
fn an_unpaced_surface_sends_every_move() {
    let mut p = Paced::new("drag", "0");
    p.pointer(Phase::Move, 10.0);
    p.pointer(Phase::Down, 10.0);
    let mut n = 0;
    for x in 11..60 {
        n += p.pointer(Phase::Move, x as f32).len();
    }
    assert_eq!(n, 49);
}

/// An `ack` that is no count refuses the command: a placement with it is
/// not applied, and pacing stays off.
#[test]
fn a_malformed_ack_refuses_the_command() {
    let mut p = Paced::new("drag", "0");
    let fx = p.h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", "4"),
            ("pace", "1"),
            ("ack", "07"),
            ("q", "1"),
        ],
        "",
    ));
    let replies: Vec<String> = fx
        .iter()
        .filter_map(|e| match e {
            Effect::Reply(b) => Some(String::from_utf8_lossy(b).into_owned()),
            _ => None,
        })
        .collect();
    assert!(replies.iter().any(|r| r.contains("a=err")), "{replies:?}");
    p.pointer(Phase::Move, 10.0);
    p.pointer(Phase::Down, 10.0);
    assert_eq!(p.pointer(Phase::Move, 20.0).len(), 1);
}

/// What a paced surface holds goes before what the embedder writes to the
/// program's input itself.
#[test]
fn what_is_held_goes_before_the_programs_input() {
    let mut p = Paced::new("drag", "1");
    p.pointer(Phase::Move, 10.0);
    p.pointer(Phase::Down, 10.0);
    p.pointer(Phase::Move, 20.0);
    p.pointer(Phase::Move, 30.0);
    let fx = p.h.flush_held();
    let got = p.events(&fx);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].1["x"], 30);
    assert!(p.h.flush_held().is_empty());
}
