//! The pose a stage is in through gestures, and the host's handling of
//! stages, sources and cells. tests/motion.rs has what a program sees.

use super::*;
use crate::{
    Config, Damage, Frame,
    input::{Device, Phase, PinchInput, PinchPhase, PointerInput, ScrollInput, ScrollPhase},
};
use hotty::Message;
use serde_json::{Value, json};

fn send(h: &mut Host, fields: &[(&str, &str)], payload: &[u8]) {
    let cmd = Message::new(fields.iter().copied().collect(), payload.to_vec());
    let reply = h.handle(&cmd);
    for effect in reply {
        if let Effect::Reply(bytes) = effect {
            let wire = String::from_utf8_lossy(&bytes);
            assert!(!wire.contains("a=err"), "{wire}");
        }
    }
}
fn refused(h: &mut Host, fields: &[(&str, &str)], payload: &[u8]) {
    let cmd = Message::new(fields.iter().copied().collect(), payload.to_vec());
    let replies: String = h
        .handle(&cmd)
        .into_iter()
        .filter_map(|e| match e {
            Effect::Reply(b) => Some(String::from_utf8_lossy(&b).into_owned()),
            _ => None,
        })
        .collect();
    assert!(replies.contains("a=err"), "{fields:?}: {replies}");
}
/// A host in a 0.13 session at the home of the alternate screen, drawing
/// native cells.
fn host() -> Host {
    let mut h = Host::new(Config::default());
    h.set_native_cells(true);
    h.set_screen(true);
    h.set_cursor(0, 0);
    send(&mut h, &[("a", "q"), ("v", "0.13")], b"");
    h
}
const STAGE: [(&str, &str); 6] = [
    ("a", "place"),
    ("s", "stage"),
    ("c", "10"),
    ("r", "4"),
    ("C", "1"),
    ("motion", "1"),
];
fn body(v: &Value) -> Vec<u8> {
    rmp_serde::to_vec_named(v).unwrap()
}
/// The stage's document and one source of it, all red.
fn sources(h: &mut Host) {
    send(h, &[("a", "doc"), ("s", "stage")], b"<body></body>");
    send(
        h,
        &[
            ("a", "doc"),
            ("s", "ink"),
            ("source", "stage"),
            ("c", "5"),
            ("r", "2"),
        ],
        b"<div style='background:red;width:100vw;height:100vh'></div>",
    );
}
fn plan() -> Value {
    json!({"rev":1,"views":[
        {"id":"a","src":"ink","r":[0,0,50,30],"hit":{"left":"next","tap":"open"}},
        {"id":"b","src":"ink","r":[65,5,20,20],"clip":[70,0,10,30]}
    ],"routes":{"next":{"views":[{"id":"a","src":"ink","r":[40.5,20,50,30]}],"shift":[-90,0],"distance":40,"threshold":15}}})
}
fn stage() -> Stage {
    let mut s = Stage {
        scale: 1.,
        ..Default::default()
    };
    s.install(
        serde_json::from_value(plan()).unwrap(),
        false,
        [0, 0, 10, 4],
    );
    s
}
fn pointer(x: f32, phase: Phase) -> PointerInput {
    PointerInput {
        device: Device::Mouse,
        phase,
        x,
        y: 10.,
        ..Default::default()
    }
}
#[test]
fn inert_copy_clips_and_has_no_hit_or_own_placement() {
    let mut h = host();
    sources(&mut h);
    send(&mut h, &STAGE, &body(&plan()));
    h.render_dirty(&mut |n, f, _| {
        assert_eq!(n, "stage");
        let red = |x: usize| f.rgba[4 * (10 * f.width as usize + x)];
        assert_eq!((red(10), red(66), red(75), red(83)), (255, 0, 255, 0));
    });
    assert!(!h.has_dirty());
    assert!(h.placement("ink").is_none());
    assert!(
        h.input(Some("stage"), &pointer(73., Phase::Down))
            .effects
            .is_empty()
    );
    assert!(
        h.input(Some("stage"), &pointer(73., Phase::Up))
            .effects
            .is_empty()
    );
    h.reset();
    assert!(h.frame("stage").is_none());
}
#[test]
fn scrub_reverses_and_settles_without_round_trips() {
    let mut s = stage();
    s.pointer(&pointer(35., Phase::Down));
    assert!(s.pointer(&pointer(15., Phase::Move)).is_none());
    assert_eq!(s.pose.iter().find(|v| v.id == "a").unwrap().r[0], 20.25);
    assert!(s.pointer(&pointer(31., Phase::Up)).is_none());
    let f = s.flight.as_ref().unwrap();
    assert_eq!(f.at(f.start + Duration::from_secs(1)).0[0].r[0], 0.);
    s.advance(
        Instant::now() + Duration::from_secs(1),
        Duration::from_millis(16),
        false,
    );
    s.pointer(&pointer(35., Phase::Down));
    let result = s.pointer(&pointer(15., Phase::Up)).unwrap();
    assert_eq!(result.action, "next");
    let f = s.flight.as_ref().unwrap();
    assert_eq!(
        f.at(f.start).0.iter().find(|v| v.id == "a").unwrap().r[0],
        20.25
    );
    let done = f.start + Duration::from_secs(1);
    assert_eq!(
        s.advance(done, Duration::from_millis(16), false)[0].view.r[0],
        40.5
    );
    assert_eq!(s.pending, "next");
    assert_eq!(s.pose[0].r[0], 40.5);
    assert!(s.due.is_none());
}
#[test]
fn wheel_axis_is_latched_and_tail_cannot_start_a_second_visit() {
    let mut s = stage();
    let scroll = ScrollInput {
        x: 20.,
        y: 10.,
        precise: true,
        ..Default::default()
    };
    assert!(s.wheel(&scroll, (10., 0.), false).is_none());
    assert!(s.wheel(&scroll, (10., 20.), false).is_none());
    assert_eq!(s.pose.iter().find(|v| v.id == "a").unwrap().r[0], 20.25);
    assert_eq!(
        s.rest_wheel(Instant::now() + Duration::from_secs(1))
            .unwrap()
            .action,
        "next"
    );
    assert!(
        s.rest_wheel(Instant::now() + Duration::from_secs(2))
            .is_none()
    );
}
#[test]
fn camera_zoom_and_cancel_keep_coordinates() {
    let mut s = stage();
    s.plan.camera = Some([0., 0., 1.]);
    s.plan.views[0].world = true;
    s.wheel(
        &ScrollInput {
            x: 10.,
            y: 10.,
            ..Default::default()
        },
        (0., -12.),
        false,
    );
    let [x, y, k] = s.plan.camera.unwrap();
    assert!(k > 1.);
    assert!((x + 10. * k - 10.).abs() < 0.001 && (y + 10. * k - 10.).abs() < 0.001);
    assert!(
        s.wheel(
            &ScrollInput {
                x: 99.,
                y: 90.,
                ..Default::default()
            },
            (0., -130.),
            false
        )
        .is_none()
    );
    assert_eq!(s.plan.camera.unwrap()[2], 1.5);
}
#[test]
fn second_touch_takes_over_and_cancel_restores_the_original_pose() {
    let mut s = stage();
    s.plan.reveal = "next".into();
    let touch = |id, x, phase| PointerInput {
        id,
        device: Device::Touch,
        ..pointer(x, phase)
    };
    s.pointer(&touch(1, 35., Phase::Down));
    s.pointer(&touch(1, 15., Phase::Move));
    assert!(s.scrubbed.is_some());
    s.pointer(&touch(2, 65., Phase::Down));
    assert!(s.drag.is_none() && s.pinch.is_some());
    s.pointer(&touch(2, 45., Phase::Move));
    assert!(s.scrubbed.is_some());
    assert!(s.pointer(&touch(2, 45., Phase::Cancel)).is_none());
    assert!(s.pointer(&touch(1, 15., Phase::Up)).is_none());
    let pose = s.advance(
        Instant::now() + Duration::from_secs(1),
        Duration::from_millis(16),
        false,
    );
    assert_eq!(pose[0].view.r[0], 0.);
    assert!(s.pending.is_empty());
}
#[test]
fn reduced_motion_commits_without_tweening() {
    let mut s = stage();
    s.reduced = true;
    s.pointer(&pointer(35., Phase::Down));
    s.pointer(&pointer(15., Phase::Move));
    assert_eq!(s.pose[0].r[0], 0.);
    assert!(s.pointer(&pointer(15., Phase::Up)).is_some());
    assert!(s.flight.is_none());
    assert_eq!(s.pose[0].r[0], 40.5);
}
#[test]
fn cells_move_as_they_were_and_are_live_again_at_rest() {
    let mut value = plan();
    value["views"][0] = json!({"id":"a","cells":"grid","hit":{"left":"next"}});
    let mut p = Plan::read(&body(&value), true).unwrap();
    p.bind(Some([0, 0, 5, 2]), |_| None, (10, 4), (10., 15.))
        .unwrap();
    let mut s = Stage {
        scale: 1.,
        ..Default::default()
    };
    s.install(p, false, [0, 0, 10, 4]);
    assert!(s.live_cell_at([20., 10.]));
    s.pointer(&pointer(35., Phase::Down));
    s.pointer(&pointer(15., Phase::Move));
    assert!(!s.live_cell_at([30., 15.]));
    let moving = s.pose.iter().find(|v| v.grid.is_some()).unwrap();
    assert_eq!(moving.r, [20.25, 10., 50., 30.]);
    assert_eq!(moving.grid, Some([0, 0, 5, 2]));
    s.pointer(&pointer(15., Phase::Cancel));
    s.advance(
        Instant::now() + Duration::from_secs(1),
        Duration::from_millis(16),
        false,
    );
    assert!(s.live_cell_at([20., 10.]));
}
#[test]
fn cells_give_way_to_a_prepared_view_and_go_all_the_way_without_one() {
    for (src, late) in [("ink", false), ("", true)] {
        let mut value = plan();
        value["views"][0] = json!({"id":"a","cells":"grid","hit":{"left":"next"}});
        value["routes"]["next"]["views"][0]["src"] = json!(src);
        let mut p = Plan::read(&body(&value), true).unwrap();
        p.bind(Some([0, 0, 5, 2]), |_| None, (10, 4), (10., 15.))
            .unwrap();
        let mut s = Stage {
            scale: 1.,
            ..Default::default()
        };
        s.install(p, false, [0, 0, 10, 4]);
        let shows = |s: &Stage| s.pose.iter().any(|v| v.grid.is_some());
        s.scrub("next", 0.6);
        assert!(shows(&s));
        s.scrub("next", 0.7);
        assert_eq!(shows(&s), late, "{src:?}");
        s.scrub("next", 1.);
        assert_eq!(shows(&s), late, "{src:?}");
        s.scrub("next", 0.6);
        assert!(shows(&s));
    }
}
#[test]
fn a_stage_has_a_hole_for_its_cells_and_covers_the_rest_of_the_screen() {
    let mut h = host();
    sources(&mut h);
    send(&mut h, &[("a", "cells"), ("s", "grid")], b"");
    let m = h.config.metrics;
    let (cw, ch) = crate::css_cell(&m);
    h.set_cursor(2, 1);
    send(
        &mut h,
        &[
            ("a", "place"),
            ("s", "grid"),
            ("c", "5"),
            ("r", "2"),
            ("C", "1"),
        ],
        b"",
    );
    h.set_cursor(0, 0);
    let view = |r: [f32; 4]| json!({"rev":1,"views":[{"id":"t","cells":"grid","src":"ink","r":r}]});
    refused(
        &mut h,
        &STAGE,
        &body(&view([2. * cw + 0.6, ch, 5. * cw, 2. * ch])),
    );
    send(
        &mut h,
        &STAGE,
        &body(&view([2. * cw + 0.4, ch, 5. * cw, 2. * ch])),
    );
    let frame = |h: &mut Host| {
        let mut poses = Vec::new();
        let mut alpha = Vec::new();
        h.render_dirty_feedback(
            &mut |_, f: &Frame, _: &Damage| {
                for c in [1, 3] {
                    let x = c * m.cell_w + 1;
                    let at = 4 * ((m.cell_h + 1) * f.width + x) as usize;
                    alpha.push((f.rgba[at], f.rgba[at + 3]));
                }
            },
            &mut |_, _| false,
            None,
            &mut |p| poses.push((p.source, p.dest, p.live)),
        );
        (poses, alpha)
    };
    let (poses, alpha) = frame(&mut h);
    let at = [2 * m.cell_w, m.cell_h, 5 * m.cell_w, 2 * m.cell_h];
    assert_eq!(poses, [(at, at.map(|n| n as f32), true)]);
    let bg = h.config.theme.bg.0;
    assert_eq!(alpha, [(bg, 255), (0, 0)]);
    let on = |x: u32| (x * m.cell_w + 1) as f32;
    assert!(!h.takes_pointer("stage", on(3), m.cell_h as f32 + 1.));
    assert!(h.takes_pointer("stage", on(1), m.cell_h as f32 + 1.));
    // Hidden, they are let go of, and the view shows its document.
    send(&mut h, &[("a", "hide"), ("s", "grid")], b"");
    let (poses, alpha) = frame(&mut h);
    assert!(poses.is_empty());
    assert_eq!(alpha, [(0, 0), (255, 255)]);
    assert!(h.takes_pointer("stage", on(3), m.cell_h as f32 + 1.));
}
#[test]
fn parts_of_one_grid_move_apart_and_return_live() {
    let cell = (10., 15.);
    let value = json!({"rev":1,"views":[
        {"id":"parent","cells":"grid","part":[0,0,4,2]},
        {"id":"child","cells":"grid","part":[4,0,6,2]}],
      "routes":{"next":{"views":[
        {"id":"parent","r":[-20,0,40,30],"alpha":0.5},
        {"id":"child","r":[10,0,60,30],"clip":[10,0,90,30]}]}}});
    let mut p = Plan::read(&body(&value), true).unwrap();
    p.bind(Some([2, 1, 10, 2]), |_| None, (12, 4), cell)
        .unwrap();
    let mut s = Stage {
        scale: 1.,
        ..Default::default()
    };
    s.install(p, false, [0, 0, 10, 4]);
    let m = crate::Metrics {
        cell_w: 10,
        cell_h: 15,
        scale: 1.,
    };
    let sources = |s: &Stage| -> Vec<_> {
        s.pose
            .iter()
            .filter_map(|v| s.cell_pose(v, &m))
            .map(|p| (p.source, p.live))
            .collect()
    };
    let (parent, child) = ([20, 15, 40, 30], [60, 15, 60, 30]);
    assert_eq!(sources(&s), [(parent, true), (child, true)]);
    assert_eq!(s.pose[1].r, [60., 15., 60., 30.]);
    s.scrub("next", 0.8);
    assert_eq!(sources(&s), [(parent, false), (child, false)]);
    assert!((s.pose[0].alpha - 0.6).abs() < 1e-5);
    assert!(s.pose[1].clip.is_some());
    for part in [json!([4, 0, 7, 2]), json!([0, 0, 0, 2])] {
        let mut value = value.clone();
        value["views"][1]["part"] = part;
        let mut p = Plan::read(&body(&value), true).unwrap();
        assert!(
            p.bind(Some([2, 1, 10, 2]), |_| None, (12, 4), cell)
                .is_err()
        );
    }
}
#[test]
fn only_a_session_that_asked_for_0_13_has_motion() {
    let mut h = host();
    sources(&mut h);
    send(&mut h, &STAGE, &body(&plan()));
    assert!(h.surfaces["stage"].motion.is_some());
    // Asked again for less, it ends, and so does a reset's session.
    send(&mut h, &[("a", "q"), ("v", "0.12")], b"");
    assert!(h.surfaces["stage"].motion.is_none());
    assert!(!h.has_motion() && !h.has_cells());
    refused(&mut h, &[("a", "cells"), ("s", "grid")], b"");
    send(&mut h, &[("a", "q"), ("v", "0.13")], b"");
    assert!(h.has_motion() && h.has_cells());
    h.reset();
    assert!(!h.has_motion());
    // Turned off, nothing is said of it, and placements go on.
    let mut h = host();
    h.motion = false;
    assert!(
        !h.snapshot()
            .features
            .iter()
            .any(|f| *f == "motion" || *f == "cells")
    );
    send(&mut h, &[("a", "doc"), ("s", "stage")], b"<p>x</p>");
    send(&mut h, &STAGE, &body(&plan()));
    assert!(h.surfaces["stage"].placed && h.surfaces["stage"].motion.is_none());
}
#[test]
fn one_stage_at_the_home_of_the_alternate_screen() {
    let mut h = host();
    sources(&mut h);
    send(&mut h, &[("a", "doc"), ("s", "other")], b"");
    h.set_cursor(0, 1);
    refused(&mut h, &STAGE, &body(&plan()));
    h.set_cursor(0, 0);
    h.set_screen(false);
    refused(&mut h, &STAGE, &body(&plan()));
    h.set_screen(true);
    send(&mut h, &STAGE, &body(&plan()));
    let mut second = STAGE;
    second[1].1 = "other";
    refused(&mut h, &second, &body(&json!({"rev":1,"views":[]})));
    // A source is never placed itself.
    refused(
        &mut h,
        &[("a", "place"), ("s", "ink"), ("c", "5"), ("r", "2")],
        b"",
    );
    // Placed plainly it is a stage no more, and starts over as one.
    send(&mut h, &STAGE[..5], b"");
    assert!(h.surfaces["stage"].motion.is_none());
    send(&mut h, &STAGE, &body(&plan()));
    // A new document of the stage has no sources.
    send(&mut h, &[("a", "doc"), ("s", "stage")], b"");
    refused(&mut h, &STAGE, &body(&plan()));
}
#[test]
fn a_plan_is_the_maps_it_is_and_in_range() {
    let ok = json!({"rev":1,"views":[{"id":"a","r":[0,0.5,1,1]}]});
    assert!(Plan::read(&body(&ok), true).is_ok());
    let mut trailing = body(&ok);
    trailing.push(0xc0);
    assert!(Plan::read(&trailing, true).is_err());
    let view = |v: Value| json!({"rev":1,"views":[v]});
    for value in [
        json!({"rev":0,"views":[]}),
        json!({"rev":1.5,"views":[]}),
        json!({"rev":1}),
        json!([1, []]),
        json!({"rev":1,"views":[],"ms":2001}),
        json!({"rev":1,"views":[],"ack":null}),
        json!({"rev":1,"views":[],"camera":[0,0,2]}),
        json!({"rev":1,"views":[{"id":"a","r":[0,0,1,1]},{"id":"a","r":[1,1,2,2]}]}),
        json!({"rev":1,"views":[{"id":"a","cells":"g"},{"id":"b","cells":"g"}]}),
        json!({"rev":1,"views":[],"routes":{"x":{"views":[{"id":"a","cells":"g"}]}}}),
        json!({"rev":1,"views":[],"routes":{"x":{"views":[],"distance":-1}}}),
        json!({"rev":1,"views":[],"routes":{"x":{"views":[],"threshold":-1}}}),
        view(json!(["a"])),
        view(json!({"id":"a"})),
        view(json!({"id":"a","r":[0,0,1,-1]})),
        view(json!({"id":"a","r":[0,0,1]})),
        view(json!({"id":"a","r":[0,0,1,1],"world":true})),
        view(json!({"id":"a","r":[0,0,1,1],"alpha":1.1})),
        view(json!({"id":"a","cells":[0,0,1,1],"r":[0,0,1,1]})),
        view(json!({"id":"a","cells":"g","alpha":0.5})),
        view(json!({"id":"a","cells":"g","clip":[0,0,1,1]})),
        view(json!({"id":"a","cells":"g","scroll":"s"})),
    ] {
        assert!(Plan::read(&body(&value), true).is_err(), "{value}");
    }
    let route: Plan = Plan::read(
        &body(&json!({"rev":1,"views":[],"routes":{"x":{"views":[]}}})),
        true,
    )
    .unwrap();
    let r = &route.routes["x"];
    assert_eq!((route.ms, r.distance, r.threshold), (300, 140., 42.));
}
/// A click is the primary button's (SPEC §9), so the middle one's press
/// and release activate nothing. Its drag moves the world as any does.
#[test]
fn only_the_primary_button_taps() {
    let mut s = stage();
    let middle = |phase, x| PointerInput {
        button: 1,
        ..pointer(x, phase)
    };
    assert!(s.pointer(&middle(Phase::Down, 10.)).is_none());
    assert!(s.pointer(&middle(Phase::Up, 10.)).is_none());
    let out = [Phase::Down, Phase::Up].map(|phase| s.pointer(&pointer(10., phase)));
    assert_eq!(out[1].as_ref().map(|o| o.action.as_str()), Some("open"));

    let mut s = stage();
    s.plan.camera = Some([0., 0., 1.]);
    s.plan.views[0].world = true;
    s.pointer(&middle(Phase::Down, 10.));
    s.pointer(&middle(Phase::Move, 30.));
    assert!(s.pointer(&middle(Phase::Up, 30.)).is_none());
    assert_eq!(s.plan.camera.unwrap()[0], 20.);
}

/// A press with Alt held is the program's for a mouse and a pen only (SPEC
/// §9.2): a finger's tap and its drag stay the stage's.
#[test]
fn a_finger_with_alt_held_stays_the_stages() {
    let alt = |device, phase, x| PointerInput {
        device,
        mods: crate::input::Mods {
            alt: true,
            ..Default::default()
        },
        ..pointer(x, phase)
    };
    for device in [Device::Mouse, Device::Pen] {
        let mut s = stage();
        let out = [Phase::Down, Phase::Up].map(|phase| s.pointer(&alt(device, phase, 10.)));
        assert!(out.iter().all(Option::is_none), "{device:?}");
    }
    let mut s = stage();
    let out = [Phase::Down, Phase::Up].map(|phase| s.pointer(&alt(Device::Touch, phase, 10.)));
    assert_eq!(out[1].as_ref().map(|o| o.action.as_str()), Some("open"));

    let mut s = stage();
    s.plan.camera = Some([0., 0., 1.]);
    s.plan.views[0].world = true;
    s.pointer(&alt(Device::Touch, Phase::Down, 10.));
    s.pointer(&alt(Device::Touch, Phase::Move, 30.));
    s.pointer(&alt(Device::Touch, Phase::Up, 30.));
    assert_eq!(s.plan.camera.unwrap()[0], 20.);
}

#[test]
fn every_commit_holds_the_stage_until_the_programs_answer() {
    let plan = |rev: i64, ack: &str| -> Plan {
        Plan::read(
            &body(&json!({"rev":rev,"ms":0,"ack":ack,"views":[
            {"id":"a","src":"ink","r":[0,0,50,30],"hit":{"tap":"open"}},
            {"id":"d","r":[60,0,10,40],"hit":{"resize":"size"}},
            {"id":"b","src":"ink","r":[80,0,20,30],"hit":{"reorder":"b"}},
            {"id":"c","src":"ink","r":[120,0,20,30],"hit":{"reorder":"c"}}
        ],"routes":{"sizeR":{"views":[{"id":"a","src":"ink","r":[0,0,80,30]}]}}})),
            true,
        )
        .unwrap()
    };
    let mut s = Stage {
        scale: 1.,
        ..Default::default()
    };
    s.install(plan(1, ""), false, [0; 4]);
    let drag = |s: &mut Stage, from: f32, to: f32, hold: bool| {
        let mut finger = pointer(from, Phase::Down);
        if hold {
            finger.device = Device::Touch;
        }
        let at = |phase, x| PointerInput { phase, x, ..finger };
        assert!(s.pointer(&at(Phase::Down, from)).is_none());
        if hold {
            assert!(s.pointer(&at(Phase::Hold, from)).is_none());
        }
        s.pointer(&at(Phase::Move, to));
        s.pointer(&at(Phase::Up, to))
    };
    // A tap and a drop with no route, and a divider, whose routes have
    // other names.
    for (i, (action, from, to, hold, drop)) in [
        ("open", 10., 10., false, ""),
        ("size", 65., 100., false, ""),
        ("b", 85., 130., true, "c"),
    ]
    .into_iter()
    .enumerate()
    {
        let out = drag(&mut s, from, to, hold).expect(action);
        assert_eq!((out.action.as_str(), out.drop.as_str()), (action, drop));
        assert!(drag(&mut s, 10., 10., false).is_none(), "after {action}");
        // Declined as well as done, the answer lets go.
        let ack = if i % 2 == 0 { action } else { "" };
        s.install(plan(i as i64 + 2, ack), false, [0; 4]);
    }
    assert!(drag(&mut s, 10., 10., false).is_some());
}

#[test]
fn retained_stage_reuses_a_source_and_recovers_a_complete_frame() {
    use crate::surface::feedback_layers::LayerContent;
    let mut h = host();
    h.scene_layers = true;
    sources(&mut h);
    send(&mut h, &STAGE, &body(&plan()));
    h.render_dirty(&mut |_, _, _| {});
    let mut prior = None;
    for accept in [true, true, false] {
        h.surfaces.get_mut("stage").unwrap().set_dirty();
        let mut presented = false;
        let mut flat = false;
        h.render_dirty_feedback(
            &mut |_, frame, _| {
                flat = true;
                let at = |x: usize| frame.rgba[4 * (frame.width as usize * 10 + x)];
                assert_eq!((at(10), at(66), at(75), at(83)), (255, 0, 255, 0));
            },
            &mut |_, _| false,
            Some(&mut |name, u| {
                assert_eq!(name, "stage");
                let LayerContent::Views { draws, ground, .. } = u.content else {
                    panic!()
                };
                assert_eq!(ground, [0; 4]);
                assert_eq!(draws.len(), 2);
                assert_eq!(draws[0].key, draws[1].key);
                assert!(std::ptr::eq(
                    draws[0].frame.unwrap(),
                    draws[1].frame.unwrap()
                ));
                assert_eq!(draws[1].clip.x, 70);
                assert_eq!(draws[1].clip.w, 10);
                let current = (
                    u.generation,
                    draws[0].key,
                    draws[0].frame.unwrap().generation,
                );
                if let Some(old) = prior {
                    assert_eq!(old, current);
                }
                prior = Some(current);
                presented = true;
                accept
            }),
            &mut |_| panic!(),
        );
        assert!(presented);
        assert_ne!(flat, accept);
    }
    assert_eq!(h.surfaces["stage"].motion.as_ref().unwrap().retained, 0);
}
/// A move shows a held surface as it was, although the same batch replaced
/// it, and the new one once it is there.
#[test]
fn a_held_surface_moves_as_it_was_and_is_live_again_at_rest() {
    let fill = |c: &str| {
        format!("<div style='width:100vw;height:100vh;background:{c}'></div>").into_bytes()
    };
    let place = |s| {
        [
            ("a", "place"),
            ("s", s),
            ("c", "10"),
            ("r", "1"),
            ("C", "1"),
        ]
    };
    const STAGE: [(&str, &str); 7] = [
        ("a", "place"),
        ("s", "stage"),
        ("c", "10"),
        ("r", "4"),
        ("C", "1"),
        ("motion", "1"),
        ("z", "1"),
    ];
    let mut h = host();
    h.set_parts(Some((20, 10)));
    let m = h.config.metrics;
    let (cw, ch) = crate::css_cell(&m);
    send(&mut h, &[("a", "doc"), ("s", "stage")], b"<body></body>");
    send(&mut h, &[("a", "cells"), ("s", "grid")], b"");
    send(&mut h, &place("grid"), b"");
    send(&mut h, &[("a", "doc"), ("s", "head")], &fill("#ff0000"));
    send(&mut h, &place("head"), b"");
    let at = |rev: u32, ms: u32, views: Value| body(&json!({"rev":rev,"ms":ms,"views":views}));
    let rest = json!([{"id":"cells","cells":"grid"},{"id":"head","held":"head","part":[5,0,5,1]}]);
    send(&mut h, &STAGE, &at(1, 0, rest.clone()));
    let mut frame = Vec::new();
    let mut draw = |h: &mut Host| {
        h.render_dirty(&mut |n: &str, f: &Frame, _: &Damage| {
            if n == "stage" {
                frame.clone_from(&f.rgba);
            }
        });
        let i = |c: u32| ((c * m.cell_w + m.cell_w / 2) * 4) as usize;
        let px = |c: u32| -> [u8; 4] { frame[i(c)..i(c) + 4].try_into().unwrap() };
        (px(1), px(7))
    };
    draw(&mut h);
    assert_eq!(draw(&mut h).1, [0; 4], "a hole at rest");
    assert!(
        h.surfaces["stage"]
            .motion
            .as_ref()
            .unwrap()
            .live_cell_at([6. * cw, 1.])
    );
    // Replaced and on its way in one batch: still red, and moved.
    send(&mut h, &[("a", "doc"), ("s", "head")], &fill("#0000ff"));
    let there = json!([{"id":"cells","r":[0,0,1,1]},{"id":"head","r":[0,0,5. * cw,ch]}]);
    send(&mut h, &STAGE, &at(2, 1, there));
    std::thread::sleep(Duration::from_millis(3));
    let stage = h
        .surfaces
        .get_mut("stage")
        .unwrap()
        .motion
        .as_mut()
        .unwrap();
    assert_eq!(stage.pictures.len(), 1);
    stage.flight.as_mut().unwrap().seconds = 1e6;
    let f = stage.flight.as_mut().unwrap();
    f.range = [0.99, 0.99];
    assert_eq!(draw(&mut h).0, [255, 0, 0, 255]);
    // Back at rest, it is live, with nothing kept.
    send(&mut h, &STAGE, &at(3, 0, rest));
    assert_eq!(draw(&mut h).1, [0; 4]);
    assert!(
        h.surfaces["stage"]
            .motion
            .as_ref()
            .unwrap()
            .pictures
            .is_empty()
    );
    for part in [json!([5, 0, 6, 1]), json!([0, 1, 5, 1])] {
        refused(
            &mut h,
            &STAGE,
            &at(4, 0, json!([{"id":"head","held":"head","part":part}])),
        );
    }
    refused(
        &mut h,
        &STAGE,
        &at(4, 0, json!([{"id":"head","held":"none"}])),
    );
    // One that the stage's ground cannot hide.
    refused(
        &mut h,
        &STAGE[..6],
        &at(4, 0, json!([{"id":"head","held":"head"}])),
    );
}

/// What the terminal is given to draw, in order: for cells the picture (0 is
/// what is there now) and where of the screen, else the texture's key.
#[derive(Debug, PartialEq, Clone)]
struct Drawn {
    key: u64,
    shot: u64,
    cells: [u32; 4],
    dest: [f32; 4],
    clip: [u32; 4],
    alpha: f32,
    /// Its picture has pixels.
    filled: bool,
}

/// A host whose terminal draws `parts` on a screen of 20 by 10 cells.
fn parts_host() -> Host {
    let mut h = host();
    h.scene_layers = true;
    h.set_parts(Some((20, 10)));
    h
}

fn drawn(h: &mut Host) -> Vec<Drawn> {
    use crate::surface::feedback_layers::{LayerContent, LayerUpdate};
    let mut out = Vec::new();
    h.render_dirty_feedback(
        &mut |_, _, _| {},
        &mut |_, _| false,
        Some(&mut |_: &str, u: LayerUpdate<'_>| {
            if let LayerContent::Views { draws, .. } = &u.content {
                out = draws
                    .iter()
                    .map(|d| Drawn {
                        key: d.key,
                        shot: d.shot,
                        cells: d.cells,
                        dest: d.dest,
                        clip: [d.clip.x, d.clip.y, d.clip.w, d.clip.h],
                        alpha: d.alpha,
                        filled: d.frame.is_some_and(|f| f.width > 0 && f.height > 0),
                    })
                    .collect();
            }
            true
        }),
        &mut |_| {},
    );
    out
}

/// Holds the move of the stage at `p` of its progress.
fn hold(h: &mut Host, p: f32) {
    let s = h.surfaces.get_mut("stage").unwrap();
    let f = s.motion.as_mut().unwrap().flight.as_mut().unwrap();
    f.seconds = 1e6;
    f.range = [p, p];
}

fn stage_at(at: (u16, u16), h: &mut Host, rev: u32, plan: Value) {
    let mut plan = plan;
    plan["rev"] = json!(rev);
    h.set_cursor(at.0, at.1);
    let cmd = [
        ("a", "place"),
        ("s", "stage"),
        ("c", "10"),
        ("r", "4"),
        ("C", "1"),
        ("motion", "1"),
        ("z", "1"),
    ];
    send(h, &cmd, &body(&plan));
}

fn cells_at(at: (u16, u16), h: &mut Host) {
    send(h, &[("a", "doc"), ("s", "stage")], b"<body></body>");
    send(h, &[("a", "cells"), ("s", "grid")], b"");
    h.set_cursor(at.0, at.1);
    let cmd = [
        ("a", "place"),
        ("s", "grid"),
        ("c", "10"),
        ("r", "4"),
        ("C", "1"),
    ];
    send(h, &cmd, b"");
}

/// The stage is a work area away from the home of the screen, and its cells
/// are counted from its own corner.
#[test]
fn a_stage_in_a_work_area_moves_parts_and_brings_in_live_cells() {
    let mut h = parts_host();
    let m = h.config.metrics;
    let (cw, ch) = (m.cell_w as f32, m.cell_h as f32);
    let (css_w, _) = crate::css_cell(&m);
    cells_at((5, 3), &mut h);
    let two = json!({"ms":0,"views":[
        {"id":"left","cells":"grid","part":[0,0,5,4]},
        {"id":"right","cells":"grid","part":[5,0,5,4]}]});
    stage_at((5, 3), &mut h, 1, two.clone());
    drawn(&mut h);
    // The right pane takes all of it, at the size its picture has.
    stage_at(
        (5, 3),
        &mut h,
        2,
        json!({"shift":[-5. * css_w,0],"views":[
            {"id":"right","cells":"grid","part":[0,0,10,4],"pin":"tl"}]}),
    );
    hold(&mut h, 0.5);
    let d = drawn(&mut h);
    let near = |a: f32, b: f32| assert!((a - b).abs() < 0.6, "{a} {b} in {d:?}");
    let part = |x: u32| [x * m.cell_w, 0, 5 * m.cell_w, 4 * m.cell_h];
    let cells: Vec<_> = d.iter().filter(|d| d.key == 0).collect();
    assert_eq!(cells.len(), 2);
    assert!(cells[0].shot != 0 && cells[0].shot == cells[1].shot);
    assert_eq!([cells[0].cells, cells[1].cells], [part(0), part(5)]);
    near(cells[0].dest[0], -2.5 * cw);
    near(cells[1].dest[0], 2.5 * cw);
    near(cells[1].dest[2], 5. * cw);
    near(cells[1].dest[3], 4. * ch);
    // What it doesn't fill is the terminal's ground.
    let margin = d.iter().find(|d| d.key >> 62 == 1).unwrap();
    near(margin.clip[0] as f32, 7.5 * cw);
    near(margin.clip[2] as f32, 2.5 * cw);
    // The pointer goes where it will once the move has landed.
    let to_cells = |h: &mut Host| !h.takes_pointer("stage", 9.5 * cw, 1.);
    assert!(to_cells(&mut h));
    // Turned back half way: from the same picture, and the pane that comes
    // back now is one that left with it.
    let old = cells[0].shot;
    stage_at((5, 3), &mut h, 3, {
        let mut back = two.clone();
        back["ms"] = json!(300);
        back
    });
    hold(&mut h, 0.1);
    let d = drawn(&mut h);
    let shots: Vec<_> = d.iter().filter(|d| d.key == 0).map(|d| d.shot).collect();
    assert_eq!(shots, [old, old]);

    // A pane that comes in shows its part as it is now, on its way.
    stage_at((5, 3), &mut h, 4, json!({"ms":0,"views":two["views"]}));
    drawn(&mut h);
    stage_at(
        (5, 3),
        &mut h,
        5,
        json!({"via":{"views":[
            {"id":"left","r":[-50,0,50,60],"when":[0.5,1]},
            {"id":"right","r":[0,0,50,60],"alpha":0},
            {"id":"new","cells":"grid","part":[0,0,10,4],"from":{"r":[10. * css_w,0,10. * css_w,60]}}]},
          "views":[{"id":"new","cells":"grid","part":[0,0,10,4]}]}),
    );
    hold(&mut h, 0.4);
    let d = drawn(&mut h);
    let near = |a: f32, b: f32| assert!((a - b).abs() < 0.6, "{a} {b} in {d:?}");
    let shown: Vec<_> = d.iter().filter(|d| d.alpha > 0.).collect();
    assert_eq!(shown.len(), 3);
    near(shown[0].dest[0], 0.);
    assert!(shown[0].shot != 0 && shown[0].shot != old);
    assert!((shown[1].alpha - 0.6).abs() < 1e-3);
    assert_eq!(shown[2].shot, 0);
    near(shown[2].dest[0], 6. * cw);
    // Changed again while it came: what it showed is a picture now.
    stage_at((5, 3), &mut h, 6, json!({"views":two["views"]}));
    hold(&mut h, 0.2);
    let d = drawn(&mut h);
    let came = d.iter().find(|d| d.cells[2] == 10 * m.cell_w).unwrap();
    assert!(came.shot != 0);
    // Another area ends a move at once.
    stage_at((4, 3), &mut h, 7, json!({"views":[]}));
    assert!(h.surfaces["stage"].motion.as_ref().unwrap().live());
}

#[test]
fn a_part_lies_in_its_stage_and_the_stage_on_the_screen() {
    let mut h = parts_host();
    cells_at((5, 3), &mut h);
    let view = json!([{"id":"a","cells":"grid","part":[0,0,5,4]}]);
    let place = |h: &mut Host, at: (u16, u16), rev: u32, views: &Value| {
        h.set_cursor(at.0, at.1);
        let cmd = [
            ("a", "place"),
            ("s", "stage"),
            ("c", "10"),
            ("r", "4"),
            ("C", "1"),
            ("motion", "1"),
        ];
        refused(h, &cmd, &body(&json!({"rev":rev,"views":views})));
    };
    place(&mut h, (11, 3), 1, &view);
    place(&mut h, (5, 7), 1, &view);
    place(&mut h, (6, 3), 1, &view);
    for bad in [
        json!([{"id":"a","cells":"grid","part":[6,0,5,4]}]),
        json!([{"id":"a","cells":"grid","when":[0.5,0.2]}]),
        json!([{"id":"a","cells":"grid","pin":"tr"}]),
        json!([{"id":"a","cells":"grid"},{"id":"b","cells":"grid","part":[0,0,1,1]}]),
        json!([{"id":"a","held":"stage"}]),
        json!([{"id":"a","cells":"grid","from":[0,0,1,1]}]),
        json!([{"id":"a","cells":"grid","from":{"alpha":2}}]),
        json!([{"id":"a","cells":"grid","fill":"red"}]),
    ] {
        place(&mut h, (5, 3), 1, &bad);
    }
    // Without the feature a stage is at home, and knows no parts.
    h.set_parts(None);
    place(&mut h, (5, 3), 1, &json!([]));
}

/// The program moves a route itself, lets it run home, and commits it.
#[test]
fn a_program_scrubs_a_route_and_commits_it() {
    let mut h = parts_host();
    let m = h.config.metrics;
    let cw = m.cell_w as f32;
    let (css_w, css_h) = crate::css_cell(&m);
    cells_at((5, 3), &mut h);
    let source = [
        ("a", "doc"),
        ("s", "coming"),
        ("c", "10"),
        ("r", "4"),
        ("source", "stage"),
    ];
    send(&mut h, &source, b"<body>coming</body>");
    let (w, tall) = (10. * css_w, 4. * css_h);
    let rest = json!({"ms":0,"views":[
        {"id":"now","cells":"grid"},
        {"id":"next","src":"coming","r":[w,0,w,tall]}],
      "routes":{"go":{"views":[
        {"id":"now","r":[-w,0,w,tall]},
        {"id":"next","src":"coming","r":[0,0,w,tall]}]}}});
    stage_at((5, 3), &mut h, 1, rest);
    drawn(&mut h);
    let scrub = |h: &mut Host, b: Value| {
        send(h, &[("a", "scrub"), ("s", "stage"), ("t", "go")], &body(&b));
    };
    let at = |h: &mut Host| drawn(h).iter().map(|d| d.dest[0]).collect::<Vec<_>>();
    scrub(&mut h, json!({"at":0.25}));
    let d = drawn(&mut h);
    assert!(d[0].shot != 0 && (d[0].dest[0] + 2.5 * cw).abs() < 0.6);
    assert!((d[1].dest[0] - 7.5 * cw).abs() < 0.6);
    scrub(&mut h, json!({"at":0.5}));
    assert!((at(&mut h)[0] + 5. * cw).abs() < 0.6);
    let motion = |h: &Host| h.surfaces["stage"].motion.as_ref().unwrap().live();
    assert!(!motion(&h));
    assert!(!h.takes_pointer("stage", 1., 1.));
    for bad in [
        json!({}),
        json!({"at":1.5}),
        json!({"at":0.5,"ease":[2,0,0,0]}),
    ] {
        refused(
            &mut h,
            &[("a", "scrub"), ("s", "stage"), ("t", "go")],
            &body(&bad),
        );
    }
    refused(
        &mut h,
        &[("a", "scrub"), ("s", "stage"), ("t", "no")],
        &body(&json!({"at":0.5})),
    );
    // Home in a while, and taken up again on the way.
    scrub(&mut h, json!({"at":0,"ms":200,"ease":[0,0,1,1]}));
    drawn(&mut h);
    std::thread::sleep(Duration::from_millis(60));
    let way = -at(&mut h)[0] / (10. * cw);
    assert!(way > 0.05 && way < 0.45, "{way}");
    scrub(&mut h, json!({"at":0.5,"ms":0}));
    assert!((at(&mut h)[0] + 5. * cw).abs() < 0.6);
    // Committed: the new cells are written, and it goes on from there with
    // the source to its end, where they are live.
    stage_at(
        (5, 3),
        &mut h,
        2,
        json!({"ms":100,"ack":"go","views":[{"id":"next","cells":"grid"}]}),
    );
    let d = drawn(&mut h);
    assert!(d[0].dest[0] <= -4.9 * cw && d[0].shot != 0);
    assert!(d[1].key != 0, "still the source: {d:?}");
    assert_eq!(landed(&mut h), 0);
    std::thread::sleep(Duration::from_millis(110));
    drawn(&mut h);
    assert!(motion(&h));
    assert_eq!(landed(&mut h), 1);
    h.surfaces.get_mut("stage").unwrap().set_dirty();
    let d = drawn(&mut h);
    assert_eq!(landed(&mut h), 0);
    // At rest the terminal's own cells show through: nothing is over them,
    // and nothing is drawn in software.
    assert!(d.is_empty(), "{d:?}");
    let cell = [css_w * 1.5, css_h * 1.5];
    assert!(
        h.surfaces["stage"]
            .motion
            .as_ref()
            .unwrap()
            .live_cell_at(cell)
    );
}

#[test]
fn a_curve_is_the_one_css_has() {
    use super::plan::eased;
    for i in 0..=10 {
        let t = i as f32 / 10.;
        let near = |a: f32, b: f32| assert!((a - b).abs() < 1e-3, "{t}: {a} {b}");
        near(eased(None, t), eased(Some([1. / 3., 1., 2. / 3., 1.]), t));
        near(eased(Some([0., 0., 1., 1.]), t), t);
        let level = eased(Some([1. / 3., 1. / 3., 2. / 3., 1.]), t);
        near(level, t + t * t - t * t * t);
    }
}

/// A surface placed for the first time paints in the middle of the program's
/// update. What a stage showed of one replaced before it is kept.
#[test]
fn a_paint_inside_an_update_keeps_what_the_stage_showed() {
    let mut h = parts_host();
    let head = |h: &mut Host, color: &str| {
        h.set_cursor(5, 3);
        let page = format!(
            "<body style='margin:0'><div style='height:99px;background:{color}'></div></body>"
        );
        send(h, &[("a", "doc"), ("s", "head")], page.as_bytes());
        let cmd = [
            ("a", "place"),
            ("s", "head"),
            ("c", "10"),
            ("r", "1"),
            ("C", "1"),
        ];
        send(h, &cmd, b"");
    };
    cells_at((5, 3), &mut h);
    head(&mut h, "red");
    let views = json!([{"id":"body","cells":"grid","part":[0,1,10,3]},{"id":"head","held":"head"}]);
    stage_at((5, 3), &mut h, 1, json!({"ms":0,"views":views}));
    drawn(&mut h);
    let kept = |h: &Host| {
        let stage = h.surfaces["stage"].motion.as_ref().unwrap();
        stage
            .pictures
            .values()
            .next()
            .map(|p| p.frame.rgba[..3].to_vec())
    };
    h.set_updating(true);
    head(&mut h, "blue");
    drawn(&mut h);
    assert_eq!(kept(&h), Some(vec![255, 0, 0]));
    // Without a move, the end of the update lets it go.
    h.set_updating(false);
    h.surfaces.get_mut("stage").unwrap().set_dirty();
    drawn(&mut h);
    assert_eq!(kept(&h), None);
    h.set_updating(true);
    head(&mut h, "red");
    drawn(&mut h);
    let gone = json!({"shift":[10,0],"views":[{"id":"body","cells":"grid"}]});
    stage_at((5, 3), &mut h, 2, gone);
    h.set_updating(false);
    hold(&mut h, 0.5);
    drawn(&mut h);
    assert_eq!(kept(&h), Some(vec![0, 0, 255]));
}

/// A program names its surfaces only when a move comes: a plan at rest that
/// holds one, what becomes of it, and the move, all in one update.
#[test]
fn a_surface_held_just_before_a_move_goes_as_it_was() {
    let bar = |h: &mut Host, at: (u16, u16), color: &str| {
        let page = format!(
            "<body style='margin:0'><div style='height:99px;background:{color}'></div></body>"
        );
        send(h, &[("a", "doc"), ("s", "bar")], page.as_bytes());
        h.set_cursor(at.0, at.1);
        let cmd = [
            ("a", "place"),
            ("s", "bar"),
            ("c", "4"),
            ("r", "1"),
            ("C", "1"),
        ];
        send(h, &cmd, b"");
    };
    for then in ["moved", "hide", "del"] {
        let mut h = parts_host();
        let m = h.config.metrics;
        cells_at((5, 3), &mut h);
        bar(&mut h, (6, 4), "red");
        let cells = json!({"id":"body","cells":"grid","part":[0,0,10,4]});
        stage_at((5, 3), &mut h, 1, json!({"ms":0,"views":[cells]}));
        drawn(&mut h);
        drawn(&mut h);
        h.set_updating(true);
        let views = json!([cells, {"id":"bar","held":"bar"}]);
        stage_at((5, 3), &mut h, 2, json!({"ms":0,"views":views}));
        match then {
            "moved" => bar(&mut h, (8, 6), "blue"),
            gone => send(&mut h, &[("a", gone), ("s", "bar")], b""),
        }
        let css = crate::css_cell(&m);
        // It goes two columns to the right and down, from where it was.
        let to = json!([3. * css.0, 3. * css.1, 4. * css.0, css.1]);
        let via = json!({"views":[
            {"id":"body","cells":"grid","part":[0,0,10,4]},
            {"id":"bar","r":to}]});
        let plan = json!({"ms":100,"via":via,"views":[cells]});
        stage_at((5, 3), &mut h, 3, plan);
        h.set_updating(false);
        hold(&mut h, 0.5);
        let d = drawn(&mut h);
        let d = d.iter().find(|d| d.key != 0).expect(then);
        let (w, tall) = (m.cell_w as f32, m.cell_h as f32);
        assert!((d.dest[0] - 2. * w).abs() < 0.6, "{then}: {d:?}");
        assert!((d.dest[1] - 2. * tall).abs() < 0.6, "{then}: {d:?}");
        let stage = h.surfaces["stage"].motion.as_ref().unwrap();
        let kept: Vec<_> = stage.pictures.values().collect();
        assert_eq!(kept.len(), 1, "{then}");
        assert_eq!(kept[0].frame.rgba[..3], [255, 0, 0], "{then}");
    }
}

/// At rest a source that lies over a hole is drawn whole, and one under it
/// only around it, with the ground.
#[test]
fn a_resting_stage_is_drawn_around_its_holes() {
    let mut h = parts_host();
    let m = h.config.metrics;
    let (css_w, css_h) = crate::css_cell(&m);
    cells_at((5, 3), &mut h);
    let source = [
        ("a", "doc"),
        ("s", "shade"),
        ("c", "1"),
        ("r", "1"),
        ("source", "stage"),
    ];
    send(&mut h, &source, b"<body>x</body>");
    let r = json!([0, 0, 10. * css_w, 4. * css_h]);
    let views = json!([
        {"id":"under","src":"shade","r":r},
        {"id":"cells","cells":"grid","part":[2,1,4,2]},
        {"id":"over","src":"shade","r":r,"alpha":0.5}]);
    stage_at((5, 3), &mut h, 1, json!({"ms":0,"views":views}));
    drawn(&mut h);
    h.surfaces.get_mut("stage").unwrap().set_dirty();
    let d = drawn(&mut h);
    let (whole, hole) = (40 * m.cell_w * m.cell_h, 8 * m.cell_w * m.cell_h);
    let area = |f: &dyn Fn(&&Drawn) -> bool| -> u32 {
        d.iter().filter(f).map(|d| d.clip[2] * d.clip[3]).sum()
    };
    assert_eq!(area(&|d| d.key >> 62 == 1), whole - hole);
    assert_eq!(area(&|d| d.key >> 62 == 0 && d.alpha == 1.), whole - hole);
    assert_eq!(area(&|d| d.alpha == 0.5), whole);
    assert!(d.iter().all(|d| d.key != 0));
}

/// Two views of the grid side by side, that change places in `ms`.
fn swap(h: &mut Host, rev: u32, turned: bool, more: Value) {
    let (a, b) = if turned { (5, 0) } else { (0, 5) };
    let mut plan = json!({"views":[
        {"id":"a","cells":"grid","part":[a,0,5,4]},
        {"id":"b","cells":"grid","part":[b,0,5,4]},
    ]});
    for (k, v) in more.as_object().unwrap() {
        plan[k] = v.clone();
    }
    stage_at((5, 3), h, rev, plan);
}

/// How many `landed` events the program has been sent since the last call,
/// each with the revision of the stage's plan.
fn landed(h: &mut Host) -> usize {
    let rev = h.surfaces["stage"].motion.as_ref().unwrap().plan.rev;
    let mut n = 0;
    for e in h.take_events() {
        let Effect::Reply(bytes) = e else { continue };
        let hotty::Fed::Complete(m) = hotty::Decoder::new().feed(&bytes) else {
            continue;
        };
        if m.get("e") == Some("landed") {
            assert_eq!(m.payload, body(&json!({"rev":rev})));
            n += 1;
        }
    }
    n
}

fn ready(h: &mut Host, id: &str) {
    let cmd = [("a", "live"), ("s", "stage"), ("t", id)];
    let cmd = &cmd[..if id.is_empty() { 2 } else { 3 }];
    send(h, cmd, b"");
}

/// Pictures that a frame shows, by where they are.
fn shots(d: &[Drawn]) -> Vec<(bool, i32)> {
    let seen = d.iter().filter(|d| d.key == 0 && d.alpha > 0.);
    seen.map(|d| (d.shot != 0, d.dest[0].round() as i32))
        .collect()
}

#[test]
fn a_view_shows_what_is_live_once_the_program_says_so() {
    let mut h = parts_host();
    cells_at((5, 3), &mut h);
    swap(&mut h, 1, false, json!({"ms":0}));
    drawn(&mut h);
    swap(&mut h, 2, true, json!({"ms":100}));
    hold(&mut h, 0.5);
    let d = drawn(&mut h);
    assert!(shots(&d).iter().all(|s| s.0), "both are pictures: {d:?}");
    // One of them is ready, at once, and goes on moving where it was.
    let place = shots(&d)[0].1;
    ready(&mut h, "a");
    let d = drawn(&mut h);
    assert_eq!(shots(&d)[0], (false, place));
    assert!(shots(&d)[1].0);
    // What it shows is the part of the screen that it will have.
    let cell = h.config.metrics.cell_w;
    assert_eq!(d[0].cells[0], 5 * cell);
    ready(&mut h, "");
    assert!(shots(&drawn(&mut h)).iter().all(|s| !s.0));
    // A turn begins with what each shows then.
    swap(&mut h, 3, false, json!({"ms":100}));
    hold(&mut h, 0.);
    assert!(shots(&drawn(&mut h)).iter().all(|s| s.0));
    refused(&mut h, &[("a", "live"), ("s", "none")], b"");
}

/// What a view shows live is the terminal's cells with the surfaces under
/// and among them. A slow one is drawn on a thread of its own, and comes
/// later than the cells that the program wrote with it.
#[test]
fn live_cells_wait_for_the_surfaces_drawn_with_them() {
    let mut h = parts_host();
    h.set_tells_shown(true);
    h.config.away = Some(Duration::from_millis(500));
    let bg: &[(&str, &str)] = &[("a", "doc"), ("s", "bg")];
    send(&mut h, bg, b"<p id=p style='margin:0'>a</p>");
    cells_at((5, 3), &mut h);
    let place: &[(&str, &str)] = &[("a", "place"), ("s", "bg"), ("c", "10"), ("r", "4")];
    send(&mut h, place, b"");
    drawn(&mut h);
    swap(&mut h, 1, false, json!({"ms":0}));
    drawn(&mut h);
    let quiet = h.cells_mark();
    assert_eq!(quiet, h.cells_mark, "nothing is behind");
    let text = |h: &mut Host, v: &str| {
        let ops = json!({"ops":[{"op":"text","t":"p","v":v}]});
        let ops = rmp_serde::to_vec_named(&ops).unwrap();
        let cmd = Message::new([("a", "delta"), ("s", "bg")].into_iter().collect(), ops);
        if !h.queue_if_away(&cmd) {
            h.handle(&cmd);
        }
    };
    // Fast, it is drawn by the next render.
    text(&mut h, "b");
    ready(&mut h, "");
    assert_eq!(h.cells_mark(), quiet);
    drawn(&mut h);
    assert_eq!(h.cells_mark(), quiet + 1);
    // Slow, it comes with a later one.
    let slow = |h: &mut Host| h.costs.insert("bg".into(), Duration::from_secs(1));
    slow(&mut h);
    text(&mut h, "c");
    ready(&mut h, "");
    drawn(&mut h);
    assert!(h.away.contains_key("bg"));
    assert_eq!(h.cells_mark(), quiet + 1);
    // Changed again and again, it is never seen at rest, and the mark
    // comes with the frame that shows what came before it.
    text(&mut h, "d");
    ready(&mut h, "");
    let (mut seen, start) = (vec![quiet + 1], Instant::now());
    while seen.last() < Some(&(quiet + 3)) && start.elapsed() < Duration::from_millis(900) {
        text(&mut h, if seen.len() % 2 == 0 { "e" } else { "f" });
        slow(&mut h);
        drawn(&mut h);
        seen.push(h.cells_mark());
        let shows = h.surfaces.get("bg").map(|s| s.drawn);
        assert!(
            shows.is_none_or(|d| d >= h.cells_mark()),
            "{shows:?}, {seen:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(seen.is_sorted(), "{seen:?}");
    assert_eq!(seen.last(), Some(&(quiet + 3)));
    // Deleted, it holds nothing up.
    text(&mut h, "e");
    ready(&mut h, "");
    send(&mut h, &[("a", "del"), ("s", "bg")], b"");
    drawn(&mut h);
    assert_eq!(h.cells_mark(), quiet + 4);
}

/// Live cells are what the program wrote before it said so: until the
/// terminal has drawn that, a view goes on with its picture, and a move
/// doesn't land.
#[test]
fn a_view_waits_for_the_cells_that_it_is_to_show() {
    let mut h = parts_host();
    h.set_tells_shown(true);
    cells_at((5, 3), &mut h);
    swap(&mut h, 1, false, json!({"ms":0}));
    drawn(&mut h);
    swap(&mut h, 2, true, json!({"ms":100}));
    let before = h.cells_mark();
    h.cells_shown(before);
    hold(&mut h, 0.5);
    ready(&mut h, "a");
    let mark = h.cells_mark();
    assert!(mark > before);
    assert!(shots(&drawn(&mut h)).iter().all(|s| s.0));
    h.cells_shown(mark);
    assert_eq!(
        shots(&drawn(&mut h))
            .iter()
            .map(|s| s.0)
            .collect::<Vec<_>>(),
        [false, true]
    );
    // Said again, it stays live.
    ready(&mut h, "");
    let mark = h.cells_mark();
    assert_eq!(
        shots(&drawn(&mut h))
            .iter()
            .map(|s| s.0)
            .collect::<Vec<_>>(),
        [false, true]
    );
    landed(&mut h);
    let s = h.surfaces.get_mut("stage").unwrap();
    s.motion.as_mut().unwrap().flight.as_mut().unwrap().seconds = 0.001;
    s.set_dirty();
    // Past the display's next frame: the pose of one that is over.
    std::thread::sleep(Duration::from_millis(20));
    let d = drawn(&mut h);
    assert_eq!(
        shots(&d).iter().map(|s| s.0).collect::<Vec<_>>(),
        [false, true]
    );
    assert_eq!(landed(&mut h), 0);
    h.cells_shown(mark);
    drawn(&mut h);
    assert_eq!(landed(&mut h), 1);
    // A terminal that never says so holds nothing up for good.
    swap(&mut h, 3, false, json!({"ms":100}));
    hold(&mut h, 0.5);
    ready(&mut h, "");
    drawn(&mut h);
    let stage = h.surfaces.get_mut("stage").unwrap();
    stage.motion.as_mut().unwrap().wants_until = Some(Instant::now());
    stage.set_dirty();
    let d = shots(&drawn(&mut h));
    assert!(d.len() == 2 && d.iter().all(|s| !s.0), "{d:?}");
}

/// The cells written and the surfaces removed just before a plan reach the
/// screen a little later than its first frame can: until the terminal has
/// drawn them, the stage shows what was there and nothing that arrives.
#[test]
fn a_move_waits_for_what_came_with_its_plan() {
    let mut h = parts_host();
    h.set_tells_shown(true);
    cells_at((5, 3), &mut h);
    let plan = |id: &str, ms: u32| json!({"ms":ms,"shift":[0,-20],"views":[{"id":id,"cells":"grid","part":[0,0,10,4]}]});
    let begun = |h: &Host| {
        let stage = h.surfaces["stage"].motion.as_ref().unwrap();
        stage.flight.as_ref().unwrap().begun
    };
    stage_at((5, 3), &mut h, 1, plan("one", 0));
    h.cells_shown(h.cells_mark());
    drawn(&mut h);
    stage_at((5, 3), &mut h, 2, plan("two", 100));
    let mark = h.cells_mark();
    for _ in 0..2 {
        let d = shots(&drawn(&mut h));
        assert_eq!(d, [(true, 0)], "the old picture, where it was");
        assert!(!begun(&h));
        h.surfaces.get_mut("stage").unwrap().set_dirty();
    }
    h.cells_shown(mark);
    let d = shots(&drawn(&mut h));
    assert!(begun(&h) && d.len() == 2 && d.iter().any(|s| !s.0), "{d:?}");
    // It doesn't wait for good.
    stage_at((5, 3), &mut h, 3, plan("three", 100));
    drawn(&mut h);
    assert!(!begun(&h));
    let stage = h.surfaces.get_mut("stage").unwrap();
    stage.motion.as_mut().unwrap().wants_until = Some(Instant::now());
    stage.set_dirty();
    drawn(&mut h);
    assert!(begun(&h));
}

/// A terminal that swaps scenes gets the move's first one at once, marked
/// with the cells it belongs to, after one of what was there.
#[test]
fn a_moves_first_scene_goes_out_with_the_mark_of_its_cells() {
    use crate::surface::feedback_layers::{LayerContent, LayerUpdate};
    let mut h = parts_host();
    h.set_tells_shown(true);
    h.scene_swaps = true;
    cells_at((5, 3), &mut h);
    let plan = |id: &str, ms: u32| json!({"ms":ms,"shift":[0,-20],"views":[{"id":id,"cells":"grid","part":[0,0,10,4]}]});
    let scenes = |h: &mut Host| {
        let mut out = Vec::new();
        h.render_dirty_feedback(
            &mut |_, _, _| {},
            &mut |_, _| false,
            Some(&mut |_: &str, u: LayerUpdate<'_>| {
                if let LayerContent::Views { draws, needs, .. } = &u.content {
                    out.push((
                        u.sequence,
                        *needs,
                        draws.iter().filter(|d| d.key == 0).count(),
                    ));
                }
                true
            }),
            &mut |_| {},
        );
        out
    };
    stage_at((5, 3), &mut h, 1, plan("one", 0));
    let first = h.cells_mark();
    scenes(&mut h);
    h.cells_shown(first);
    h.surfaces.get_mut("stage").unwrap().set_dirty();
    scenes(&mut h);
    stage_at((5, 3), &mut h, 2, plan("two", 200));
    let mark = h.cells_mark();
    let out = scenes(&mut h);
    let [(still, 0, 1), (move_, needs, 2)] = out[..] else {
        panic!("{out:?}");
    };
    assert!(needs == mark && move_ > still);
    // The clock stands until that one is shown, however long that takes.
    std::thread::sleep(Duration::from_millis(250));
    let out = scenes(&mut h);
    assert!(matches!(out[..], [(_, n, 2)] if n == mark), "{out:?}");
    let held = progress(&h);
    assert!(held < 0.5, "{held}");
    h.cells_shown(mark);
    let generation = h.surfaces["stage"].motion.as_ref().unwrap().retained;
    h.scene_shown("stage", generation, out[0].0);
    std::thread::sleep(Duration::from_millis(20));
    assert!(matches!(scenes(&mut h)[..], [(_, 0, 2)]));
    assert!(progress(&h) > held);
    // One that comes before the last one's cells are shown: the pose that
    // is on the screen is none of its own to go back to.
    stage_at((5, 3), &mut h, 3, plan("three", 200));
    scenes(&mut h);
    stage_at((5, 3), &mut h, 4, plan("four", 200));
    let mark = h.cells_mark();
    let out = scenes(&mut h);
    assert!(matches!(out[..], [(_, n, _)] if n == mark), "{out:?}");
    // A plan that only says the pose again, and the move from it: drawn in
    // between or not, nothing went out yet that keeps what is there.
    for (rev, between) in [(5, true), (7, false)] {
        h.cells_shown(h.cells_mark());
        scenes(&mut h);
        stage_at((5, 3), &mut h, rev, plan("rest", 0));
        if between {
            scenes(&mut h);
        }
        stage_at((5, 3), &mut h, rev + 1, plan("next", 200));
        let mark = h.cells_mark();
        let out = scenes(&mut h);
        assert!(
            matches!(out[..], [(_, 0, 1), (_, n, 2)] if n == mark),
            "{between} {out:?}"
        );
    }
}

/// A plan with a camera and a source in the world, as a canvas has.
fn canvas(x: f32) -> Value {
    json!({"ms":0,"camera":[x,0,1],"views":[{"id":"a","src":"ink","r":[0,0,50,30],"world":true}]})
}

/// Draws what is dirty: the mark of the cells that each scene of a stage
/// went out with, 0 for those on the screen.
fn needs(h: &mut Host) -> Vec<u64> {
    use crate::surface::feedback_layers::{LayerContent, LayerUpdate};
    let mut out = Vec::new();
    h.render_dirty_feedback(
        &mut |_, _, _| {},
        &mut |_, _| false,
        Some(&mut |_: &str, u: LayerUpdate<'_>| {
            if let LayerContent::Views { needs, .. } = &u.content {
                out.push(*needs);
            }
            true
        }),
        &mut |_| {},
    );
    out
}

/// A terminal holds its picture from an update's end until the surfaces
/// that the update named are drawn (`update_owed`), and a scene waits for
/// the cells of its plan, which that picture has. Neither waits for the
/// other: the update is owed no longer once its surface is drawn, while the
/// scene still waits, and the scene needs no more than the frame that the
/// terminal draws then.
#[test]
fn a_held_update_and_a_scene_that_waits_do_not_wait_for_each_other() {
    let mut h = parts_host();
    h.set_tells_shown(true);
    h.scene_swaps = true;
    sources(&mut h);
    send(
        &mut h,
        &[("a", "doc"), ("s", "side")],
        b"<body><p id=p>a</p></body>",
    );
    h.set_cursor(0, 0);
    let place = [
        ("a", "place"),
        ("s", "side"),
        ("c", "4"),
        ("r", "2"),
        ("C", "1"),
    ];
    send(&mut h, &place, b"");
    stage_at((5, 3), &mut h, 1, canvas(0.));
    needs(&mut h);
    h.cells_shown(h.cells_mark());
    assert_eq!(h.update_owed(0), None);

    // One update: the surface beside the stage changes, and the stage moves.
    h.inlet.lock().set_updating(true);
    let ops = body(&json!({"ops": [{"op": "text", "t": "p", "v": "b"}]}));
    let control: hotty::Control = [("a", "delta"), ("s", "side")].into_iter().collect();
    for part in hotty::encode(&control, &ops).split("\x1b\\") {
        let Some(part) = part.strip_prefix("\x1b]7279;") else {
            continue;
        };
        let m = h.inlet.lock().feed(part.as_bytes());
        if let Some(m) = m {
            h.handle(&m);
        }
    }
    stage_at((6, 3), &mut h, 2, canvas(10.));
    let update = h.inlet.lock().set_updating(false);
    let mark = h.cells_mark;
    assert_eq!(h.update_owed(0).map(|(n, _)| n), Some(update));
    // The terminal draws nothing meanwhile, so no cells are shown. The
    // render draws the surface, and sends the scene out to wait.
    assert_eq!(needs(&mut h), [mark]);
    assert_eq!(h.update_owed(0), None, "the scene's wait holds no update");
    // What the terminal draws now has the cells of that mark.
    assert!(h.cells_mark() >= mark);
    h.cells_shown(mark);
    h.surfaces.get_mut("stage").unwrap().set_dirty();
    assert_eq!(needs(&mut h), [0]);
}

/// An update of content alone is not waited for and raises no mark of the
/// cells. A stage that shows parts of the cells does not depend on it: the
/// mark that it waits for is its plan's own, also when the plan comes in
/// such an update and leaves the stage where it is.
#[test]
fn a_plan_in_an_update_of_content_alone_has_the_only_mark() {
    let mut h = parts_host();
    h.set_tells_shown(true);
    sources(&mut h);
    send(
        &mut h,
        &[("a", "doc"), ("s", "side")],
        b"<body><p id=p>a</p></body>",
    );
    h.set_cursor(12, 0);
    let side = [
        ("a", "place"),
        ("s", "side"),
        ("c", "4"),
        ("r", "2"),
        ("C", "1"),
    ];
    send(&mut h, &side, b"");
    send(&mut h, &[("a", "cells"), ("s", "grid")], b"");
    h.set_cursor(2, 1);
    let grid = [
        ("a", "place"),
        ("s", "grid"),
        ("c", "5"),
        ("r", "2"),
        ("C", "1"),
    ];
    send(&mut h, &grid, b"");
    let parts = json!({"views":[{"id":"p","cells":"grid","part":[0,0,4,2]}]});
    stage_at((0, 0), &mut h, 1, parts.clone());
    needs(&mut h);
    h.cells_shown(h.cells_mark());
    let before = h.cells_mark;
    let wanted = |h: &Host| h.surfaces["stage"].motion.as_ref().unwrap().wants;
    assert_eq!(wanted(&h), before);
    let change = |h: &mut Host, v: &str| {
        let ops = body(&json!({"ops": [{"op": "text", "t": "p", "v": v}]}));
        let control: hotty::Control = [("a", "delta"), ("s", "side")].into_iter().collect();
        for part in hotty::encode(&control, &ops).split("\x1b\\") {
            let Some(part) = part.strip_prefix("\x1b]7279;") else {
                continue;
            };
            let m = h.inlet.lock().feed(part.as_bytes());
            if let Some(m) = m {
                h.handle(&m);
            }
        }
    };

    h.inlet.lock().set_updating(true);
    change(&mut h, "b");
    assert_ne!(h.inlet.lock().set_updating(false), 0);
    assert!(h.surfaces["side"].dirty);
    assert_eq!(h.update_owed(0), None);
    assert_eq!(h.cells_mark, before, "content alone raises no mark");

    h.inlet.lock().set_updating(true);
    change(&mut h, "c");
    stage_at((0, 0), &mut h, 2, parts);
    assert_eq!(h.cells_mark, before + 1, "the plan's own mark");
    assert_eq!(wanted(&h), before + 1, "the stage waits for those cells");
    assert_ne!(h.inlet.lock().set_updating(false), 0);
    assert_eq!(h.update_owed(0), None, "the stage stayed where it is");
    assert_eq!(h.cells_mark, before + 1, "the update's end raises none");
    // The cells that the terminal draws next have that mark.
    needs(&mut h);
    assert_eq!(h.cells_mark(), before + 1);
}

/// A plan with a camera and sources only, as a canvas has, that moves the
/// stage: its scene goes out with the mark of the cells that came with it,
/// so the terminal shows it at its place and not a frame before, at the
/// old one. A plan that leaves the stage where it is waits for nothing.
/// The wait has an end, which plans in a row don't put off.
#[test]
fn a_plan_that_moves_the_stage_goes_out_with_the_mark_of_its_cells() {
    let mut h = parts_host();
    h.set_tells_shown(true);
    h.scene_swaps = true;
    sources(&mut h);
    let again = |h: &mut Host| {
        h.surfaces.get_mut("stage").unwrap().set_dirty();
        needs(h)
    };
    // A first placement is flat pixels, placed with its cells.
    stage_at((5, 3), &mut h, 1, canvas(0.));
    assert!(needs(&mut h).is_empty());
    let first = h.cells_mark();
    h.cells_shown(first);
    stage_at((5, 3), &mut h, 2, canvas(10.));
    assert_eq!(h.cells_mark(), first, "nothing to wait for");
    assert_eq!(needs(&mut h), [0]);

    stage_at((6, 3), &mut h, 3, canvas(20.));
    let moved = h.cells_mark();
    assert!(moved > first);
    assert_eq!(needs(&mut h), [moved]);
    // What follows at that place is seen there too, and no sooner.
    stage_at((6, 3), &mut h, 4, canvas(30.));
    assert_eq!(h.cells_mark(), moved);
    assert_eq!(needs(&mut h), [moved]);
    h.cells_shown(moved);
    assert_eq!(again(&mut h), [0]);
    // Moved again before the cells of the last move are shown: its own.
    stage_at((7, 3), &mut h, 5, canvas(40.));
    let before = h.cells_mark();
    stage_at((8, 3), &mut h, 6, canvas(50.));
    let last = h.cells_mark();
    assert!(last > before);
    assert_eq!(needs(&mut h), [last]);
    h.cells_shown(before);
    assert_eq!(again(&mut h), [last]);
    h.cells_shown(last);
    assert_eq!(again(&mut h), [0]);

    // Cells that are never shown (a window nobody sees, an update left
    // open): after HOLD_MAX the scene waits for nothing, and moves that go
    // on coming don't put that end off.
    let t0 = Instant::now();
    stage_at((9, 3), &mut h, 7, canvas(60.));
    assert_eq!(needs(&mut h), [h.cells_mark()]);
    let mut rev = 7;
    while t0.elapsed() < HOLD_MAX + Duration::from_millis(50) {
        std::thread::sleep(Duration::from_millis(100));
        rev += 1;
        stage_at((9 + rev as u16 % 2, 3), &mut h, rev, canvas(60.));
    }
    assert_eq!(needs(&mut h), [0]);
}

/// A view that fades in later on the way has no picture yet, and a
/// terminal takes no scene that has an empty one.
#[test]
fn a_view_that_comes_later_is_not_drawn_before() {
    let mut h = parts_host();
    cells_at((5, 3), &mut h);
    let views = json!([{"id":"a","cells":"grid","part":[0,0,10,4]}]);
    stage_at((5, 3), &mut h, 1, json!({"ms":0,"views":views}));
    drawn(&mut h);
    drawn(&mut h);
    for name in ["ground", "late"] {
        let source = [
            ("a", "doc"),
            ("s", name),
            ("c", "10"),
            ("r", "4"),
            ("source", "stage"),
        ];
        send(&mut h, &source, b"<body>source</body>");
    }
    let (w, tall) = crate::css_cell(&h.config.metrics);
    let all = json!([0, 0, 10. * w, 4. * tall]);
    let to = json!([
        {"id":"ground","src":"ground","from":{},"r":all},
        {"id":"late","src":"late","from":{"alpha":0},"when":[0.5,1],"r":all},
    ]);
    let plan = json!({"ms":0,"views":views,"routes":{"go":{"views":to}}});
    stage_at((5, 3), &mut h, 2, plan);
    // No frame at rest, which would have painted the sources.
    let cmd = [("a", "scrub"), ("s", "stage"), ("t", "go")];
    for (at, sources) in [(0.25, 1), (0.5, 1), (0.75, 2)] {
        send(&mut h, &cmd, &body(&json!({"at":at})));
        let d = drawn(&mut h);
        assert_eq!(d.iter().filter(|d| d.key != 0).count(), sources, "{at}");
        assert!(d.iter().all(|d| d.key == 0 || d.filled), "{at}: {d:?}");
    }
}

#[test]
fn the_program_hears_when_a_move_is_over() {
    let mut h = parts_host();
    cells_at((5, 3), &mut h);
    let over = |h: &mut Host| {
        std::thread::sleep(Duration::from_millis(45));
        drawn(h);
        landed(h)
    };
    let route = json!({"go":{"views":[{"id":"a","r":[20,0,50,40]}]}});
    // Nothing moved.
    swap(&mut h, 1, false, json!({"ms":0,"routes":route}));
    drawn(&mut h);
    assert_eq!(over(&mut h), 0);
    // The second plan came before the first was over: one move, one event.
    swap(&mut h, 2, true, json!({"ms":30}));
    drawn(&mut h);
    swap(&mut h, 3, false, json!({"ms":30,"routes":route}));
    drawn(&mut h);
    assert_eq!(landed(&mut h), 0);
    assert_eq!(over(&mut h), 1);
    assert_eq!(over(&mut h), 0);
    let scrub = |h: &mut Host, b: Value| {
        send(h, &[("a", "scrub"), ("s", "stage"), ("t", "go")], &body(&b));
        drawn(h);
    };
    // A hand leads it, and no event a step.
    scrub(&mut h, json!({"at":0.5}));
    assert_eq!(over(&mut h), 0);
    // Let go, on to a point of the way, and home.
    for at in [0.8, 0.] {
        scrub(&mut h, json!({"at":at,"ms":30}));
        assert_eq!(landed(&mut h), 0, "{at}");
        assert_eq!(over(&mut h), 1, "{at}");
    }
    // A plan that uses nothing of `parts` is as it was without it.
    stage_at(
        (5, 3),
        &mut h,
        4,
        json!({"ms":30,"views":[{"id":"z","cells":"grid"}]}),
    );
    drawn(&mut h);
    assert_eq!(over(&mut h), 0);
}

/// One update changes a surface and starts a move that brings it in: the
/// first frame has it as it is now, and what the move leaves as it was.
#[test]
fn a_move_starts_from_what_the_update_made_of_a_surface() {
    let mut h = parts_host();
    let head = |h: &mut Host, name: &str, y: u16, color: &str| {
        h.set_cursor(5, y);
        let page = format!(
            "<body style='margin:0'><div id='d' style='height:99px;background:{color}'></div></body>"
        );
        send(h, &[("a", "doc"), ("s", name)], page.as_bytes());
        let cmd = [
            ("a", "place"),
            ("s", name),
            ("c", "10"),
            ("r", "1"),
            ("C", "1"),
        ];
        send(h, &cmd, b"");
    };
    let paint = |h: &mut Host, name: &str, color: &str| {
        let op = json!({"ops":[{"op":"attr","t":"d","k":"style","v":format!("height:99px;background:{color}")}]});
        send(h, &[("a", "delta"), ("s", name)], &body(&op));
    };
    cells_at((5, 3), &mut h);
    head(&mut h, "one", 3, "red");
    head(&mut h, "two", 6, "red");
    let rest = json!([{"id":"body","cells":"grid","part":[0,1,10,2]},{"id":"one","held":"one"}]);
    stage_at((5, 3), &mut h, 1, json!({"ms":0,"views":rest}));
    drawn(&mut h);
    drawn(&mut h);
    paint(&mut h, "one", "blue");
    paint(&mut h, "two", "blue");
    let to = json!([{"id":"body","cells":"grid","part":[0,1,10,2]},
        {"id":"two","held":"two","from":{"alpha":0.5}}]);
    stage_at(
        (5, 3),
        &mut h,
        2,
        json!({"ms":1000,"shift":[-40,0],"views":to}),
    );
    // All of it took a while: the move begins with its first frame.
    std::thread::sleep(Duration::from_millis(300));
    drawn(&mut h);
    let stage = h.surfaces["stage"].motion.as_ref().unwrap();
    let kept: Vec<_> = stage
        .pictures
        .values()
        .map(|p| p.frame.rgba[..3].to_vec())
        .collect();
    assert_eq!(kept, [vec![255, 0, 0]], "what leaves is as it was");
    assert_eq!(
        h.surfaces["two"].frame.rgba[..3],
        [0, 0, 255],
        "drawn before the stage"
    );
    let f = stage.flight.as_ref().unwrap();
    assert!(
        f.progress(Instant::now()).0 < 0.3,
        "{}",
        f.progress(Instant::now()).0
    );
}

/// A surface that renders on a thread of its own when a plan comes is held
/// all the same.
#[test]
fn a_plan_holds_a_surface_that_renders_away() {
    let mut h = parts_host();
    h.config.away = Some(Duration::from_millis(3));
    cells_at((5, 3), &mut h);
    h.set_cursor(5, 3);
    let page = b"<body style='margin:0;background:red'><p id=p>a</p></body>";
    send(&mut h, &[("a", "doc"), ("s", "one")], page);
    let place = [
        ("a", "place"),
        ("s", "one"),
        ("c", "10"),
        ("r", "1"),
        ("C", "1"),
    ];
    send(&mut h, &place, b"");
    drawn(&mut h);
    h.costs.insert("one".into(), Duration::from_secs(1));
    let op = json!({"ops":[{"op":"text","t":"p","v":"b"}]});
    send(&mut h, &[("a", "delta"), ("s", "one")], &body(&op));
    drawn(&mut h);
    assert!(h.is_away("one"), "it is slow, and changed");
    stage_at(
        (5, 3),
        &mut h,
        1,
        json!({"ms":0,"views":[{"id":"body","cells":"grid","part":[0,1,10,2]},
            {"id":"one","held":"one"}]}),
    );
    assert!(!h.is_away("one"));
    assert_eq!(h.surfaces["stage"].motion.as_ref().unwrap().rev(), 1);
}

/// A stage at rest; then a plan that brings in another view in 200 ms, and
/// its first frame.
fn first_frame(tells: bool) -> Host {
    let mut h = parts_host();
    h.set_tells_shown(tells);
    cells_at((5, 3), &mut h);
    let view = |id: &str| json!([{"id":id,"cells":"grid","part":[0,1,10,2]}]);
    stage_at((5, 3), &mut h, 1, json!({"ms":0,"views":view("a")}));
    drawn(&mut h);
    drawn(&mut h);
    let plan = json!({"ms":200,"shift":[-40,0],"views":view("b")});
    stage_at((5, 3), &mut h, 2, plan);
    h.cells_shown(h.cells_mark());
    drawn(&mut h);
    h
}

fn progress(h: &Host) -> f32 {
    let stage = h.surfaces["stage"].motion.as_ref().unwrap();
    let f = stage.flight.as_ref().expect("it moves");
    f.progress(Instant::now()).0
}

#[test]
fn a_move_waits_for_its_first_frame_to_be_shown() {
    let mut h = first_frame(true);
    let stage = h.surfaces["stage"].motion.as_ref().unwrap();
    let (generation, first) = (
        stage.retained,
        stage
            .flight
            .as_ref()
            .unwrap()
            .hold
            .as_ref()
            .unwrap()
            .sequence,
    );
    // Its frame waits for the GPU for longer than the whole move takes.
    std::thread::sleep(Duration::from_millis(300));
    drawn(&mut h);
    let held = progress(&h);
    assert!(held < 0.5, "{held}");
    // Neither an older scene nor another stage's is its first.
    h.scene_shown("stage", generation, first - 1);
    h.scene_shown("stage", generation + 1, first);
    h.scene_shown("none", generation, first);
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(progress(&h), held);
    h.scene_shown("stage", generation, first + 1);
    let on = progress(&h);
    assert!(
        (held..held + 0.2).contains(&on),
        "it goes on from {held}: {on}"
    );
    std::thread::sleep(Duration::from_millis(250));
    drawn(&mut h);
    assert!(
        h.surfaces["stage"]
            .motion
            .as_ref()
            .unwrap()
            .flight
            .is_none()
    );
}

/// A scrub that takes a while begins with its first frame too, be that
/// drawn late or shown late.
#[test]
fn a_scrub_waits_for_its_first_frame_to_be_shown() {
    let mut h = parts_host();
    h.set_tells_shown(true);
    cells_at((5, 3), &mut h);
    let view = json!([{"id":"a","cells":"grid","part":[0,1,10,2]}]);
    let plan = json!({"ms":0,"views":view,"routes":{"go":{"shift":[-40,0],"views":[]}}});
    stage_at((5, 3), &mut h, 1, plan);
    h.cells_shown(h.cells_mark());
    drawn(&mut h);
    let scrub = |h: &mut Host, b: Value| {
        send(h, &[("a", "scrub"), ("s", "stage"), ("t", "go")], &body(&b));
    };
    scrub(&mut h, json!({"at":0.5}));
    drawn(&mut h);
    landed(&mut h);
    let home = json!({"at":0,"ms":200,"ease":[0,0,1,1]});
    scrub(&mut h, home.clone());
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(progress(&h), 0.5, "no frame of it was drawn");
    // Taken up again before that, it goes on from what is shown.
    scrub(&mut h, home);
    drawn(&mut h);
    std::thread::sleep(Duration::from_millis(250));
    drawn(&mut h);
    let held = progress(&h);
    assert!(held > 0.25 && held <= 0.5, "{held}");
    assert_eq!(landed(&mut h), 0);
    let stage = h.surfaces["stage"].motion.as_ref().unwrap();
    let hold = stage.flight.as_ref().unwrap().hold.as_ref().unwrap();
    let (generation, first) = (stage.retained, hold.sequence);
    h.scene_shown("stage", generation, first);
    std::thread::sleep(Duration::from_millis(250));
    drawn(&mut h);
    let stage = h.surfaces["stage"].motion.as_ref().unwrap();
    assert!(stage.flight.is_none());
    assert_eq!(landed(&mut h), 1);
}

#[test]
fn a_move_that_is_never_shown_ends() {
    let mut h = first_frame(true);
    let f = |h: &mut Host| {
        let stage = h
            .surfaces
            .get_mut("stage")
            .unwrap()
            .motion
            .as_mut()
            .unwrap();
        stage
            .flight
            .as_mut()
            .map(|f| f.hold.as_mut().map(|h| h.end = Instant::now()))
    };
    assert_eq!(f(&mut h), Some(Some(())));
    std::thread::sleep(Duration::from_millis(30));
    drawn(&mut h);
    assert_eq!(f(&mut h), Some(None), "it waits no more");
    std::thread::sleep(Duration::from_millis(250));
    drawn(&mut h);
    assert_eq!(f(&mut h), None);
}

#[test]
fn a_move_waits_for_no_frame_where_nobody_tells() {
    let mut h = first_frame(false);
    std::thread::sleep(Duration::from_millis(250));
    drawn(&mut h);
    assert!(
        h.surfaces["stage"]
            .motion
            .as_ref()
            .unwrap()
            .flight
            .is_none()
    );
}

/// A plan with a camera, whose world opens "open" at a tap.
fn camera_plan(rev: i64) -> Plan {
    serde_json::from_value(json!({"rev":rev,"camera":[0,0,1],"views":[
        {"id":"a","src":"ink","r":[0,0,50,30],"world":true,"hit":{"tap":"open"}}
    ]}))
    .unwrap()
}
fn camera_stage() -> Stage {
    let mut s = Stage {
        scale: 1.,
        stops: true,
        ..Default::default()
    };
    s.install(camera_plan(1), false, [0, 0, 10, 4]);
    s
}
/// What a `camera` event says has the camera: its `phase`, `-` without
/// one, and `+cut` where it says so.
fn phase_of(e: Effect) -> String {
    let v = detail(e);
    let phase = v.get("phase").and_then(Value::as_str).unwrap_or("-");
    let cut = v.get("cut").and_then(Value::as_bool).unwrap_or(false);
    format!("{phase}{}", if cut { "+cut" } else { "" })
}
/// A `camera` event's detail, as it is on the wire.
fn detail(e: Effect) -> Value {
    let Effect::Reply(bytes) = e else {
        panic!("no reply")
    };
    let hotty::Fed::Complete(m) = hotty::Decoder::new().feed(&bytes) else {
        panic!("no message")
    };
    assert_eq!(m.get("e"), Some("camera"));
    rmp_serde::from_slice(&m.payload).unwrap()
}
/// The reports of a change of phase that a call left to hand over.
fn said(s: &mut Stage) -> Vec<String> {
    s.effects("stage", None).into_iter().map(phase_of).collect()
}
/// The report that the camera's moves bring, 120 ms after the first.
fn moved(s: &mut Stage) -> Option<String> {
    let now = Instant::now();
    s.advance(now, Duration::from_millis(16), false);
    s.camera_moved("stage", now + Duration::from_millis(121))
        .map(phase_of)
}
fn finger(id: u64, x: f32, phase: Phase) -> PointerInput {
    PointerInput {
        id,
        device: Device::Touch,
        ..pointer(x, phase)
    }
}
fn pad(phase: ScrollPhase) -> ScrollInput {
    ScrollInput {
        x: 10.,
        y: 10.,
        precise: true,
        phase,
        ..Default::default()
    }
}
/// A drag that ends too slowly to throw the camera.
fn slow() {
    std::thread::sleep(Duration::from_millis(100));
}

/// SPEC §9.12: a press says `held` before anything moves, a pause says
/// nothing, and a lift says `rest`. What the camera does between is
/// reported as before, with the phase that lasts.
#[test]
fn a_press_holds_the_camera_and_a_lift_lets_it_rest() {
    let mut s = camera_stage();
    assert!(s.pointer(&pointer(10., Phase::Down)).is_none());
    assert_eq!(said(&mut s), ["held"]);
    assert_eq!(s.plan.camera.unwrap()[0], 0.);
    s.pointer(&pointer(30., Phase::Move));
    assert!(said(&mut s).is_empty());
    assert_eq!(moved(&mut s).as_deref(), Some("held"));
    slow();
    assert!(said(&mut s).is_empty(), "a pause is no end");
    assert!(s.pointer(&pointer(30., Phase::Up)).is_none());
    assert_eq!(said(&mut s), ["rest"]);
    assert_eq!(s.plan.camera.unwrap()[0], 20.);
    // It was told with its camera: no report of the move follows.
    assert_eq!(moved(&mut s), None);
}

/// A lift that throws the camera says `coast`, and the coast's end `rest`.
/// A press catches it: `held` again.
#[test]
fn a_thrown_camera_coasts_and_then_rests() {
    let mut s = camera_stage();
    s.pointer(&pointer(10., Phase::Down));
    s.pointer(&pointer(30., Phase::Move));
    s.pointer(&pointer(30., Phase::Up));
    assert_eq!(said(&mut s), ["held", "coast"]);
    let later = Instant::now() + Duration::from_secs(5);
    s.advance(later, Duration::from_millis(16), false);
    assert_eq!(said(&mut s), ["rest"]);

    let mut s = camera_stage();
    s.pointer(&pointer(10., Phase::Down));
    s.pointer(&pointer(30., Phase::Move));
    s.pointer(&pointer(30., Phase::Up));
    s.pointer(&pointer(30., Phase::Down));
    assert_eq!(said(&mut s), ["held", "coast", "held"]);
    // Caught, it is no tap.
    slow();
    assert!(s.pointer(&pointer(30., Phase::Up)).is_none());
    assert_eq!(said(&mut s), ["rest"]);
}

/// A tap is a committed action: it ends the input without a report, and
/// the stage is at rest for the program's answer.
#[test]
fn a_tap_ends_the_input_without_a_report() {
    let mut s = camera_stage();
    s.pointer(&pointer(10., Phase::Down));
    assert_eq!(said(&mut s), ["held"]);
    let out = s.pointer(&pointer(10., Phase::Up));
    assert_eq!(out.map(|o| o.action), Some("open".to_owned()));
    assert!(said(&mut s).is_empty());
    s.install(camera_plan(2), false, [0, 0, 10, 4]);
    assert!(said(&mut s).is_empty());
    // And the next press holds again.
    s.pointer(&pointer(10., Phase::Down));
    assert_eq!(said(&mut s), ["held"]);
}

/// A new plan ends what the user does with the camera, whatever that is:
/// no report says so, and what is down then brings nothing more. What
/// comes down after it is a new input, though the old one still rests on
/// the glass.
#[test]
fn a_new_plan_ends_the_input_and_what_is_down_is_dead() {
    // A button.
    let mut s = camera_stage();
    s.pointer(&pointer(10., Phase::Down));
    s.pointer(&pointer(20., Phase::Move));
    assert_eq!(said(&mut s), ["held"]);
    s.install(camera_plan(2), false, [0, 0, 10, 4]);
    s.pointer(&pointer(40., Phase::Move));
    assert_eq!(s.plan.camera.unwrap()[0], 0.);
    s.pointer(&pointer(40., Phase::Up));
    assert!(said(&mut s).is_empty());
    assert_eq!(moved(&mut s), None);

    // A coast.
    let mut s = camera_stage();
    s.pointer(&pointer(10., Phase::Down));
    s.pointer(&pointer(30., Phase::Move));
    s.pointer(&pointer(30., Phase::Up));
    assert_eq!(said(&mut s), ["held", "coast"]);
    s.install(camera_plan(2), false, [0, 0, 10, 4]);
    let later = Instant::now() + Duration::from_secs(5);
    s.advance(later, Duration::from_millis(16), false);
    assert!(said(&mut s).is_empty());
    assert_eq!(s.plan.camera.unwrap()[0], 0.);

    // Fingers: the one that was down is dead, the next one is not.
    let mut s = camera_stage();
    s.pointer(&finger(1, 10., Phase::Down));
    s.pointer(&finger(1, 20., Phase::Move));
    assert_eq!(said(&mut s), ["held"]);
    s.install(camera_plan(2), false, [0, 0, 10, 4]);
    s.pointer(&finger(1, 40., Phase::Move));
    assert!(said(&mut s).is_empty());
    assert_eq!(s.plan.camera.unwrap()[0], 0.);
    s.pointer(&finger(2, 10., Phase::Down));
    assert_eq!(said(&mut s), ["held"]);
    s.pointer(&finger(2, 25., Phase::Move));
    assert_eq!(s.plan.camera.unwrap()[0], 15., "it moves by itself");
    assert!(s.pinch.is_none(), "and makes no pinch with the dead one");
    s.pointer(&finger(1, 40., Phase::Up));
    assert!(said(&mut s).is_empty());
    slow();
    s.pointer(&finger(2, 25., Phase::Up));
    assert_eq!(said(&mut s), ["rest"]);

    // At rest a plan changes nothing that is told.
    let mut s = camera_stage();
    s.install(camera_plan(2), false, [0, 0, 10, 4]);
    assert!(said(&mut s).is_empty());
}

/// An input that is cancelled ends at `rest` with `cut`: nobody let go.
/// With several fingers the last to end decides.
#[test]
fn a_cancelled_input_rests_with_cut() {
    let mut s = camera_stage();
    s.pointer(&pointer(10., Phase::Down));
    s.pointer(&pointer(30., Phase::Move));
    s.pointer(&pointer(30., Phase::Cancel));
    assert_eq!(said(&mut s), ["held", "rest+cut"]);

    // One of two fingers lifting is no end, and the last is cancelled.
    let mut s = camera_stage();
    s.pointer(&finger(1, 10., Phase::Down));
    s.pointer(&finger(2, 40., Phase::Down));
    assert_eq!(said(&mut s), ["held"]);
    s.pointer(&finger(2, 40., Phase::Up));
    s.pointer(&finger(1, 12., Phase::Move));
    assert!(said(&mut s).is_empty());
    s.pointer(&finger(1, 12., Phase::Cancel));
    assert_eq!(said(&mut s), ["rest+cut"]);

    // The first is cancelled, and the last is lifted: no cut.
    let mut s = camera_stage();
    s.pointer(&finger(1, 10., Phase::Down));
    s.pointer(&finger(2, 40., Phase::Down));
    s.pointer(&finger(1, 10., Phase::Cancel));
    assert_eq!(said(&mut s), ["held"]);
    s.pointer(&finger(2, 40., Phase::Up));
    assert_eq!(said(&mut s), ["rest"]);
}

/// An input that holds the camera opens nothing at 1.5, neither then nor
/// at its lift: a touchpad's pinch past the limit and back in one gesture
/// ends at rest with the scale it has, and the program decides.
#[test]
fn a_held_zoom_opens_nothing_at_the_limit() {
    let pinch = |phase, scale| PinchInput {
        phase,
        x: 10.,
        y: 10.,
        scale,
        ..Default::default()
    };
    let mut s = camera_stage();
    assert!(s.pinch(&pinch(PinchPhase::Begin, 1.)).is_none());
    assert_eq!(said(&mut s), ["held"]);
    assert!(s.pinch(&pinch(PinchPhase::Update, 2.)).is_none());
    assert_eq!(s.plan.camera.unwrap()[2], 1.5);
    assert!(s.pinch(&pinch(PinchPhase::Update, 1.2)).is_none());
    assert!(s.pinch(&pinch(PinchPhase::End, 1.2)).is_none());
    assert_eq!(said(&mut s), ["rest"]);
    assert!((s.plan.camera.unwrap()[2] - 1.2).abs() < 1e-4);
    assert!(s.pending.is_empty());

    // Cancelled, it is where it began, and says cut.
    let mut s = camera_stage();
    s.pinch(&pinch(PinchPhase::Begin, 1.));
    s.pinch(&pinch(PinchPhase::Update, 1.3));
    s.pinch(&pinch(PinchPhase::Cancel, 1.3));
    assert_eq!(said(&mut s), ["held", "rest+cut"]);
    assert_eq!(s.plan.camera.unwrap()[2], 1.);

    // Fingers on the screen, and Ctrl with a touchpad's direct scroll.
    let mut s = camera_stage();
    s.pointer(&finger(1, 10., Phase::Down));
    s.pointer(&finger(2, 20., Phase::Down));
    assert!(s.pointer(&finger(2, 45., Phase::Move)).is_none());
    assert_eq!(s.plan.camera.unwrap()[2], 1.5);
    assert!(s.pointer(&finger(2, 45., Phase::Up)).is_none());
    assert!(s.pointer(&finger(1, 10., Phase::Up)).is_none());
    assert_eq!(said(&mut s), ["held", "rest"]);
    assert!(s.pending.is_empty());
    let mut s = camera_stage();
    let mut ctrl = pad(ScrollPhase::Begin);
    ctrl.mods.ctrl = true;
    s.wheel(&ctrl, (0., 0.), false);
    ctrl.phase = ScrollPhase::Update;
    assert!(s.wheel(&ctrl, (0., -130.), false).is_none());
    assert_eq!(s.plan.camera.unwrap()[2], 1.5);
    ctrl.phase = ScrollPhase::End;
    assert!(s.wheel(&ctrl, (0., 0.), false).is_none());
    assert_eq!(said(&mut s), ["held", "rest"]);
    assert!(s.pending.is_empty());
}

/// A wheel's notch has no phase: its reports leave it out, and it opens
/// what it reaches at 1.5 at once, as before. While a finger holds the
/// camera it does nothing. One that ends a coast says `rest` first.
#[test]
fn a_wheels_notch_has_no_phase() {
    let notch = ScrollInput {
        x: 10.,
        y: 10.,
        ..Default::default()
    };
    let mut s = camera_stage();
    assert!(s.wheel(&notch, (0., -12.), false).is_none());
    assert!(said(&mut s).is_empty());
    assert_eq!(moved(&mut s).as_deref(), Some("-"));
    let out = s.wheel(&notch, (0., -130.), false);
    assert_eq!(out.map(|o| o.action), Some("open".to_owned()));
    assert!(said(&mut s).is_empty());

    let mut s = camera_stage();
    s.pointer(&finger(1, 10., Phase::Down));
    assert!(s.wheel(&notch, (0., -130.), false).is_none());
    assert_eq!(s.plan.camera.unwrap()[2], 1.);
    assert_eq!(said(&mut s), ["held"]);

    let mut s = camera_stage();
    s.pointer(&pointer(10., Phase::Down));
    s.pointer(&pointer(30., Phase::Move));
    s.pointer(&pointer(30., Phase::Up));
    assert_eq!(said(&mut s), ["held", "coast"]);
    s.wheel(&notch, (0., -12.), false);
    assert_eq!(said(&mut s), ["rest"]);
    assert!(s.plan.camera.unwrap()[2] > 1.);
    assert_eq!(moved(&mut s).as_deref(), Some("-"));
}

/// A touchpad's direct scroll holds the camera from its begin to its end.
/// Where the platform sends momentum after it, the end waits a moment for
/// that: `coast` or `rest`, never both.
#[test]
fn a_direct_scroll_holds_and_its_momentum_coasts() {
    let frame = Duration::from_millis(16);
    // No momentum on this platform: rest at the end.
    let mut s = camera_stage();
    s.wheel(&pad(ScrollPhase::Begin), (0., 0.), false);
    assert_eq!(said(&mut s), ["held"]);
    s.wheel(&pad(ScrollPhase::Update), (5., 0.), false);
    assert_eq!(s.plan.camera.unwrap()[0], -5.);
    assert_eq!(moved(&mut s).as_deref(), Some("held"));
    s.wheel(&pad(ScrollPhase::End), (0., 0.), false);
    assert_eq!(said(&mut s), ["rest"]);

    // Momentum comes, and its end is told.
    let mut s = camera_stage();
    s.flings = true;
    s.wheel(&pad(ScrollPhase::Begin), (0., 0.), false);
    s.wheel(&pad(ScrollPhase::Update), (5., 0.), false);
    s.wheel(&pad(ScrollPhase::End), (0., 0.), false);
    assert_eq!(said(&mut s), ["held"]);
    s.wheel(&pad(ScrollPhase::Momentum), (5., 0.), false);
    assert_eq!(said(&mut s), ["coast"]);
    assert_eq!(s.plan.camera.unwrap()[0], -10.);
    s.wheel(&pad(ScrollPhase::Momentum), (5., 0.), false);
    assert!(said(&mut s).is_empty());
    s.wheel(&pad(ScrollPhase::MomentumEnd), (0., 0.), false);
    assert_eq!(said(&mut s), ["rest"]);

    // None comes: rest after the wait.
    let mut s = camera_stage();
    s.flings = true;
    s.wheel(&pad(ScrollPhase::Begin), (0., 0.), false);
    s.wheel(&pad(ScrollPhase::End), (0., 0.), false);
    assert_eq!(said(&mut s), ["held"]);
    let now = Instant::now();
    s.advance(now, frame, false);
    assert!(said(&mut s).is_empty());
    s.advance(now + Duration::from_millis(60), frame, false);
    assert_eq!(said(&mut s), ["rest"]);

    // An embedder that never says the momentum's end: a pause is its end.
    let mut s = camera_stage();
    s.flings = true;
    s.wheel(&pad(ScrollPhase::Begin), (0., 0.), false);
    s.wheel(&pad(ScrollPhase::End), (0., 0.), false);
    s.wheel(&pad(ScrollPhase::Momentum), (5., 0.), false);
    assert_eq!(said(&mut s), ["held", "coast"]);
    let now = Instant::now();
    s.advance(now + Duration::from_millis(60), frame, false);
    assert!(said(&mut s).is_empty());
    s.advance(now + Duration::from_millis(120), frame, false);
    assert_eq!(said(&mut s), ["rest"]);

    // Cancelled, it rests with cut, and waits for nothing.
    let mut s = camera_stage();
    s.flings = true;
    s.wheel(&pad(ScrollPhase::Begin), (0., 0.), false);
    s.wheel(&pad(ScrollPhase::End), (0., 0.), true);
    assert_eq!(said(&mut s), ["held", "rest+cut"]);

    // A plan ends it, and the rest of it brings nothing.
    let mut s = camera_stage();
    s.flings = true;
    s.wheel(&pad(ScrollPhase::Begin), (0., 0.), false);
    assert_eq!(said(&mut s), ["held"]);
    s.install(camera_plan(2), false, [0, 0, 10, 4]);
    s.wheel(&pad(ScrollPhase::Update), (5., 0.), false);
    s.wheel(&pad(ScrollPhase::End), (0., 0.), false);
    s.wheel(&pad(ScrollPhase::Momentum), (5., 0.), false);
    assert!(said(&mut s).is_empty());
    assert_eq!(s.plan.camera.unwrap()[0], 0.);
    s.wheel(&pad(ScrollPhase::Begin), (0., 0.), false);
    assert_eq!(said(&mut s), ["held"]);

    // A terminal that guesses the begin from a pause and tells no stop:
    // the scroll is a wheel's, without a phase, and zooms as one.
    let mut s = camera_stage();
    s.stops = false;
    s.wheel(&pad(ScrollPhase::Begin), (0., 0.), false);
    s.wheel(&pad(ScrollPhase::Update), (5., 0.), false);
    assert!(said(&mut s).is_empty());
    assert_eq!(moved(&mut s).as_deref(), Some("-"));
    let mut ctrl = pad(ScrollPhase::Update);
    ctrl.mods.ctrl = true;
    let out = s.wheel(&ctrl, (0., -130.), false);
    assert_eq!(out.map(|o| o.action), Some("open".to_owned()));
}

/// A stage that nobody draws makes no frame, and its program still hears
/// that the camera came to rest: the clock alone ends the coast, where it
/// would have ended.
#[test]
fn a_coast_that_nobody_draws_still_comes_to_rest() {
    let mut s = camera_stage();
    s.pointer(&pointer(10., Phase::Down));
    s.pointer(&pointer(30., Phase::Move));
    s.pointer(&pointer(30., Phase::Up));
    assert_eq!(said(&mut s), ["held", "coast"]);
    let now = Instant::now();
    assert_eq!(s.phase_due(now), Some(now));
    s.settle_unseen(now);
    assert_eq!(said(&mut s), ["rest"]);
    assert!(s.plan.camera.unwrap()[0] > 100.);
    assert_eq!(s.phase_due(now), None);
}

/// What has the camera comes back from the input's own call and not with a
/// frame: a window that is hidden draws nothing, and its program still
/// hears of the lift. A coast there ends by the clock, which the host says
/// is due, and the render that follows hands the `rest` over.
#[test]
fn the_input_call_hands_the_phase_back_and_a_hidden_stage_comes_to_rest() {
    let mut h = host();
    sources(&mut h);
    let world = json!({"id":"a","src":"ink","r":[0,0,50,30],"world":true,"hit":{"tap":"open"}});
    let plan = json!({"rev":1,"camera":[0,0,1],"views":[world]});
    send(&mut h, &STAGE, &body(&plan));
    h.set_zones(false, true);
    h.render_dirty(&mut |_, _, _| {});
    h.take_events();
    h.set_seen("stage", false);
    let phases = |fx: Vec<Effect>| fx.into_iter().map(phase_of).collect::<Vec<_>>();
    // The window loses the focus while a button holds the camera: cut,
    // and the button brings nothing more. At rest it says nothing.
    let out = h.input(Some("stage"), &pointer(10., Phase::Down));
    assert_eq!(phases(out.effects), ["held"]);
    assert_eq!(phases(h.cancel_cells_input()), ["rest+cut"]);
    assert!(h.cancel_cells_input().is_empty());
    let out = h.input(Some("stage"), &pointer(40., Phase::Move));
    assert!(out.effects.is_empty());
    let out = h.input(Some("stage"), &pointer(40., Phase::Up));
    assert!(out.effects.is_empty());

    let out = h.input(Some("stage"), &pointer(10., Phase::Down));
    assert_eq!(phases(out.effects), ["held"]);
    let out = h.input(Some("stage"), &pointer(30., Phase::Move));
    assert!(out.effects.is_empty());
    let out = h.input(Some("stage"), &pointer(30., Phase::Up));
    assert_eq!(phases(out.effects), ["coast"]);
    assert!(h.has_dirty(), "the coast's end is due");
    h.render_dirty(&mut |_, _, _| {});
    assert_eq!(phases(h.take_events()), ["rest"]);
    assert!(h.motion_due(Instant::now()).is_none());

    // A pinch's and a scroll's calls hand theirs back the same way.
    let pinch = |phase| PinchInput {
        phase,
        x: 10.,
        y: 10.,
        scale: 1.,
        ..Default::default()
    };
    let out = h.pinch("stage", &pinch(PinchPhase::Begin));
    assert_eq!(phases(out.effects), ["held"]);
    let out = h.pinch("stage", &pinch(PinchPhase::Cancel));
    assert_eq!(phases(out.effects), ["rest+cut"]);
    let out = h.scroll("stage", &pad(ScrollPhase::Begin));
    assert_eq!(phases(out.effects), ["held"]);
    let cut = crate::CellsInput {
        cancel: true,
        ..Default::default()
    };
    let out = h.scroll_cells("stage", &pad(ScrollPhase::End), &cut);
    assert_eq!(phases(out.effects), ["rest+cut"]);

    // A scroll that ends where the pointer is by now, over the cells, is
    // the stage's all the same; one that begins there without the end of
    // the stage's is a scroll that nobody saw end.
    let out = h.scroll("stage", &pad(ScrollPhase::Begin));
    assert_eq!(phases(out.effects), ["held"]);
    let out = h.scroll("", &pad(ScrollPhase::End));
    assert_eq!(phases(out.effects), ["rest"]);
    let out = h.scroll("stage", &pad(ScrollPhase::Begin));
    assert_eq!(phases(out.effects), ["held"]);
    let out = h.scroll("", &pad(ScrollPhase::Begin));
    assert_eq!(phases(out.effects), ["rest+cut"]);
    assert!(h.scroll("", &pad(ScrollPhase::End)).effects.is_empty());
}

/// The report as hotty's vectors have it: `phase` beside the revision and
/// the camera, `cut` only where the input was cancelled, and neither after
/// a wheel.
#[test]
fn a_camera_report_is_as_the_vectors_have_it() {
    let keys = |v: &Value| -> Vec<String> {
        let mut keys: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    };
    let x = |v: &Value| v["camera"][0].as_f64().unwrap();
    let mut s = camera_stage();
    s.pointer(&pointer(10., Phase::Down));
    s.pointer(&pointer(30., Phase::Move));
    slow();
    s.pointer(&pointer(30., Phase::Up));
    s.pointer(&pointer(30., Phase::Down));
    s.pointer(&pointer(30., Phase::Cancel));
    let got: Vec<Value> = s.effects("stage", None).into_iter().map(detail).collect();
    assert_eq!(got.len(), 4, "{got:?}");
    // held where it was pressed, before anything moved.
    assert_eq!(keys(&got[0]), ["camera", "phase", "rev"]);
    assert_eq!((got[0]["rev"].as_i64(), x(&got[0])), (Some(1), 0.));
    assert_eq!(got[0]["phase"], "held");
    // rest where it was let go: no `cut`.
    assert_eq!(keys(&got[1]), ["camera", "phase", "rev"]);
    assert_eq!((got[1]["phase"].as_str(), x(&got[1])), (Some("rest"), 20.));
    assert_eq!(keys(&got[3]), ["camera", "cut", "phase", "rev"]);
    assert_eq!(got[3]["cut"], true);
    let notch = ScrollInput {
        x: 10.,
        y: 10.,
        ..Default::default()
    };
    s.wheel(&notch, (0., -12.), false);
    let now = Instant::now();
    s.advance(now, Duration::from_millis(16), false);
    let e = s.camera_moved("stage", now + Duration::from_millis(121));
    assert_eq!(keys(&detail(e.unwrap())), ["camera", "rev"]);
}

/// A camera lets the user pan the world by dragging, and asks for no view
/// under the press (SPEC §9.12): on the ground of a stage with a camera,
/// or on a view without a map, a button or a finger holds the camera, pans
/// it and lets it coast or rest. Such a press taps nothing and commits no
/// action. Without a camera it is nothing, as before.
#[test]
fn a_press_on_the_ground_pans_a_stage_with_a_camera() {
    let ground = || {
        let plan: Plan = serde_json::from_value(json!({"rev":1,"camera":[0,0,1],"views":[
            {"id":"a","src":"ink","r":[0,0,50,30],"world":true,"hit":{"tap":"open"}},
            {"id":"b","src":"ink","r":[60,0,20,30],"world":true}
        ]}))
        .unwrap();
        let mut s = Stage {
            scale: 1.,
            stops: true,
            ..Default::default()
        };
        s.install(plan, false, [0, 0, 10, 4]);
        s
    };
    for (what, x) in [("the ground", 90.), ("a view without a map", 70.)] {
        // A button: held before anything moves, and at rest where it is
        // let go.
        let mut s = ground();
        assert!(s.pointer(&pointer(x, Phase::Down)).is_none());
        assert_eq!(said(&mut s), ["held"], "{what}");
        s.pointer(&pointer(x + 20., Phase::Move));
        slow();
        assert!(s.pointer(&pointer(x + 20., Phase::Up)).is_none());
        assert_eq!(said(&mut s), ["rest"], "{what}");
        assert_eq!(s.plan.camera.unwrap(), [20., 0., 1.], "{what}");

        // A finger that throws it: the camera coasts.
        let mut s = ground();
        s.pointer(&finger(1, x, Phase::Down));
        s.pointer(&finger(1, x + 20., Phase::Move));
        s.pointer(&finger(1, x + 20., Phase::Up));
        assert_eq!(said(&mut s), ["held", "coast"], "{what}");

        // A click there taps nothing: no action, and the stage goes on
        // taking input.
        let mut s = ground();
        s.pointer(&pointer(x, Phase::Down));
        assert!(s.pointer(&pointer(x, Phase::Up)).is_none(), "{what}");
        assert_eq!(said(&mut s), ["held", "rest"], "{what}");
        assert!(s.pending.is_empty(), "{what}");

        // The middle button moves it too, as it does on a view.
        let mut s = ground();
        let middle = |x, phase| PointerInput {
            button: 1,
            ..pointer(x, phase)
        };
        s.pointer(&middle(x, Phase::Down));
        s.pointer(&middle(x + 20., Phase::Move));
        slow();
        s.pointer(&middle(x + 20., Phase::Up));
        assert_eq!(s.plan.camera.unwrap()[0], 20., "{what}");

        // Alt with a mouse is the program's there as anywhere, and the
        // secondary button is not the stage's.
        let mut s = ground();
        let mut alt = pointer(x, Phase::Down);
        alt.mods.alt = true;
        s.pointer(&alt);
        let right = PointerInput {
            button: 2,
            ..pointer(x, Phase::Down)
        };
        s.pointer(&right);
        assert!(said(&mut s).is_empty(), "{what}");
        assert!(s.drag.is_none(), "{what}");
    }

    // A stage without a camera: nothing, as before.
    let mut s = stage();
    assert!(s.pointer(&pointer(55., Phase::Down)).is_none());
    assert!(s.drag.is_none());
    s.pointer(&pointer(75., Phase::Move));
    assert!(s.pointer(&pointer(75., Phase::Up)).is_none());
    assert_eq!(s.pose[0].r[0], 0.);
}

/// The display's frame at 120 Hz.
const FRAME: Duration = Duration::from_nanos(8_333_333);

/// What a host does at one of its frames: a stage that is due makes its
/// pose. The place of its first view, or none when it was not due.
fn comes(s: &mut Stage, now: Instant) -> Option<f32> {
    s.due.filter(|t| *t <= now)?;
    s.advance(now, FRAME, false);
    Some(s.pose[0].r[0])
}

/// A stage whose views go 210 px to the right in 175 ms from `start`, by
/// the host's own curve.
fn mover(start: Instant) -> Stage {
    let mut s = stage();
    let from = s.pose.clone();
    let mut to = from.clone();
    to.iter_mut().for_each(|v| v.r[0] += 210.);
    s.fly(from, to.clone(), [0.; 2], 175, [0., 1.], None, Some(to));
    s.flight.as_mut().unwrap().start = start;
    s.due = Some(start);
    s
}

/// Where `mover` is `frames` frames of the display after its start.
fn curve(frames: u32) -> f32 {
    let t = (FRAME * frames).as_secs_f32() / 0.175;
    210. * (1. - (1. - t.min(1.)).powi(3))
}

/// How late a host is at its `k`th frame, up to `most` microseconds: a
/// timer armed in whole milliseconds, a loop slow to wake.
fn late(k: u32, most: u64) -> Duration {
    Duration::from_micros(u64::from(k.wrapping_mul(2_654_435_761) >> 8) % most)
}

/// A host that comes at every frame of its display gets a new pose at
/// each, and each is the pose of its frame: how late the host was at one
/// frame moves neither that pose nor the next.
#[test]
fn a_stage_steps_at_every_frame_of_a_steady_clock() {
    let start = Instant::now();
    let mut s = mover(start);
    let first = late(0, 400);
    for k in 0..=20 {
        let now = start + FRAME * k + late(k, 400);
        let x = comes(&mut s, now).unwrap_or_else(|| panic!("no pose at frame {k}"));
        // The grid stands where the first frame came.
        let at = 210. * (1. - (1. - (FRAME * k + first).as_secs_f32() / 0.175).powi(3));
        assert!((x - at).abs() < 0.05, "frame {k}: {x}, the curve has {at}");
    }
    assert!(s.flight.is_some());
    assert_eq!(comes(&mut s, start + FRAME * 22), Some(210.));
    assert!(s.flight.is_none());
}

/// A host with a timer comes when the stage says, and late by what its
/// timer adds: the poses stay an interval apart, and so do the times they
/// are made at.
#[test]
fn a_stage_keeps_the_displays_rate_on_a_late_timer() {
    let start = Instant::now();
    let mut s = mover(start);
    let (mut now, mut made) = (start, Vec::new());
    for k in 0..=20 {
        let x = comes(&mut s, now).expect("it comes when the stage is due");
        assert!(
            (x - curve(k)).abs() < 0.05,
            "frame {k}: {x}, the curve has {}",
            curve(k)
        );
        made.push(now);
        now = s.due.expect("it moves") + late(k, 1300);
    }
    // Twenty intervals, and no more than the last timer's lateness on top.
    let took = made[20].duration_since(made[0]);
    assert!(took < FRAME * 20 + Duration::from_micros(1300), "{took:?}");
}

/// A frame that the host lost is not made up for: the next pose is the
/// one of its time, and the one after it comes an interval later.
#[test]
fn a_stage_skips_to_the_time_of_a_frame_that_comes_late() {
    let start = Instant::now();
    let mut s = mover(start);
    assert_eq!(comes(&mut s, start), Some(0.));
    let stall = FRAME * 5 + Duration::from_millis(3);
    let x = comes(&mut s, start + stall).expect("due long ago");
    let at = 210. * (1. - (1. - stall.as_secs_f32() / 0.175).powi(3));
    assert!((x - at).abs() < 0.05, "{x}, the curve has {at}");
    let next = comes(&mut s, start + stall + FRAME + late(1, 400)).expect("an interval later");
    let at = 210. * (1. - (1. - (stall + FRAME).as_secs_f32() / 0.175).powi(3));
    assert!((next - at).abs() < 0.05, "{next}, the curve has {at}");
}

/// The camera's coast goes by the same clock: a pose at every frame, each
/// where the coast is at its frame.
#[test]
fn a_coast_steps_at_every_frame_of_a_steady_clock() {
    let start = Instant::now();
    let mut s = camera_stage();
    s.coast = Some((start, [600., 0.]));
    s.due = Some(start);
    let x0 = s.plan.camera.unwrap()[0];
    for k in 0..=20 {
        let now = start + FRAME * k + late(k, 400);
        assert!(s.due.is_some_and(|t| t <= now), "no pose at frame {k}");
        s.advance(now, FRAME, false);
        // The grid stands where the first frame came.
        let t = (FRAME * k + late(0, 400)).as_secs_f32();
        let at = x0 + 600. * 0.275 * (1. - (-t / 0.275).exp());
        let x = s.plan.camera.unwrap()[0];
        assert!((x - at).abs() < 0.05, "frame {k}: {x}, the coast has {at}");
    }
}

/// Where `mover` is `after` its start.
fn curve_at(after: Duration) -> f32 {
    210. * (1. - (1. - (after.as_secs_f32() / 0.175).min(1.)).powi(3))
}

/// A host that draws by its display's clock names the time each frame is
/// shown at, and gets the pose of that time at every frame, whatever the
/// interval it was told: here a display at 8.1 ms. Naming a frame again
/// makes nothing, and the timer is not asked for while the frames come.
#[test]
fn a_stage_makes_the_pose_of_the_time_its_host_names() {
    let start = Instant::now();
    let mut s = mover(start);
    let (tick, lead, slack) = (
        Duration::from_micros(8100),
        Duration::from_millis(12),
        FRAME / 4,
    );
    for k in 0..=15 {
        let now = start + tick * k + late(k, 400);
        assert!(s.frame_at(now, start + tick * k + lead, slack));
        let x = comes(&mut s, now).unwrap_or_else(|| panic!("no pose at frame {k}"));
        let at = curve_at(tick * k + lead);
        assert!((x - at).abs() < 0.05, "frame {k}: {x}, the curve has {at}");
        let again = now + Duration::from_millis(1);
        assert!(s.frame_at(
            again,
            start + tick * k + lead + Duration::from_micros(30),
            slack
        ));
        assert_eq!(comes(&mut s, again), None, "frame {k} named again");
        assert!(s.due.is_some_and(|t| t >= now + Duration::from_millis(50)));
    }
    // A time before the last pose is that pose's.
    let now = start + tick * 16;
    assert!(s.frame_at(
        now,
        start + tick * 15 + lead - Duration::from_millis(1),
        slack
    ));
    assert_eq!(comes(&mut s, now), None);
}

/// The host's clock stops while a stage moves (a window that is not
/// drawn): the timer finds the move, which skips to its time, goes on by
/// the grid and lands.
#[test]
fn a_stage_whose_host_stops_naming_frames_lands_by_the_grid() {
    let start = Instant::now();
    let mut s = mover(start);
    let lead = Duration::from_millis(12);
    s.lead = lead;
    assert!(s.frame_at(start, start + lead, FRAME / 4));
    assert!(comes(&mut s, start).is_some());
    let due = s.due.expect("the timer has a time");
    assert!(due >= start + Duration::from_millis(50) && due <= start + Duration::from_millis(70));
    let x = comes(&mut s, due).expect("due");
    let at = curve_at(due.duration_since(start) + lead);
    assert!((x - at).abs() < 0.05, "{x}, the curve has {at}");
    let mut now = s.due.expect("it moves");
    assert_eq!(now, due + (FRAME - FRAME / 2));
    for _ in 0..30 {
        comes(&mut s, now).expect("due");
        let Some(next) = s.due.filter(|_| s.flight.is_some()) else {
            break;
        };
        assert_eq!(next, now + FRAME);
        now = next;
    }
    assert!(s.flight.is_none());
    assert_eq!(s.pose[0].r[0], 210.);
}

/// A pose that no call named is of the time now and the lead that the host
/// gave while no stage moved: how long such a pose waits for its frame. A
/// name during a move, which is of a later frame, leaves that lead alone,
/// so a new plan's first pose in the middle of a move is not a frame ahead
/// and the name that follows it is not behind it.
#[test]
fn a_pose_that_no_call_named_is_of_the_lead_given_at_rest() {
    let start = Instant::now();
    let (tick, lead) = (Duration::from_micros(8100), Duration::from_millis(8));
    let named = Duration::from_millis(16);
    let mut rest = stage();
    assert!(!rest.frame_at(start, start + lead, FRAME / 4));
    assert_eq!(rest.lead, lead);

    let mut s = mover(start);
    s.lead = lead;
    let x = comes(&mut s, start).expect("due");
    assert!((x - curve_at(lead)).abs() < 0.05, "{x}");
    assert!(s.frame_at(start + tick, start + tick + named, FRAME / 4));
    assert_eq!(s.lead, lead, "a name is no lead");
    let x = comes(&mut s, start + tick).expect("due");
    assert!((x - curve_at(tick + named)).abs() < 0.05, "{x}");

    // A new plan two frames on: its first pose is of now and the lead,
    // and the next name, a frame after the last, is ahead of it and makes
    // the pose of its time.
    let now = start + tick * 2;
    let from = s.pose.clone();
    let mut to = from.clone();
    to.iter_mut().for_each(|v| v.r[0] += 210.);
    s.fly(from, to, [0.; 2], 175, [0., 1.], None, None);
    s.flight.as_mut().unwrap().begun = true;
    s.advance(now, FRAME, false);
    assert_eq!(s.grid, Some(now + lead));
    assert!(s.frame_at(now, now + named, FRAME / 4));
    assert_eq!(s.named, Some(now + named));
    s.advance(now, FRAME, false);
    assert_eq!(s.grid, Some(now + named));
}

/// A move begins when its first scene is on the screen (SPEC §9.14), and a
/// terminal says when that is. The first pose was made for a time the host
/// could only assume; shown at another, it is the pose of that one: the
/// step from it to the second pose is one frame of the display, however
/// late or early the first came, the last pose is the plan's, and the
/// move is as long as it was, begun that much later. Until the terminal
/// says it, the first pose stands and a name asks for nothing. The same
/// for a plan that comes in the middle of a move.
#[test]
fn a_moves_first_pose_is_of_the_time_its_scene_is_shown() {
    let (tick, lead) = (Duration::from_micros(8100), Duration::from_millis(8));
    // The first scene of the move `s`, made at `now`: its pose's time.
    let first = |s: &mut Stage, now: Instant| {
        s.advance(now, FRAME, false);
        let pose = s.grid.expect("it moves");
        s.flight.as_mut().unwrap().hold = Some(Hold {
            sequence: 7,
            pose,
            at: pose,
            end: now + HOLD_MAX,
        });
        pose
    };
    // From the first scene on: shown `off` ms from the time assumed, and
    // then a name at every frame of the display. The poses' progress.
    let run = |s: &mut Stage, now: Instant, pose: Instant, off: i64| {
        let begun = s.flight.as_ref().unwrap().start;
        let x0 = s.pose[0].r[0];
        // A frame of the display comes before the terminal has said it.
        let soon = now + Duration::from_millis(1);
        assert!(s.frame_at(soon, pose + tick, FRAME / 4));
        s.advance(soon, FRAME, false);
        assert_eq!(s.pose[0].r[0], x0, "{off}: nothing runs ahead of it");
        // Neither an older scene is its first.
        s.first_shown(6, pose);
        assert!(s.flight.as_ref().unwrap().hold.is_some());
        let shown = if off >= 0 {
            pose + Duration::from_millis(off as u64)
        } else {
            pose - Duration::from_millis(-off as u64)
        };
        s.first_shown(7, shown);
        let start = s.flight.as_ref().unwrap().start;
        if off >= 0 {
            assert_eq!(start, begun + Duration::from_millis(off as u64));
        } else {
            assert_eq!(start, begun - Duration::from_millis(-off as u64));
        }
        let mut xs = vec![x0];
        let mut at = shown;
        for k in 1..60 {
            at = shown + tick * k;
            // The name comes a little before its frame, late or early.
            let now = at - lead + late(k, 400);
            assert!(s.frame_at(now, at, FRAME / 4), "{off}: frame {k}");
            s.advance(now, FRAME, false);
            xs.push(s.pose[0].r[0]);
            if s.flight.is_none() {
                break;
            }
        }
        (xs, start, at)
    };
    for off in [0, 5, 12, 40, -5] {
        // A move of 175 ms from rest.
        let start = Instant::now();
        let mut s = mover(start);
        s.lead = lead;
        let pose = first(&mut s, start);
        assert_eq!(pose, start + lead);
        let (xs, begun, end) = run(&mut s, start, pose, off);
        for (k, x) in xs.iter().enumerate() {
            let at = curve_at(lead + tick * k as u32);
            assert!(
                (x - at).abs() < 0.05,
                "{off}: frame {k}: {x}, the curve has {at}"
            );
        }
        assert_eq!(*xs.last().unwrap(), 210., "{off}: the plan's last pose");
        let length = Duration::from_millis(175);
        assert!(
            end >= begun + length && end < begun + length + tick,
            "{off}"
        );

        // A second plan 40 ms into a move: a move of its own, from what
        // is on the screen.
        let mut s = mover(start);
        s.lead = lead;
        let now = start + Duration::from_millis(40);
        assert!(s.frame_at(now, now + lead, FRAME / 4));
        s.advance(now, FRAME, false);
        let from = s.pose.clone();
        let x = from[0].r[0];
        let mut to = from.clone();
        to.iter_mut().for_each(|v| v.r[0] += 100.);
        s.fly(from, to, [0.; 2], 175, [0., 1.], None, None);
        let f = s.flight.as_mut().unwrap();
        (f.begun, f.start) = (true, now);
        let pose = first(&mut s, now);
        assert_eq!(pose, now + lead);
        let (xs, begun, end) = run(&mut s, now, pose, off);
        let step = |k: u32| 100. * (curve_at(lead + tick * k) / 210.);
        for (k, got) in xs.iter().enumerate() {
            let at = x + step(k as u32);
            assert!(
                (got - at).abs() < 0.05,
                "{off}: second plan, frame {k}: {got}, {at}"
            );
        }
        assert!((xs.last().unwrap() - (x + 100.)).abs() < 0.01, "{off}");
        assert!(
            end >= begun + length && end < begun + length + tick,
            "{off}"
        );
    }
}

/// The terminal says when the first scene is shown as it predicts it at
/// the swap, names the next frame, and a frame later says what the display
/// did: the last word counts. The move's start and the pose made meanwhile
/// move by the difference, so a prediction a frame or two off, either way,
/// costs neither a pose that stands nor one that jumps: every step is one
/// frame of the display. The time of a scene that is no move's first says
/// nothing.
#[test]
fn a_better_time_for_a_moves_first_scene_moves_what_was_made_since() {
    let (tick, lead) = (Duration::from_micros(8100), Duration::from_millis(8));
    for frames_off in [0i32, 1, 2, -1] {
        let start = Instant::now();
        let mut s = mover(start);
        s.lead = lead;
        s.advance(start, FRAME, false);
        let pose = s.grid.expect("it moves");
        s.flight.as_mut().unwrap().hold = Some(Hold {
            sequence: 7,
            pose,
            at: pose,
            end: start + HOLD_MAX,
        });
        let mut xs = vec![s.pose[0].r[0]];
        // The swap: predicted 3 ms after the time assumed; then the name.
        let guess = pose + Duration::from_millis(3);
        s.first_shown(7, guess);
        let now = start + Duration::from_millis(4);
        assert!(s.frame_at(now, guess + tick, FRAME / 4));
        s.advance(now, FRAME, false);
        xs.push(s.pose[0].r[0]);
        // A frame on: what the display did, and the name after it.
        let shown = if frames_off >= 0 {
            guess + tick * frames_off as u32
        } else {
            guess - tick * (-frames_off) as u32
        };
        s.first_shown(8, shown + Duration::from_millis(50));
        s.first_shown(7, shown);
        let begun = s.flight.as_ref().unwrap().start;
        assert_eq!(begun + (pose - start), shown, "{frames_off}");
        assert_eq!(s.grid, Some(shown + tick), "{frames_off}");
        for k in 2..60 {
            let at = shown + tick * k;
            let now = at - lead + late(k, 400);
            assert!(s.frame_at(now, at, FRAME / 4), "{frames_off}: frame {k}");
            s.advance(now, FRAME, false);
            xs.push(s.pose[0].r[0]);
            if s.flight.is_none() {
                break;
            }
        }
        for (k, x) in xs.iter().enumerate() {
            let at = curve_at(lead + tick * k as u32);
            assert!(
                (x - at).abs() < 0.05,
                "{frames_off}: frame {k}: {x}, the curve has {at}"
            );
        }
        assert_eq!(*xs.last().unwrap(), 210.);
    }
}

/// `first_frame` of a terminal that says when a scene is shown.
fn first_frame_timed() -> Host {
    let mut h = parts_host();
    h.set_tells_shown(true);
    h.set_tells_shown_time(true);
    cells_at((5, 3), &mut h);
    let view = |id: &str| json!([{"id":id,"cells":"grid","part":[0,1,10,2]}]);
    stage_at((5, 3), &mut h, 1, json!({"ms":0,"views":view("a")}));
    drawn(&mut h);
    drawn(&mut h);
    let plan = json!({"ms":200,"shift":[-40,0],"views":view("b")});
    stage_at((5, 3), &mut h, 2, plan);
    h.cells_shown(h.cells_mark());
    drawn(&mut h);
    h
}

/// The word never comes (a window that is not drawn, a scene that was
/// dropped): the move stands in its first pose for a second at most, goes
/// on from there by the host's own clock, whole, and lands; `landed` is
/// told once.
#[test]
fn a_move_whose_first_scene_is_never_said_to_be_shown_lands() {
    let mut h = first_frame_timed();
    landed(&mut h);
    let stood = progress(&h);
    let stage = h
        .surfaces
        .get_mut("stage")
        .unwrap()
        .motion
        .as_mut()
        .unwrap();
    let hold = stage.flight.as_mut().unwrap().hold.as_mut().unwrap();
    assert!(hold.end > Instant::now() + Duration::from_millis(900));
    assert!(hold.end <= Instant::now() + HOLD_MAX);
    // The second is over.
    hold.end = Instant::now();
    assert!(h.next_frame().is_some(), "the host is asked for it");
    std::thread::sleep(Duration::from_millis(30));
    drawn(&mut h);
    let on = progress(&h);
    assert!(on > stood && on < 1., "it goes on from {stood}: {on}");
    assert_eq!(landed(&mut h), 0);
    std::thread::sleep(Duration::from_millis(250));
    drawn(&mut h);
    std::thread::sleep(Duration::from_millis(30));
    drawn(&mut h);
    assert!(
        h.surfaces["stage"]
            .motion
            .as_ref()
            .unwrap()
            .flight
            .is_none()
    );
    assert_eq!(landed(&mut h), 1);
    drawn(&mut h);
    assert_eq!(landed(&mut h), 0, "once");
}

/// A terminal that says when a scene is shown says it for every first
/// scene: a move then stands in its first pose until it does, and goes on
/// from the time it names. One that never says it gets a move that goes
/// on for two frames before it waits.
#[test]
fn a_move_stands_in_its_first_pose_for_a_terminal_that_says_when_it_is_shown() {
    let hold = |h: &Host| {
        let f = h.surfaces["stage"].motion.as_ref().unwrap().flight.as_ref();
        let f = f.unwrap();
        f.hold.as_ref().map(|x| (x.sequence, x.pose, x.at, f.start))
    };
    let h = first_frame(true);
    let (_, pose, at, _) = hold(&h).expect("it waits for its first scene");
    assert!(at > pose, "two frames on");

    let mut h = first_frame_timed();
    let (first, pose, at, begun) = hold(&h).expect("it waits for its first scene");
    assert_eq!(at, pose, "it stands in its first pose");
    let generation = h.surfaces["stage"].motion.as_ref().unwrap().retained;
    let stood = progress(&h);
    std::thread::sleep(Duration::from_millis(30));
    drawn(&mut h);
    assert_eq!(progress(&h), stood);
    h.scene_shown_in("stage", generation, first - 1, 0);
    h.scene_shown_in("stage", generation + 1, first, 0);
    assert!(hold(&h).is_some(), "neither an older scene nor another's");
    // Shown 5 ms from now: the pose it has is the pose of that time.
    let before = Instant::now();
    h.scene_shown_in("stage", generation, first, 5000);
    let after = Instant::now();
    assert!(hold(&h).is_none());
    let stage = h.surfaces["stage"].motion.as_ref().unwrap();
    let start = stage.flight.as_ref().unwrap().start;
    let ms5 = Duration::from_millis(5);
    assert!(start >= begun + (before + ms5 - pose) && start <= begun + (after + ms5 - pose));
    let shown = stage.grid.expect("it moves");
    assert!(shown >= before + ms5 && shown <= after + ms5);
    // The frame after it is named and made: one frame of the display on.
    assert!(h.frame_shown_in(ms5 + Duration::from_micros(8100)));
    assert!(!drawn(&mut h).is_empty());
    let stage = h.surfaces["stage"].motion.as_ref().unwrap();
    let step = stage.grid.unwrap() - shown;
    assert!(
        step > Duration::from_micros(8000) && step < Duration::from_micros(8300),
        "{step:?}"
    );
}

/// A time that was named and that no render used is of a frame long shown.
/// The next pose is of its own time, on the grid again, and a move that
/// begins takes no name from before it.
#[test]
fn a_frames_time_that_no_render_used_counts_for_nothing() {
    let start = Instant::now();
    let mut s = mover(start);
    let lead = Duration::from_millis(12);
    s.lead = lead;
    assert!(s.frame_at(start, start + lead, FRAME / 4));
    // No render came for it: 100 ms on, one comes by the timer.
    let late = Duration::from_millis(100);
    let x = comes(&mut s, start + late).expect("due");
    assert!((x - curve_at(late + lead)).abs() < 0.05, "{x}");
    let due = s.due.expect("it moves");
    assert!(due <= start + late + FRAME, "by the grid, not after a rest");

    let mut s = mover(start);
    assert!(s.frame_at(start, start + lead, FRAME / 4));
    let from = s.pose.clone();
    let mut to = from.clone();
    to.iter_mut().for_each(|v| v.r[0] += 210.);
    s.fly(from, to, [0.; 2], 175, [0., 1.], None, None);
    assert!(s.named.is_none());
}

/// `landed` says that a move is over (SPEC §9.14). Its last pose is made
/// ahead of its time, for the frame that shows it: the program hears
/// `landed` when that time has come. The host is woken for it and makes no
/// picture, and what the program does to the stage before then comes after
/// the `landed` of the move it ends.
#[test]
fn landed_is_told_when_the_time_of_the_last_pose_has_come() {
    // A move of 200 ms, 170 ms on; the frame to come is shown 60 ms on.
    let last_pose = || {
        let mut h = first_frame(false);
        landed(&mut h);
        std::thread::sleep(Duration::from_millis(170));
        assert!(h.frame_shown_in(Duration::from_millis(60)));
        assert!(!drawn(&mut h).is_empty());
        assert!(!h.stage_moves(), "the last pose is made");
        assert_eq!(landed(&mut h), 0, "its time has not come");
        h
    };
    let mut h = last_pose();
    let wake = h.next_frame().expect("the host is woken for it");
    assert!(wake <= Instant::now() + Duration::from_millis(60));
    std::thread::sleep(Duration::from_millis(65));
    assert!(drawn(&mut h).is_empty(), "no picture for it");
    assert_eq!(landed(&mut h), 1);
    drawn(&mut h);
    assert_eq!(landed(&mut h), 0, "once");

    // A plan in between: the move it takes the place of is over, and its
    // `landed`, with its revision, is the first thing the program hears.
    let mut h = last_pose();
    let view = json!([{"id":"c","cells":"grid","part":[0,1,10,2]}]);
    let plan = json!({"ms":200,"shift":[-40,0],"views":view,"rev":3});
    h.set_cursor(5, 3);
    let place = [
        ("a", "place"),
        ("s", "stage"),
        ("c", "10"),
        ("r", "4"),
        ("C", "1"),
        ("motion", "1"),
        ("z", "1"),
    ];
    let said = h.handle(&Message::new(place.into_iter().collect(), body(&plan)));
    let revs: Vec<_> = said
        .into_iter()
        .chain(h.take_events())
        .filter_map(|e| {
            let Effect::Reply(bytes) = e else { return None };
            let hotty::Fed::Complete(m) = hotty::Decoder::new().feed(&bytes) else {
                return None;
            };
            (m.get("e") == Some("landed")).then(|| m.payload.clone())
        })
        .collect();
    assert_eq!(revs, [body(&json!({"rev":2}))]);
    std::thread::sleep(Duration::from_millis(65));
    drawn(&mut h);
    assert_eq!(landed(&mut h), 0, "the new move has not landed");
}

/// The events among `fx` in their order: each by its kind, a `camera` with
/// what has it and a `landed` with its plan's revision.
fn heard(fx: impl IntoIterator<Item = Effect>) -> Vec<String> {
    fx.into_iter()
        .filter_map(|e| {
            let Effect::Reply(bytes) = e else { return None };
            let hotty::Fed::Complete(m) = hotty::Decoder::new().feed(&bytes) else {
                return None;
            };
            let kind = m.get("e")?.to_string();
            let v: Value = rmp_serde::from_slice(&m.payload).unwrap_or(Value::Null);
            let of = v.get("phase").or_else(|| v.get("rev"));
            Some(match of {
                Some(Value::String(of)) => format!("{kind} {of}"),
                Some(of) => format!("{kind} {of}"),
                None => kind,
            })
        })
        .collect()
}

/// A plan with no way to go lands where its stage is drawn, as a plan
/// always did: not while the terminal holds an update open and the stage
/// waits for its end. One in no time has no `landed`.
#[test]
fn a_plan_with_no_way_to_go_lands_where_it_is_drawn() {
    let run = |ms: u32, reduced: bool| {
        let mut h = parts_host();
        h.set_reduced_motion(reduced);
        cells_at((5, 3), &mut h);
        let view = |id: &str| json!([{"id":id,"cells":"grid","part":[0,1,10,2]}]);
        stage_at((5, 3), &mut h, 1, json!({"ms":0,"views":view("a")}));
        drawn(&mut h);
        drawn(&mut h);
        h.take_events();
        h.set_updating(true);
        let plan = json!({"ms":ms,"shift":[-40,0],"views":view("b")});
        stage_at((5, 3), &mut h, 2, plan);
        drawn(&mut h);
        let held = heard(h.take_events());
        h.set_updating(false);
        h.cells_shown(h.cells_mark());
        drawn(&mut h);
        let shown = heard(h.take_events());
        drawn(&mut h);
        (held, shown, heard(h.take_events()))
    };
    let none = Vec::<String>::new;
    assert_eq!(
        run(200, true),
        (none(), vec!["landed 2".to_string()], none())
    );
    assert_eq!(run(0, false), (none(), none(), none()));
    assert_eq!(run(0, true), (none(), none(), none()));
}

/// Between a move's last pose and its time, the user takes the stage in
/// hand, or the program sends its document anew: the move is over, and its
/// `landed` is the first thing heard, once, with its revision.
#[test]
fn landed_goes_before_a_gesture_and_a_new_document() {
    // A move of 200 ms, 170 ms on; the frame to come is shown 60 ms on.
    let last_pose = || {
        let mut h = parts_host();
        h.set_zones(false, true);
        cells_at((5, 3), &mut h);
        let plan = |id: &str, ms: u32| {
            json!({"ms":ms,"camera":[0,0,1],
                "views":[{"id":id,"cells":"grid","part":[0,1,10,2]}]})
        };
        stage_at((5, 3), &mut h, 1, plan("a", 0));
        drawn(&mut h);
        drawn(&mut h);
        let mut next = plan("b", 200);
        next["shift"] = json!([-40, 0]);
        stage_at((5, 3), &mut h, 2, next);
        h.cells_shown(h.cells_mark());
        drawn(&mut h);
        h.take_events();
        std::thread::sleep(Duration::from_millis(170));
        assert!(h.frame_shown_in(Duration::from_millis(60)));
        assert!(!drawn(&mut h).is_empty());
        assert!(!h.stage_moves(), "the last pose is made");
        assert_eq!(heard(h.take_events()), [""; 0], "its time has not come");
        h
    };
    let rest = |h: &mut Host| {
        std::thread::sleep(Duration::from_millis(65));
        drawn(h);
        let said = heard(h.take_events());
        said.into_iter()
            .filter(|e| e.starts_with("landed"))
            .collect::<Vec<_>>()
    };

    // A pointer that only passes over takes nothing in hand.
    let mut h = last_pose();
    let out = h.input(Some("stage"), &pointer(10., Phase::Move));
    assert_eq!(heard(out.effects), [""; 0]);
    assert_eq!(rest(&mut h), ["landed 2"]);

    let mut h = last_pose();
    let out = h.input(Some("stage"), &pointer(10., Phase::Down));
    assert_eq!(heard(out.effects), ["landed 2", "camera held"]);
    let out = h.input(Some("stage"), &pointer(40., Phase::Move));
    assert_eq!(heard(out.effects), [""; 0]);
    assert_eq!(rest(&mut h), [""; 0], "once");

    let mut h = last_pose();
    let doc = [("a", "doc"), ("s", "stage")];
    let said = h.handle(&Message::new(
        doc.into_iter().collect(),
        b"<body></body>".to_vec(),
    ));
    assert_eq!(heard(said.into_iter().chain(h.take_events())), ["landed 2"]);
    std::thread::sleep(Duration::from_millis(65));
    drawn(&mut h);
    assert_eq!(heard(h.take_events()), [""; 0], "once");
}

/// What a terminal asks: whether a clock moves a stage, and the call that
/// names its frame's time makes a moving stage due.
#[test]
fn a_host_says_whether_a_stage_moves_and_takes_its_frames_time() {
    let mut rest = parts_host();
    assert!(!rest.stage_moves());
    assert!(!rest.frame_shown_in(Duration::ZERO));

    let mut h = first_frame(false);
    assert!(h.stage_moves());
    let before = progress(&h);
    assert!(h.frame_shown_in(Duration::from_millis(40)));
    assert!(h.has_dirty());
    drawn(&mut h);
    // The pose is 40 ms on, not where the move is now.
    let stage = h.surfaces["stage"].motion.as_ref().unwrap();
    let at = stage.grid.expect("it moves");
    assert!(
        at >= Instant::now() + Duration::from_millis(20),
        "the pose is of the time named"
    );
    assert!(stage.flight.as_ref().unwrap().progress(at).0 > before);
    std::thread::sleep(Duration::from_millis(260));
    drawn(&mut h);
    assert!(!h.stage_moves());
    assert!(!h.frame_shown_in(Duration::ZERO));
}

/// A stage's picture of a part of a surface is that part, pixel for pixel:
/// the whole of it, rows of its whole width, and a part with an offset
/// that is narrower than the surface.
#[test]
fn a_picture_is_the_part_it_was_taken_of() {
    let (w, h) = (7u32, 5u32);
    let rgba: Vec<u8> = (0..w * h * 4).map(|i| (i * 31 % 251) as u8).collect();
    for part in [
        [0, 0, 7, 5],
        [0, 2, 7, 3],
        [2, 1, 4, 3],
        [6, 4, 1, 1],
        [0, 0, 1, 5],
    ] {
        let [left, top, pw, ph] = part;
        let mut want = Vec::new();
        for y in top..top + ph {
            for x in left..left + pw {
                let i = ((y * w + x) * 4) as usize;
                want.extend_from_slice(&rgba[i..i + 4]);
            }
        }
        assert_eq!(super::render::copy_part(&rgba, w, part), want, "{part:?}");
    }
}
