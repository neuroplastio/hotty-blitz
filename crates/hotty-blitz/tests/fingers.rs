//! hotty's input past what the conformance vectors reach (SPEC §9.1,
//! §9.8, §9.9): a touchpad's pinch whose centre moves, a finger lost in
//! the middle of a gesture, a scroll's end phase, and the media features
//! of the device's pointers (§8).

mod common;

use common::body;
use hotty::Message;
use hotty::host::{Output, Splitter};
use hotty_blitz::{
    Config, Device, Effect, Host, Metrics, Mods, Phase, PinchInput, PinchPhase, PointerInput,
    Pointers, ScrollInput, ScrollPhase, ScrollUnit, Touch,
};
use serde_json::{Value, json};

/// Cells of 10×20 device pixels, one device pixel a CSS pixel.
fn host() -> Host {
    Host::new(Config {
        metrics: Metrics {
            cell_w: 10,
            cell_h: 20,
            scale: 1.0,
        },
        ..Config::default()
    })
}

fn cmd(pairs: &[(&str, &str)], payload: &str) -> Message {
    Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
}

/// A 0.11 or 0.12 session (`v`) with surface x, 30×8 cells, showing `body`.
fn session(v: &str, body: &str) -> Host {
    let mut h = host();
    h.handle(&cmd(&[("a", "q"), ("v", v)], ""));
    let html = format!("<style>body{{margin:0}}div{{position:absolute}}</style>{body}");
    h.handle(&cmd(&[("a", "doc"), ("s", "x"), ("q", "2")], &html));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "30"),
            ("r", "8"),
            ("q", "2"),
        ],
        "",
    ));
    h.render_dirty(&mut |_, _, _| {});
    h
}

/// The events among effects, and those the next frame owes: `e`, `t` (or
/// "") and the body.
fn events(h: &mut Host, effects: Vec<Effect>) -> Vec<(String, String, Value)> {
    let mut all = effects;
    h.render_dirty(&mut |_, _, _| {});
    all.extend(h.take_events());
    let mut out = Vec::new();
    let mut s = Splitter::with_max(hotty_blitz::MAX_COMMAND_BYTES);
    for e in &all {
        if let Effect::Reply(b) = e {
            s.feed(b, &mut |o| {
                if let Output::Command(c) = o
                    && c.get("a") == Some("ev")
                {
                    // A gesture's travel and origin (SPEC §9.8) are the
                    // shared vectors' to check.
                    let mut detail = body(&c.payload);
                    if let Some(d) = detail.as_object_mut() {
                        d.remove("translation");
                        d.remove("origin");
                    }
                    out.push((
                        c.get("e").unwrap_or("").to_string(),
                        c.get("t").unwrap_or("").to_string(),
                        detail,
                    ));
                }
            });
        }
    }
    out
}

fn finger(
    h: &mut Host,
    id: u64,
    phase: Phase,
    at: (f32, f32),
) -> (Touch, Vec<(String, String, Value)>) {
    let out = h.input(
        Some("x"),
        &PointerInput {
            device: Device::Touch,
            id,
            phase,
            x: at.0,
            y: at.1,
            ..PointerInput::default()
        },
    );
    let touch = out.touch;
    (touch, events(h, out.effects))
}

fn pinch(
    h: &mut Host,
    phase: PinchPhase,
    scale: f64,
    angle: f64,
    by: (f32, f32),
) -> (bool, Vec<(String, String, Value)>) {
    let out = h.pinch(
        "x",
        &PinchInput {
            phase,
            x: 55.0,
            y: 30.0,
            scale,
            angle,
            dx: by.0,
            dy: by.1,
            mods: Mods::default(),
        },
    );
    let taken = out.taken;
    (taken, events(h, out.effects))
}

/// A canvas of 20×4 cells with `gesture`, `wheel`, and 20×4 steps, each
/// rounded to the nearest (SPEC §9.1).
const CANVAS: &str = "<div id=g data-on='gesture wheel' data-steps='20 4' \
    style='left:0;top:0;width:200px;height:80px'></div>";

#[test]
fn a_touchpads_pinch_is_a_gesture_whose_centre_moves_where_the_platform_says() {
    let mut h = session("0.11", CANVAS);
    let (taken, ev) = pinch(&mut h, PinchPhase::Begin, 1.0, 0.0, (0.0, 0.0));
    assert!(taken);
    // The kind of pointer first, a touchpad's being the mouse's.
    assert_eq!(
        ev,
        [
            ("pointer".into(), "".into(), json!({"pointer": "mouse"})),
            (
                "gesturestart".into(),
                "g".into(),
                json!({"c": 5, "r": 1, "x": 6, "y": 2, "fingers": 2, "pointer": "mouse"})
            ),
        ]
    );
    // GTK's deltas move the centre: 30 px across, 20 down, in two calls,
    // with one `gesture` for the frame.
    let out = h.pinch(
        "x",
        &PinchInput {
            phase: PinchPhase::Update,
            x: 55.0,
            y: 30.0,
            scale: 1.5,
            angle: 10.0,
            dx: 10.0,
            dy: 0.0,
            mods: Mods::default(),
        },
    );
    assert!(out.taken);
    let (taken, ev) = pinch(&mut h, PinchPhase::Update, 2.0, -45.0, (20.0, 20.0));
    assert!(taken);
    assert_eq!(
        ev,
        [(
            "gesture".into(),
            "g".into(),
            json!({"scale": 2.0, "angle": -45.0, "c": 8, "r": 2, "x": 9, "y": 3, "fingers": 2})
        )]
    );
    // The pointer is the gesture's until the end.
    let moved = h.input(
        Some("x"),
        &PointerInput {
            phase: Phase::Move,
            x: 5.0,
            y: 5.0,
            ..PointerInput::default()
        },
    );
    assert!(moved.taken && moved.effects.is_empty());
    let (taken, ev) = pinch(&mut h, PinchPhase::End, 2.0, -45.0, (0.0, 0.0));
    assert!(taken);
    assert_eq!(
        ev,
        [(
            "gestureend".into(),
            "g".into(),
            json!({"scale": 2.0, "angle": -45.0, "c": 8, "r": 2, "x": 9, "y": 3, "fingers": 2})
        )]
    );
    // Over no element with `gesture`, it is the terminal's.
    let mut h = session("0.11", "<div id=n style='width:200px;height:80px'></div>");
    assert!(!pinch(&mut h, PinchPhase::Begin, 1.0, 0.0, (0.0, 0.0)).0);
    assert!(!pinch(&mut h, PinchPhase::Update, 2.0, 0.0, (0.0, 0.0)).0);
}

#[test]
fn a_finger_lost_in_a_gesture_ends_it_and_is_gone() {
    let mut h = session("0.11", CANVAS);
    // A first finger where nothing drags: the terminal's, to scroll with.
    assert_eq!(
        finger(&mut h, 7, Phase::Down, (25.0, 30.0)).0,
        Touch::Terminal
    );
    assert_eq!(
        finger(&mut h, 9, Phase::Down, (45.0, 30.0)).0,
        Touch::Undecided
    );
    let (touch, ev) = finger(&mut h, 9, Phase::Move, (65.0, 30.0));
    assert_eq!(touch, Touch::Surface);
    let kinds: Vec<&str> = ev.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(kinds, ["gesturestart", "gesture"]);
    // The platform cancels finger 9: the gesture ends with what it had,
    // the fingers that made it counted.
    let (_, ev) = finger(&mut h, 9, Phase::Cancel, (65.0, 30.0));
    assert_eq!(
        ev,
        [(
            "gestureend".into(),
            "g".into(),
            json!({"scale": 2.0, "angle": 0.0, "c": 4, "r": 1, "x": 5, "y": 2, "fingers": 2})
        )]
    );
    // It is gone: its lift is nothing. The finger left does nothing until
    // it lifts.
    assert_eq!(
        finger(&mut h, 9, Phase::Up, (65.0, 30.0)),
        (Touch::Terminal, vec![])
    );
    assert_eq!(
        finger(&mut h, 7, Phase::Move, (5.0, 70.0)),
        (Touch::Surface, vec![])
    );
    assert_eq!(
        finger(&mut h, 7, Phase::Up, (5.0, 70.0)),
        (Touch::Surface, vec![])
    );
    // Then a finger is a first finger again, numbered 0.
    let mut h = session(
        "0.11",
        "<div id=d data-on=drag style='touch-action:none;width:200px;height:80px'></div>",
    );
    finger(&mut h, 3, Phase::Down, (15.0, 10.0));
    let (_, ev) = finger(&mut h, 3, Phase::Move, (45.0, 10.0));
    assert_eq!(ev[0].0, "dragstart");
    assert_eq!(ev[0].2["finger"], 0);
    let (_, ev) = finger(&mut h, 3, Phase::Cancel, (45.0, 10.0));
    assert_eq!(
        ev,
        [(
            "dragend".into(),
            "".into(),
            json!({"c": 4, "r": 0, "finger": 0, "cut": true})
        )]
    );
    assert_eq!(
        finger(&mut h, 3, Phase::Up, (45.0, 10.0)),
        (Touch::Terminal, vec![])
    );
    finger(&mut h, 4, Phase::Down, (15.0, 10.0));
    let (_, ev) = finger(&mut h, 4, Phase::Move, (45.0, 10.0));
    assert_eq!(
        (ev[0].0.as_str(), &ev[0].2["finger"]),
        ("dragstart", &json!(0))
    );
}

fn scroll(
    h: &mut Host,
    phase: ScrollPhase,
    dy: f64,
    at: (f32, f32),
) -> (bool, Vec<(String, String, Value)>) {
    let out = h.scroll(
        "x",
        &ScrollInput {
            device: Device::Touchpad,
            x: at.0,
            y: at.1,
            dy,
            precise: true,
            phase,
            ..ScrollInput::default()
        },
    );
    let taken = out.taken;
    (taken, events(h, out.effects))
}

#[test]
fn a_scrolls_end_phase_ends_the_gesture_an_element_took() {
    let doc = format!("{CANVAS}<div id=o style='left:0;top:80px;width:300px;height:400px'>o</div>");
    let mut h = session("0.11", &doc);
    let (taken, ev) = scroll(&mut h, ScrollPhase::Begin, 3.0, (15.0, 10.0));
    assert!(taken);
    assert_eq!(ev[0].0, "pointer");
    assert_eq!(
        ev[1],
        (
            "wheel".into(),
            "g".into(),
            json!({"dx": 0.0, "dy": 3.0, "c": 1, "r": 0, "x": 2, "y": 1, "pointer": "mouse", "precise": true})
        )
    );
    // Within the frame, summed; off the element the gesture stays its own.
    h.scroll(
        "x",
        &ScrollInput {
            device: Device::Touchpad,
            x: 15.0,
            y: 90.0,
            dy: 2.0,
            precise: true,
            phase: ScrollPhase::Update,
            ..ScrollInput::default()
        },
    );
    let (taken, ev) = scroll(&mut h, ScrollPhase::Update, 2.5, (15.0, 90.0));
    assert!(taken);
    assert_eq!(ev.len(), 1);
    assert_eq!(
        (ev[0].2["dy"].as_f64(), &ev[0].2["r"]),
        (Some(4.5), &json!(4))
    );
    // The fingers lift: the gesture ends, and the next begins elsewhere,
    // off the element: the terminal's, as the document does not scroll.
    let (taken, ev) = scroll(&mut h, ScrollPhase::End, 0.0, (15.0, 90.0));
    assert!(taken || ev.is_empty());
    let (taken, ev) = scroll(&mut h, ScrollPhase::Begin, 3.0, (15.0, 90.0));
    assert!(!taken);
    assert!(ev.is_empty(), "{ev:?}");
    // Lines are a cell's height down.
    scroll(&mut h, ScrollPhase::End, 0.0, (15.0, 90.0));
    let out = h.scroll(
        "x",
        &ScrollInput {
            x: 15.0,
            y: 10.0,
            dy: 1.0,
            unit: ScrollUnit::Lines,
            phase: ScrollPhase::None,
            ..ScrollInput::default()
        },
    );
    let ev = events(&mut h, out.effects);
    assert_eq!(
        ev.last().map(|e| e.2["dy"].clone()),
        Some(json!(20.0)),
        "{ev:?}"
    );
}

#[test]
fn the_media_features_follow_the_devices_pointers() {
    let doc = "<style>html{background:#000}\
        @media (pointer: coarse) and (hover: none) {html{background:#f00}}\
        @media (any-pointer: coarse) and (pointer: fine) {html{background:#0f0}}</style>";
    let mut h = session("0.11", doc);
    let pixel = |h: &mut Host| {
        let mut got = None;
        h.render_dirty(&mut |_, f, _| got = Some((f.rgba[0], f.rgba[1], f.rgba[2])));
        got
    };
    assert_eq!(pixel(&mut h), None, "nothing to draw again");
    h.set_pointers(Pointers {
        primary: Some(Device::Touch),
        mouse: false,
        pen: false,
        touch: true,
    });
    assert_eq!(pixel(&mut h), Some((255, 0, 0)));
    h.set_pointers(Pointers {
        primary: Some(Device::Touchpad),
        mouse: true,
        pen: false,
        touch: true,
    });
    assert_eq!(pixel(&mut h), Some((0, 255, 0)));
    h.set_pointers(Pointers::default());
    assert_eq!(pixel(&mut h), Some((0, 0, 0)));
}

/// Surface x, 30×8 cells, placed with `p=1`, showing `body`, in a session
/// of version `v`.
fn pressing(v: &str, body: &str) -> Host {
    let mut h = host();
    h.handle(&cmd(&[("a", "q"), ("v", v)], ""));
    let html = format!("<style>body{{margin:0}}div{{position:absolute}}</style>{body}");
    h.handle(&cmd(&[("a", "doc"), ("s", "x"), ("q", "2")], &html));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "30"),
            ("r", "8"),
            ("p", "1"),
            ("q", "2"),
        ],
        "",
    ));
    h.render_dirty(&mut |_, _, _| {});
    h
}

#[test]
fn a_taps_press_carries_its_steps_in_an_element_with_data_steps() {
    let doc = "<div id=c data-on=drag data-steps='20 8' \
               style='touch-action:none;width:200px;height:80px'></div>";
    for (v, want) in [("0.11", (json!(6), json!(3)))] {
        let mut h = pressing(v, doc);
        finger(&mut h, 1, Phase::Down, (55.0, 30.0));
        let (_, ev) = finger(&mut h, 1, Phase::Up, (55.0, 30.0));
        let press: Vec<_> = ev.iter().filter(|(e, _, _)| e == "press").collect();
        assert_eq!(press.len(), 1, "{ev:?}");
        let (_, t, b) = press[0];
        assert_eq!(t, "c");
        assert_eq!((b["x"].clone(), b["y"].clone()), want, "{v} {b}");
        assert!(!ev.iter().any(|(e, _, _)| e == "dragstart"), "{ev:?}");
    }
}

#[test]
fn a_taps_press_has_no_steps_without_data_steps() {
    let doc = "<div id=c data-on=drag style='touch-action:none;width:200px;height:80px'></div>";
    let mut h = pressing("0.11", doc);
    finger(&mut h, 1, Phase::Down, (55.0, 30.0));
    let (_, ev) = finger(&mut h, 1, Phase::Up, (55.0, 30.0));
    let (_, _, b) = ev.iter().find(|(e, _, _)| e == "press").expect("a press");
    assert!(b.get("x").is_none() && b.get("y").is_none(), "{b}");
}

/// A row a long press drags and a place to drop it, each 20×2 cells
/// (SPEC §9.1).
const ROWS: &str = "<div id=a data-on='drag click contextmenu' data-drag=hold \
    style='left:0;top:0;width:200px;height:40px'></div>\
    <div id=b data-on=drop style='left:0;top:40px;width:200px;height:40px'></div>";

/// The kinds and targets of what a pointer makes of `ev`.
fn made(ev: &[(String, String, Value)]) -> Vec<(&str, &str)> {
    const KINDS: [&str; 6] = [
        "press",
        "dragstart",
        "drag",
        "dragend",
        "click",
        "contextmenu",
    ];
    ev.iter()
        .filter(|(e, _, _)| KINDS.contains(&e.as_str()))
        .map(|(e, t, _)| (e.as_str(), t.as_str()))
        .collect()
}

#[test]
fn a_long_press_drags_an_element_with_hold_in_its_data_drag() {
    let mut h = pressing("0.12", ROWS);
    // The touch is the terminal's until the long press.
    let (touch, ev) = finger(&mut h, 1, Phase::Down, (55.0, 10.0));
    assert_eq!((touch, made(&ev)), (Touch::Terminal, vec![]));
    let (touch, ev) = finger(&mut h, 1, Phase::Hold, (55.0, 10.0));
    assert_eq!(touch, Touch::Surface);
    assert_eq!(made(&ev), [("press", "a"), ("dragstart", "a")]);
    let start = ev.iter().find(|(e, _, _)| e == "dragstart").unwrap();
    assert_eq!(
        (&start.2["pointer"], &start.2["finger"], &start.2["r"]),
        (&json!("touch"), &json!(0), &json!(0))
    );
    // Its moves are the drag's, down a list that would pan under them.
    let (touch, ev) = finger(&mut h, 1, Phase::Move, (55.0, 50.0));
    assert_eq!((touch, made(&ev)), (Touch::Surface, vec![("drag", "b")]));
    let (touch, ev) = finger(&mut h, 1, Phase::Up, (55.0, 50.0));
    assert_eq!((touch, made(&ev)), (Touch::Surface, vec![("dragend", "b")]));
    // Lifted where it began, it is still no click.
    finger(&mut h, 2, Phase::Down, (55.0, 10.0));
    finger(&mut h, 2, Phase::Hold, (55.0, 10.0));
    let (_, ev) = finger(&mut h, 2, Phase::Up, (55.0, 10.0));
    assert_eq!(made(&ev), [("dragend", "a")]);
}

#[test]
fn a_touch_that_moved_first_or_began_with_alt_is_no_drag_by_a_long_press() {
    let mut h = pressing("0.12", ROWS);
    finger(&mut h, 1, Phase::Down, (55.0, 10.0));
    let (touch, ev) = finger(&mut h, 1, Phase::Move, (55.0, 30.0));
    assert_eq!((touch, made(&ev)), (Touch::Terminal, vec![]));
    let (touch, ev) = finger(&mut h, 1, Phase::Hold, (55.0, 30.0));
    assert_eq!((touch, made(&ev)), (Touch::Terminal, vec![]));
    let (_, ev) = finger(&mut h, 1, Phase::Up, (55.0, 30.0));
    assert_eq!(made(&ev), []);

    let alt = |h: &mut Host, phase| {
        let out = h.input(
            Some("x"),
            &PointerInput {
                device: Device::Touch,
                id: 3,
                phase,
                x: 55.0,
                y: 10.0,
                mods: Mods {
                    alt: true,
                    ..Mods::default()
                },
                ..PointerInput::default()
            },
        );
        (out.touch, events(h, out.effects))
    };
    alt(&mut h, Phase::Down);
    let (touch, ev) = alt(&mut h, Phase::Hold);
    assert_eq!((touch, made(&ev)), (Touch::Terminal, vec![]));
    alt(&mut h, Phase::Up);
}

#[test]
fn a_long_press_in_a_0_11_session_is_the_contextmenu_it_was() {
    let mut h = pressing("0.11", ROWS);
    finger(&mut h, 1, Phase::Down, (55.0, 10.0));
    let (touch, ev) = finger(&mut h, 1, Phase::Hold, (55.0, 10.0));
    assert_eq!(
        (touch, made(&ev)),
        (Touch::Surface, vec![("contextmenu", "a")])
    );
    let (_, ev) = finger(&mut h, 1, Phase::Up, (55.0, 10.0));
    assert_eq!(made(&ev), []);
}
