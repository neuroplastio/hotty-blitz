//! The pose a stage is in through gestures, and the host's handling of
//! stages, sources and cells. tests/motion.rs has what a program sees.

use super::*;
use crate::{
    Config, Damage, Frame,
    input::{Device, Phase, PointerInput, ScrollInput},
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
    s.install(serde_json::from_value(plan()).unwrap(), false);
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
    assert_eq!(s.advance(done, Duration::from_millis(16))[0].r[0], 40.5);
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
    assert!(s.wheel(&scroll, (10., 0.)).is_none());
    assert!(s.wheel(&scroll, (10., 20.)).is_none());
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
            (0., -130.)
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
    );
    assert_eq!(pose[0].r[0], 0.);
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
    let mut p = Plan::read(&body(&value)).unwrap();
    p.bind([0, 0, 5, 2], (10., 15.)).unwrap();
    let mut s = Stage {
        scale: 1.,
        ..Default::default()
    };
    s.install(p, false);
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
    );
    assert!(s.live_cell_at([20., 10.]));
}
#[test]
fn cells_give_way_to_a_prepared_view_and_go_all_the_way_without_one() {
    for (src, late) in [("ink", false), ("", true)] {
        let mut value = plan();
        value["views"][0] = json!({"id":"a","cells":"grid","hit":{"left":"next"}});
        value["routes"]["next"]["views"][0]["src"] = json!(src);
        let mut p = Plan::read(&body(&value)).unwrap();
        p.bind([0, 0, 5, 2], (10., 15.)).unwrap();
        let mut s = Stage {
            scale: 1.,
            ..Default::default()
        };
        s.install(p, false);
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
    assert!(Plan::read(&body(&ok)).is_ok());
    let mut trailing = body(&ok);
    trailing.push(0xc0);
    assert!(Plan::read(&trailing).is_err());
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
        assert!(Plan::read(&body(&value)).is_err(), "{value}");
    }
    let route: Plan = Plan::read(&body(
        &json!({"rev":1,"views":[],"routes":{"x":{"views":[]}}}),
    ))
    .unwrap();
    let r = &route.routes["x"];
    assert_eq!((route.ms, r.distance, r.threshold), (300, 140., 42.));
}
#[test]
fn every_commit_holds_the_stage_until_the_programs_answer() {
    let plan = |rev: i64, ack: &str| -> Plan {
        Plan::read(&body(&json!({"rev":rev,"ms":0,"ack":ack,"views":[
            {"id":"a","src":"ink","r":[0,0,50,30],"hit":{"tap":"open"}},
            {"id":"d","r":[60,0,10,40],"hit":{"resize":"size"}},
            {"id":"b","src":"ink","r":[80,0,20,30],"hit":{"reorder":"b"}},
            {"id":"c","src":"ink","r":[120,0,20,30],"hit":{"reorder":"c"}}
        ],"routes":{"sizeR":{"views":[{"id":"a","src":"ink","r":[0,0,80,30]}]}}})))
        .unwrap()
    };
    let mut s = Stage {
        scale: 1.,
        ..Default::default()
    };
    s.install(plan(1, ""), false);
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
        s.install(plan(i as i64 + 2, ack), false);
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
                let LayerContent::Views { draws, ground } = u.content else {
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
