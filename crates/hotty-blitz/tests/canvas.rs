//! Local feedback on a canvas (SPEC §9.11): a gesture that moves, the coast,
//! the wheel the host shows and its rest, zoom limits and snaps, and `view`
//! ahead of and during what moves.

mod common;

use std::time::{Duration, Instant};

use common::body;
use hotty::Message;
use hotty::host::{Output, Splitter};
use hotty_blitz::{
    Config, Device, Effect, Host, Metrics, Mods, Phase, PinchInput, PinchPhase, PointerInput,
    PointerKind, ScrollInput, ScrollPhase, ScrollUnit,
};

/// A canvas filling the surface, its world moved by the host's properties,
/// with a tile's sentinel 500 px to the right.
const CANVAS: &str = "<style>body{margin:0}
    #c{position:relative;width:400px;height:160px;overflow:hidden;touch-action:none}
    #w{position:absolute;left:0;top:0;width:400px;height:160px;
       translate:calc(var(--hotty-translate-x,0)*1px) calc(var(--hotty-translate-y,0)*1px);
       scale:var(--hotty-scale,1);
       transform-origin:calc(var(--hotty-origin-x,0)*1px) calc(var(--hotty-origin-y,0)*1px)}
    #s{position:absolute;left:500px;top:10px;width:10px;height:10px}</style>
    <div id=c data-on='click drag gesture wheel' data-wheel=move data-release='coast(fast)'><div id=w>
    <i id=s data-on=view data-view-margin='0px 50px'></i></div></div>";

fn cmd(pairs: &[(&str, &str)], payload: &str) -> Message {
    Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
}

fn events(h: &mut Host, effects: Vec<Effect>) -> Vec<Message> {
    let mut all = h.pace(effects);
    h.render_dirty(&mut |_, _, _| {});
    let owed = h.take_events();
    all.extend(h.pace(owed));
    let mut out = Vec::new();
    let mut s = Splitter::with_max(hotty_blitz::MAX_COMMAND_BYTES);
    for e in all {
        if let Effect::Reply(b) = e {
            s.feed(&b, &mut |ev| {
                if let Output::Command(c) = ev
                    && c.get("s") == Some("x")
                {
                    out.push(c);
                }
            });
        }
    }
    out
}

/// Surface `x`, 400 by 160 px, paced, and what it heard on its first frame.
fn placed(doc: &str) -> (Host, Vec<Message>) {
    let mut h = Host::new(Config {
        metrics: Metrics {
            cell_w: 10,
            cell_h: 20,
            scale: 1.0,
        },
        ..Config::default()
    });
    let fx = h.handle(&cmd(&[("a", "q"), ("n", "1"), ("v", "0.12")], ""));
    h.pace(fx);
    h.handle(&cmd(&[("a", "doc"), ("s", "x")], doc));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "40"),
            ("r", "8"),
            ("pace", "1"),
        ],
        "",
    ));
    let heard = events(&mut h, Vec::new());
    (h, heard)
}

fn kinds(heard: &[Message]) -> Vec<&str> {
    heard.iter().filter_map(|m| m.get("e")).collect()
}

fn answer(h: &mut Host, ack: u64) -> Vec<Message> {
    let ack = ack.to_string();
    let fx = h.handle(&cmd(&[("a", "ready"), ("s", "x"), ("ack", &ack)], ""));
    events(h, fx)
}

/// Translation, scale and origin as shown on `#c`.
fn shown(h: &mut Host) -> [Option<f64>; 5] {
    let names = [
        "--hotty-translate-x",
        "--hotty-translate-y",
        "--hotty-scale",
        "--hotty-origin-x",
        "--hotty-origin-y",
    ]
    .map(String::from);
    let look = h.look("x", "c", &names).unwrap();
    let v: Vec<Option<f64>> = look
        .properties
        .iter()
        .map(|p| p.as_ref().map(|v| v.parse().unwrap()))
        .collect();
    v.try_into().unwrap()
}

fn pointer(h: &mut Host, kind: PointerKind, x: f32, y: f32) -> Vec<Message> {
    let fx = h.pointer("x", kind, x, y, Mods::default());
    events(h, fx)
}

fn in_view(m: &Message) -> bool {
    !body(&m.payload)["in"]["s"].is_null()
}

#[test]
fn view_comes_a_margin_ahead_while_the_host_moves_the_canvas() {
    let (mut h, first) = placed(CANVAS);
    assert_eq!(kinds(&first), ["view"]);
    assert!(
        !in_view(&first[0]),
        "500 px is past the edge and the margin"
    );
    pointer(&mut h, PointerKind::Down, 200.0, 80.0);
    // Everything heard is answered at once, so nothing is held.
    answer(&mut h, 99);
    let short = pointer(&mut h, PointerKind::Move, 170.0, 80.0);
    assert!(!kinds(&short).contains(&"view"), "{short:?}");
    answer(&mut h, 99);
    // The sentinel is at 440 to 450: within the 50 px margin.
    let near = pointer(&mut h, PointerKind::Move, 140.0, 80.0);
    let view = near.iter().find(|m| m.get("e") == Some("view"));
    assert!(in_view(view.expect("a view during the drag")));
    answer(&mut h, 99);
    let nearer = pointer(&mut h, PointerKind::Move, 130.0, 80.0);
    assert!(!kinds(&nearer).contains(&"view"), "its area only moved");
}

#[test]
fn a_coast_rests_where_its_velocity_says_and_goes_with_the_answer() {
    for answered_first in [true, false] {
        let (mut h, _) = placed(CANVAS);
        pointer(&mut h, PointerKind::Down, 200.0, 80.0);
        pointer(&mut h, PointerKind::Move, 190.0, 80.0);
        let up = pointer(&mut h, PointerKind::Up, 190.0, 80.0);
        let mut heard = up;
        heard.extend(answer(&mut h, 0));
        let end = heard.iter().find(|m| m.get("e") == Some("dragend"));
        let end = body(&end.expect("a dragend").payload);
        let v = end["velocity"][0].as_f64().unwrap();
        let rest = -10.0 + v / -(0.99f64.ln());
        let start = Instant::now();
        h.animate(start + Duration::from_millis(20));
        let mid = shown(&mut h)[0].unwrap();
        assert!(mid < -10.0 && mid > rest, "{mid} on the way to {rest}");
        if answered_first {
            answer(&mut h, 99);
            let less = shown(&mut h)[0].unwrap();
            assert!((less - (mid - rest)).abs() < (mid - rest).abs() * 0.5);
        }
        h.animate(start + Duration::from_secs(5));
        events(&mut h, Vec::new());
        if answered_first {
            assert_eq!(shown(&mut h)[0], None, "nothing left to show");
        } else {
            let at = shown(&mut h)[0].unwrap();
            assert!((at - rest).abs() < 0.01, "{at} rests at {rest}");
            answer(&mut h, 99);
            assert_eq!(shown(&mut h)[0], None);
        }
    }
}

#[test]
fn a_press_stops_a_coast_clicks_nothing_and_holds_until_coastcancel_is_answered() {
    let (mut h, _) = placed(CANVAS);
    pointer(&mut h, PointerKind::Down, 200.0, 80.0);
    pointer(&mut h, PointerKind::Move, 190.0, 80.0);
    pointer(&mut h, PointerKind::Up, 190.0, 80.0);
    answer(&mut h, 99);
    let mut heard = pointer(&mut h, PointerKind::Down, 100.0, 80.0);
    heard.extend(pointer(&mut h, PointerKind::Up, 100.0, 80.0));
    heard.extend(answer(&mut h, 0));
    assert!(
        kinds(&heard).contains(&"coastcancel"),
        "{:?}",
        kinds(&heard)
    );
    assert!(!kinds(&heard).contains(&"click"), "{:?}", kinds(&heard));
    assert!(shown(&mut h)[0].is_some(), "held for coastcancel's answer");
    answer(&mut h, 99);
    assert_eq!(shown(&mut h)[0], None);
    // The next press clicks again.
    pointer(&mut h, PointerKind::Down, 100.0, 80.0);
    let mut next = pointer(&mut h, PointerKind::Up, 100.0, 80.0);
    next.extend(answer(&mut h, 99));
    assert!(kinds(&next).contains(&"click"), "{:?}", kinds(&next));
}

#[test]
fn the_wheel_is_shown_until_its_round_is_answered() {
    let (mut h, _) = placed(&CANVAS.replace("data-on=view", ""));
    let wheel = |h: &mut Host, ctrl, dy| {
        let out = h.scroll(
            "x",
            &ScrollInput {
                device: Device::Mouse,
                x: 100.0,
                y: 40.0,
                dy,
                unit: ScrollUnit::Pixels,
                precise: true,
                phase: ScrollPhase::None,
                mods: Mods {
                    ctrl,
                    ..Mods::default()
                },
                ..ScrollInput::default()
            },
        );
        events(h, out.effects)
    };
    let first = wheel(&mut h, false, 30.0);
    assert_eq!(kinds(&first), ["wheel"]);
    assert_eq!(body(&first[0].payload)["offset"][0].as_f64(), Some(100.0));
    assert_eq!(shown(&mut h)[..3], [Some(0.0), Some(-30.0), None]);
    // Twice as large about the pointer, over the pan not yet answered.
    wheel(&mut h, true, -100.0 * std::f64::consts::LN_2);
    let both = [Some(0.0), Some(-60.0), Some(2.0), Some(100.0), Some(40.0)];
    assert_eq!(shown(&mut h), both);
    // The pan's round is answered: the zoom is left, about the pointer.
    let held = answer(&mut h, 1);
    let zoom = [Some(0.0), Some(0.0), Some(2.0), Some(100.0), Some(40.0)];
    assert_eq!(shown(&mut h), zoom);
    assert_eq!(kinds(&held), ["wheel"], "the zoom went");
    // Nothing is left of them, but the wheel has not rested.
    answer(&mut h, 2);
    assert_eq!(shown(&mut h)[..3], [Some(0.0), Some(0.0), None]);
    rest(&mut h);
    answer(&mut h, 99);
    assert_eq!(shown(&mut h), [None; 5]);
}

#[test]
fn a_touchpads_pinch_moves_and_scales_about_where_it_began() {
    let (mut h, _) = placed(CANVAS);
    let pinch = |h: &mut Host, phase, scale, dx| {
        let out = h.pinch(
            "x",
            &PinchInput {
                phase,
                x: 100.0,
                y: 50.0,
                scale,
                dx,
                ..PinchInput::default()
            },
        );
        events(h, out.effects)
    };
    pinch(&mut h, PinchPhase::Begin, 1.0, 0.0);
    pinch(&mut h, PinchPhase::Update, 2.0, 10.0);
    let want = [Some(10.0), Some(0.0), Some(2.0), Some(100.0), Some(50.0)];
    assert_eq!(shown(&mut h), want);
    // The end says the travel and where it began, from the element.
    let mut heard = pinch(&mut h, PinchPhase::End, 2.0, 0.0);
    heard.extend(answer(&mut h, 1));
    let end = heard.iter().find(|m| m.get("e") == Some("gestureend"));
    let end = body(&end.expect("a gestureend").payload);
    assert_eq!(end["translation"][0].as_f64(), Some(10.0), "{end:?}");
    assert_eq!(end["origin"][0].as_f64(), Some(100.0), "{end:?}");
    assert_eq!(end["origin"][1].as_f64(), Some(50.0), "{end:?}");
}

#[test]
fn a_drag_that_becomes_a_gesture_keeps_its_translation() {
    let (mut h, _) = placed(CANVAS);
    let mut finger = |id, phase, x| {
        let out = h.input(
            Some("x"),
            &PointerInput {
                device: Device::Touch,
                id,
                phase,
                x,
                y: 50.0,
                ..PointerInput::default()
            },
        );
        events(&mut h, out.effects);
    };
    finger(1, Phase::Down, 100.0);
    finger(1, Phase::Move, 130.0);
    finger(2, Phase::Down, 200.0);
    finger(2, Phase::Move, 260.0);
    // The centre went from 165 to 195; the drag's 30 scales about 165.
    let at = shown(&mut h);
    let x = 30.0 * 130.0 / 70.0 + 30.0;
    assert!((at[0].unwrap() - x).abs() < 0.01, "{at:?}");
    assert_eq!([at[3], at[4]], [Some(165.0), Some(50.0)]);
}

#[test]
fn a_pinch_in_ends_with_the_scale_it_showed_last() {
    let (mut h, _) = placed(CANVAS);
    let mut heard = Vec::new();
    for (id, phase, x) in [
        (1, Phase::Down, 100.0),
        (2, Phase::Down, 300.0),
        (1, Phase::Move, 150.0),
        (2, Phase::Move, 250.0),
        (1, Phase::Up, 150.0),
        (2, Phase::Up, 250.0),
    ] {
        let out = h.input(
            Some("x"),
            &PointerInput {
                device: Device::Touch,
                id,
                phase,
                x,
                y: 50.0,
                ..PointerInput::default()
            },
        );
        heard.extend(events(&mut h, out.effects));
        // The `gesture`s are answered as they come; the end is not, so
        // what the host shows is held.
        if phase == Phase::Move {
            heard.extend(answer(&mut h, 99));
        }
    }
    let scale = |kind| {
        let m = heard.iter().rfind(|m| m.get("e") == Some(kind));
        body(&m.unwrap_or_else(|| panic!("a {kind}: {heard:?}")).payload)["scale"].as_f64()
    };
    assert_eq!(scale("gesture"), Some(0.5));
    assert_eq!(scale("gestureend"), Some(0.5));
    assert_eq!(shown(&mut h)[2], Some(0.5), "held");
}

#[test]
fn a_margin_grows_the_box_that_clips_not_the_surface() {
    // A stage half the surface's width, and sentinels past its right edge:
    // within the margin, beyond it, and one that asks for none.
    let (_, first) = placed(
        "<style>body{margin:0}#c{position:relative;width:200px;height:160px;overflow:hidden}
        i{position:absolute;top:10px;width:10px;height:10px}</style><div id=c>
        <i id=near style=left:240px data-on=view data-view-margin='0px 50px'></i>
        <i id=far style=left:260px data-on=view data-view-margin='0px 50px'></i>
        <i id=bare style=left:240px data-on=view></i></div>",
    );
    let view = body(&first[0].payload);
    let ids: Vec<&String> = view["in"].as_object().unwrap().keys().collect();
    assert_eq!(ids, ["near"]);
}

#[test]
fn only_coast_coasts() {
    let policies = [("coast(fast)", true), ("stay", false), ("grid(5)", false)];
    for (policy, coasts) in policies {
        let doc = CANVAS.replace("coast(fast)", policy);
        let (mut h, _) = placed(&doc);
        pointer(&mut h, PointerKind::Down, 200.0, 80.0);
        pointer(&mut h, PointerKind::Move, 190.0, 80.0);
        pointer(&mut h, PointerKind::Up, 190.0, 80.0);
        h.animate(Instant::now() + Duration::from_secs(5));
        events(&mut h, Vec::new());
        let x = shown(&mut h)[0].unwrap();
        assert_eq!(x < -10.5, coasts, "{policy}: {x}");
    }
}

#[test]
fn a_touchpad_scrolls_the_canvas_by_its_pixels_and_ctrl_zooms_by_its_kind() {
    let (mut h, _) = placed(&CANVAS.replace("data-on=view", ""));
    let scroll = |h: &mut Host, device, dy, unit, precise, ctrl| {
        let out = h.scroll(
            "x",
            &ScrollInput {
                device,
                x: 100.0,
                y: 40.0,
                dy,
                unit,
                precise,
                phase: ScrollPhase::None,
                mods: Mods {
                    ctrl,
                    ..Mods::default()
                },
                ..ScrollInput::default()
            },
        );
        events(h, out.effects)
    };
    // A touchpad's 300 px, as it comes: the canvas moves 300 px.
    let mut heard = Vec::new();
    for _ in 0..30 {
        heard.extend(scroll(
            &mut h,
            Device::Touchpad,
            10.0,
            ScrollUnit::Pixels,
            true,
            false,
        ));
    }
    assert_eq!(shown(&mut h)[1], Some(-300.0));
    heard.extend(answer(&mut h, 1));
    let told: f64 = heard
        .iter()
        .filter(|m| m.get("e") == Some("wheel"))
        .map(|m| body(&m.payload)["dy"].as_f64().unwrap())
        .sum();
    assert_eq!(told, 300.0);
    answer(&mut h, 99);
    // With Ctrl: a precise device's 100 px, or a wheel's 500, is e times.
    let by = |h: &mut Host, device, dy, unit, precise| {
        scroll(h, device, dy, unit, precise, true);
        let scale = shown(h)[2].unwrap();
        answer(h, 99);
        scale
    };
    let ln2 = std::f64::consts::LN_2;
    let pad = by(
        &mut h,
        Device::Touchpad,
        -100.0 * ln2,
        ScrollUnit::Pixels,
        true,
    );
    assert!((pad - 2.0).abs() < 0.001, "{pad}");
    // A notch of three lines of 20 px.
    let notch = by(&mut h, Device::Mouse, -3.0, ScrollUnit::Lines, false);
    assert!((notch - (60.0f64 / 500.0).exp()).abs() < 0.001, "{notch}");
}

/// Where the point of `#c`'s content now at `on` screen comes to with what
/// is shown `after`.
fn carried_to(before: [Option<f64>; 5], after: [Option<f64>; 5], on: [f64; 2]) -> [f64; 2] {
    [0, 1].map(|i| {
        let of = |s: [Option<f64>; 5]| (s[i].unwrap(), s[2].unwrap(), s[3 + i].unwrap());
        let (t, k, o) = of(before);
        let p = o + (on[i] - o - t) / k;
        let (t, k, o) = of(after);
        o + k * (p - o) + t
    })
}

#[test]
fn a_pinch_settles_on_the_snap_about_the_fingers_centre() {
    let (mut h, _) = placed(&CANVAS.replace(
        "data-on=",
        "style='--zoom:2' data-zoom='--zoom snap(0.5, 1, 2, 4)' data-on=",
    ));
    let finger = |h: &mut Host, id, phase, x| {
        let out = h.input(
            Some("x"),
            &PointerInput {
                device: Device::Touch,
                id,
                phase,
                x,
                y: 50.0,
                ..PointerInput::default()
            },
        );
        events(h, out.effects)
    };
    // A drag of 30 px grows into a pinch of 130/70, its centre at 195.
    finger(&mut h, 1, Phase::Down, 100.0);
    finger(&mut h, 1, Phase::Move, 130.0);
    finger(&mut h, 2, Phase::Down, 200.0);
    finger(&mut h, 2, Phase::Move, 260.0);
    let before = shown(&mut h);
    let mut heard = finger(&mut h, 2, Phase::Up, 260.0);
    // 2 times 130/70 is nearest 4, which is the host's 2.
    let after = shown(&mut h);
    assert_eq!(after[2], Some(2.0));
    assert_eq!([after[3], after[4]], [before[3], before[4]]);
    let at = carried_to(before, after, [195.0, 50.0]);
    assert!(
        (at[0] - 195.0).abs() < 0.01 && (at[1] - 50.0).abs() < 0.01,
        "{at:?}"
    );
    heard.extend(finger(&mut h, 1, Phase::Up, 130.0));
    // A second pinch before the answer: all that is shown counts, 2 times
    // a half, so the program's 2 stays 2.
    let pinch = |h: &mut Host, phase, scale| {
        let out = h.pinch(
            "x",
            &PinchInput {
                phase,
                x: 100.0,
                y: 50.0,
                scale,
                ..PinchInput::default()
            },
        );
        events(h, out.effects)
    };
    pinch(&mut h, PinchPhase::Begin, 1.0);
    pinch(&mut h, PinchPhase::Update, 0.5);
    heard.extend(pinch(&mut h, PinchPhase::End, 0.5));
    assert_eq!(shown(&mut h)[2], Some(1.0));
    heard.extend(answer(&mut h, 0));
    for ack in 1..8 {
        heard.extend(answer(&mut h, ack));
    }
    let to: Vec<String> = heard
        .iter()
        .filter(|m| m.get("e") == Some("gestureend"))
        .map(|m| body(&m.payload)["to"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(to, ["4", "2"]);
}

/// `#c` with `data-zoom` from 0.5 to 2 and `more` of it, the program at 1.
fn bounded(more: &str) -> Host {
    let zoom =
        format!("style='--z:1' data-zoom='--z minimum-scale=0.5 maximum-scale=2 {more}' data-on=");
    placed(&CANVAS.replace("data-on=", &zoom)).0
}

/// Whether what `before` shows at `on` is still there `after`.
fn stayed(before: [Option<f64>; 5], after: [Option<f64>; 5], on: [f64; 2]) -> bool {
    let at = carried_to(before, after, on);
    (at[0] - on[0]).abs() < 0.01 && (at[1] - on[1]).abs() < 0.01
}

#[test]
fn ctrl_and_the_wheel_move_nothing_past_a_zooms_limit() {
    for (dy, limit) in [(30.0, 0.5), (-30.0, 2.0)] {
        let mut h = bounded("");
        let wheel = |h: &mut Host| {
            for _ in 0..5 {
                let out = h.scroll(
                    "x",
                    &ScrollInput {
                        device: Device::Touchpad,
                        x: 100.0,
                        y: 40.0,
                        dy,
                        unit: ScrollUnit::Pixels,
                        precise: true,
                        mods: Mods {
                            ctrl: true,
                            ..Mods::default()
                        },
                        ..ScrollInput::default()
                    },
                );
                events(h, out.effects);
            }
        };
        wheel(&mut h);
        let at = shown(&mut h);
        assert_eq!(at[2], Some(limit));
        wheel(&mut h);
        assert_eq!(shown(&mut h), at);
    }
}

#[test]
fn a_pinch_past_a_zooms_limit_keeps_the_point_under_the_fingers() {
    let snaps = "snap(0.25, 0.5, 1)";
    for (more, scales, limit) in [
        ("", [0.9, 0.3, 0.1], 0.5),
        ("", [1.5, 3.0, 8.0], 2.0),
        (snaps, [0.6, 0.3, 0.1], 0.5),
    ] {
        let mut h = bounded(more);
        let pinch = |h: &mut Host, phase, scale| {
            let out = h.pinch(
                "x",
                &PinchInput {
                    phase,
                    x: 100.0,
                    y: 50.0,
                    scale,
                    ..PinchInput::default()
                },
            );
            events(h, out.effects)
        };
        pinch(&mut h, PinchPhase::Begin, 1.0);
        for scale in scales {
            pinch(&mut h, PinchPhase::Update, scale);
        }
        let held = shown(&mut h);
        assert_eq!(held[2], Some(limit), "{scales:?}");
        pinch(&mut h, PinchPhase::End, scales[2]);
        let released = shown(&mut h);
        assert_eq!(released[2], Some(limit), "{scales:?}");
        assert!(
            stayed(held, released, [100.0, 50.0]),
            "{held:?} {released:?}"
        );
        // What was under the fingers at the start still is.
        assert!(
            stayed(
                [Some(0.0), Some(0.0), Some(1.0), Some(0.0), Some(0.0)],
                released,
                [100.0, 50.0]
            ),
            "{released:?}"
        );
    }
}

/// A pinch or a touchpad's Ctrl wheel about (100, 50), the centre kept.
fn pinch(h: &mut Host, phase: PinchPhase, scale: f64) -> Vec<Message> {
    let out = h.pinch(
        "x",
        &PinchInput {
            phase,
            x: 100.0,
            y: 50.0,
            scale,
            ..PinchInput::default()
        },
    );
    events(h, out.effects)
}

/// One scroll of a touchpad, or notches of a mouse's wheel, at (100, 40).
fn wheel(h: &mut Host, device: Device, dx: f64, dy: f64, ctrl: bool) -> Vec<Message> {
    let precise = device == Device::Touchpad;
    let out = h.scroll(
        "x",
        &ScrollInput {
            device,
            x: 100.0,
            y: 40.0,
            dx,
            dy,
            unit: if precise {
                ScrollUnit::Pixels
            } else {
                ScrollUnit::Lines
            },
            precise,
            mods: Mods {
                ctrl,
                ..Mods::default()
            },
            ..ScrollInput::default()
        },
    );
    events(h, out.effects)
}

/// What the host sends once the wheel has rested.
fn rest(h: &mut Host) -> Vec<Message> {
    std::thread::sleep(Duration::from_millis(170));
    events(h, Vec::new())
}

fn detail(heard: &[Message], kind: &str) -> serde_json::Value {
    let found = heard.iter().find(|m| m.get("e") == Some(kind));
    body(
        &found
            .unwrap_or_else(|| panic!("no {kind}: {:?}", kinds(heard)))
            .payload,
    )
}

/// Whether `#c` waits for an answer, and whether the host moves it.
fn marks(h: &mut Host) -> (bool, bool) {
    let look = h.look("x", "c", &[]).unwrap();
    (look.busy.is_some(), look.moving.is_some())
}

#[test]
fn a_pinch_past_a_limit_with_bounce_shows_with_resistance_and_eases_back() {
    let mut h = bounded("bounce");
    pinch(&mut h, PinchPhase::Begin, 1.0);
    pinch(&mut h, PinchPhase::Update, 0.1);
    let held = shown(&mut h);
    // A fifth of the limit shows as 0.2 to the 0.3 of it.
    let past = 0.5 * 0.2f64.powf(0.3);
    assert!((held[2].unwrap() - past).abs() < 0.001, "{held:?}");
    let mut heard = pinch(&mut h, PinchPhase::End, 0.1);
    heard.extend(answer(&mut h, 0));
    assert_eq!(detail(&heard, "gestureend")["scale"], 0.1);
    h.animate(Instant::now() + Duration::from_millis(125));
    let mid = shown(&mut h);
    assert!(mid[2].unwrap() > past && mid[2].unwrap() < 0.5, "{mid:?}");
    assert!(stayed(held, mid, [100.0, 50.0]), "{held:?} {mid:?}");
    h.animate(Instant::now() + Duration::from_secs(1));
    let back = shown(&mut h);
    assert_eq!(back[2], Some(0.5));
    assert!(stayed(held, back, [100.0, 50.0]), "{held:?} {back:?}");
    answer(&mut h, 99);
    assert_eq!(shown(&mut h)[2], None);
}

#[test]
fn a_touchpads_ctrl_wheel_settles_on_a_snap_at_its_rest_and_a_notch_does_not() {
    for (device, dy, snaps) in [
        (Device::Touchpad, -60.0, true),
        (Device::Mouse, -15.0, false),
    ] {
        let mut h = bounded("snap(0.5, 1, 2)");
        wheel(&mut h, device, 0.0, dy, true);
        let held = shown(&mut h)[2].unwrap();
        assert!(held > 1.5 && held < 2.0, "{held}");
        answer(&mut h, 0);
        let mut heard = rest(&mut h);
        heard.extend(answer(&mut h, 0));
        let end = detail(&heard, "wheelend");
        assert_eq!(end["translation"], serde_json::json!([0.0, 0.0]));
        if snaps {
            assert_eq!(end["to"], "2");
            assert!(marks(&mut h).0);
        } else {
            assert!(end["to"].is_null(), "{end}");
        }
        answer(&mut h, 99);
        assert_eq!(shown(&mut h)[2], None);
    }
}

#[test]
fn the_wheels_rest_sends_its_total_and_waits_for_the_answer() {
    let (mut h, _) = placed(&CANVAS.replace("data-on=view", ""));
    let mut heard = wheel(&mut h, Device::Touchpad, 0.0, 30.0, false);
    assert_eq!(marks(&mut h), (false, true));
    // Its first round is answered while the wheel goes on.
    answer(&mut h, 99);
    heard.extend(wheel(&mut h, Device::Touchpad, 5.0, 10.0, false));
    assert_eq!(shown(&mut h)[1], Some(-10.0));
    heard.extend(answer(&mut h, 0));
    answer(&mut h, 99);
    let mut heard = rest(&mut h);
    heard.extend(answer(&mut h, 0));
    let end = detail(&heard, "wheelend");
    assert_eq!(end["translation"], serde_json::json!([-5.0, -40.0]));
    assert!(marks(&mut h).0, "busy until wheelend is answered");
    answer(&mut h, 99);
    assert_eq!(marks(&mut h), (false, false));
}

#[test]
fn a_touchpads_swipe_dismisses_as_a_throw_does() {
    let (mut h, _) = placed(
        "<style>body{margin:0}#c{width:200px;height:80px;
         translate:calc(var(--hotty-translate-x,0)*1px) 0}</style>
         <div id=c data-on=wheel data-wheel=move data-release='dismiss(x 40%)'>toast</div>",
    );
    let mut heard = Vec::new();
    for _ in 0..3 {
        heard.extend(wheel(&mut h, Device::Touchpad, -30.0, 0.0, false));
    }
    assert_eq!(shown(&mut h)[0], Some(90.0));
    // Held as a drag's: no round takes them out.
    answer(&mut h, 99);
    assert_eq!(shown(&mut h)[0], Some(90.0));
    let mut heard = rest(&mut h);
    heard.extend(answer(&mut h, 0));
    let end = detail(&heard, "wheelend");
    assert_eq!(end["translation"], serde_json::json!([90.0, 0.0]));
    assert_eq!(end["to"], "right");
    assert_eq!(shown(&mut h)[0], Some(400.0));
    assert_eq!(marks(&mut h), (true, false));
    answer(&mut h, 99);
    assert_eq!(shown(&mut h)[0], None);
}

#[test]
fn a_pointer_held_still_changes_the_aim_as_its_speed_falls() {
    let (mut h, _) = placed(
        "<style>body{margin:0}#c{width:200px;height:40px}</style>
         <div id=c data-on='drag aim' data-release='dismiss(x 80%)'>sheet</div>",
    );
    let aims = |heard: &[Message]| {
        let aims = heard.iter().filter(|m| m.get("e") == Some("aim"));
        let tos = aims.map(|m| body(&m.payload)["to"].as_str().unwrap().to_string());
        tos.collect::<Vec<_>>()
    };
    pointer(&mut h, PointerKind::Down, 10.0, 20.0);
    answer(&mut h, 99);
    let mut heard = pointer(&mut h, PointerKind::Move, 60.0, 20.0);
    heard.extend(answer(&mut h, 99));
    assert_eq!(aims(&heard), ["right"]);
    assert!(h.next_frame().is_some());
    std::thread::sleep(Duration::from_millis(130));
    h.animate(Instant::now());
    let mut heard = events(&mut h, Vec::new());
    heard.extend(answer(&mut h, 99));
    assert_eq!(aims(&heard), ["back"]);
    assert_eq!(h.next_frame(), None);
}

#[test]
fn under_move_hold_ctrl_scales_beneath_the_held_moves_about_the_pointer() {
    let doc = CANVAS
        .replace("data-on=view", "")
        .replace("data-wheel=move", "data-wheel='move hold'");
    let (mut h, _) = placed(&doc);
    let pan = |h: &mut Host| {
        let out = h.scroll(
            "x",
            &ScrollInput {
                device: Device::Touchpad,
                x: 100.0,
                y: 40.0,
                dy: 30.0,
                unit: ScrollUnit::Pixels,
                precise: true,
                ..ScrollInput::default()
            },
        );
        events(h, out.effects)
    };
    let heard = pan(&mut h);
    assert_eq!(
        detail(&heard, "wheel")["offset"],
        serde_json::json!([100.0, 40.0])
    );
    // Answered, the plain wheel's move is still held.
    answer(&mut h, 99);
    assert_eq!(shown(&mut h)[..3], [Some(0.0), Some(-30.0), None]);
    // Twice as large about the pointer, beneath the held move: the point
    // under the pointer, (100, 70) of the content, stays there, and the
    // program hears it as the offset.
    let heard = wheel(
        &mut h,
        Device::Touchpad,
        0.0,
        -100.0 * std::f64::consts::LN_2,
        true,
    );
    assert_eq!(
        detail(&heard, "wheel")["offset"],
        serde_json::json!([100.0, 70.0])
    );
    let zoomed = shown(&mut h);
    assert_eq!(zoomed[2], Some(2.0));
    let at = |s: [Option<f64>; 5], i: usize, x: f64| {
        let (t, k, o) = (s[i].unwrap(), s[2].unwrap(), s[3 + i].unwrap());
        o + t + k * (x - o)
    };
    assert_eq!((at(zoomed, 0, 100.0), at(zoomed, 1, 70.0)), (100.0, 40.0));
    // The zoom's round is answered: the program scaled about the offset,
    // and the held move is left.
    answer(&mut h, 99);
    assert_eq!(shown(&mut h)[..3], [Some(0.0), Some(-30.0), None]);
    // The rest's translation is the plain wheel's alone; its answer ends
    // the hold.
    let mut heard = rest(&mut h);
    heard.extend(answer(&mut h, 0));
    let end = detail(&heard, "wheelend");
    assert_eq!(end["translation"], serde_json::json!([0.0, -30.0]));
    assert_eq!(shown(&mut h)[..2], [Some(0.0), Some(-30.0)]);
    answer(&mut h, 99);
    assert_eq!(shown(&mut h), [None; 5]);
}

#[test]
fn under_move_hold_a_policy_that_settles_still_takes_ctrl_round_by_round() {
    let doc = CANVAS
        .replace("data-on=view", "")
        .replace("data-wheel=move", "data-wheel='move hold'")
        .replace("coast(fast)", "return");
    let (mut h, _) = placed(&doc);
    wheel(
        &mut h,
        Device::Touchpad,
        0.0,
        -100.0 * std::f64::consts::LN_2,
        true,
    );
    assert_eq!(shown(&mut h)[2], Some(2.0));
    answer(&mut h, 99);
    assert_eq!(shown(&mut h)[2], None);
}
