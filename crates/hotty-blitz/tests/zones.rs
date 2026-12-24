//! Input over cells (SPEC §9.13) past what the shared vectors reach: the
//! gate, each screen's list, each cause of a cut, a touchpad's phases and
//! momentum, the capture of a wheel's stream through a stage and its
//! drain, an element's and an area's priority, and the corners of a
//! gesture of fingers.

mod common;

use common::body;
use hotty::Message;
use hotty::host::{Output, Splitter};
use hotty_blitz::{
    CellsInput, Config, Device, Effect, Host, Metrics, Mods, Phase, PinchInput, PinchPhase,
    PointerInput, ScrollInput, ScrollPhase, ScrollUnit,
};
use serde_json::{Value, json};
use std::time::Duration;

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

fn cmd(pairs: &[(&str, &str)], payload: &[u8]) -> Message {
    Message::new(pairs.iter().copied().collect(), payload.to_vec())
}

/// What `effects` and the next frame tell: each message's `a` (an
/// event's `e`), its `t` and its body.
fn told(h: &mut Host, effects: Vec<Effect>) -> Vec<(String, String, Value)> {
    let mut all = h.pace(effects);
    h.render_dirty(&mut |_, _, _| {});
    all.extend(h.take_events());
    let mut out = Vec::new();
    let mut s = Splitter::with_max(hotty_blitz::MAX_COMMAND_BYTES);
    for e in &all {
        if let Effect::Reply(b) = e {
            s.feed(b, &mut |o| {
                if let Output::Command(c) = o {
                    let a = match c.get("a") {
                        Some("ev") => c.get("e").unwrap_or(""),
                        Some(a) => a,
                        None => "",
                    };
                    let detail = if c.payload.is_empty() {
                        Value::Null
                    } else {
                        body(&c.payload)
                    };
                    out.push((a.to_string(), c.get("t").unwrap_or("").to_string(), detail));
                }
            });
        }
    }
    out
}

/// The events of the zones among what `effects` tell: kind and zone.
fn zone_events(h: &mut Host, effects: Vec<Effect>) -> Vec<(String, String)> {
    told(h, effects)
        .into_iter()
        .filter(|(a, t, _)| !t.is_empty() && a != "ok" && a != "err")
        .map(|(a, t, _)| (a, t))
        .collect()
}

fn ev(kind: &str, zone: &str) -> (String, String) {
    (kind.to_string(), zone.to_string())
}

/// A 0.13 session offering zones (and `padswipe` where asked), on the
/// alternate screen, the program reading the mouse.
fn session(padswipe: bool) -> Host {
    let mut h = host();
    h.set_zones(true, padswipe);
    h.handle(&cmd(&[("a", "q"), ("v", "0.13")], b""));
    h.set_scroll_modes(true, true);
    h
}

/// Sends `a=zones` with `areas` (none: no body) and returns the refusal's
/// code, if any.
fn zones(h: &mut Host, areas: Option<Value>) -> Option<String> {
    let payload = areas.map_or(Vec::new(), |a| {
        rmp_serde::to_vec_named(&json!({ "areas": a })).unwrap()
    });
    let effects = h.handle(&cmd(&[("a", "zones"), ("n", "1")], &payload));
    told(h, effects)
        .into_iter()
        .find(|(a, _, _)| a == "err")
        .and_then(|(_, _, b)| b["code"].as_str().map(str::to_string))
}

/// `work`: cells 2..22 × 1..11 for a gesture and a Super wheel; `head`:
/// cells 3..11 of row 2 for a swipe, last, so it wins there.
fn both() -> Value {
    json!([
        {"id": "work", "c": 2, "r": 1, "w": 20, "h": 10, "gesture": true, "wheel": [8]},
        {"id": "head", "c": 3, "r": 2, "w": 8, "h": 1, "swipe": true},
    ])
}

/// The centre of cell (`c`, `r`) in device pixels.
fn at(c: f32, r: f32) -> (f32, f32) {
    (c * 10.0 + 5.0, r * 20.0 + 10.0)
}

fn finger(h: &mut Host, id: u64, phase: Phase, (x, y): (f32, f32)) -> Vec<(String, String)> {
    let out = h.input(
        None,
        &PointerInput {
            device: Device::Touch,
            id,
            phase,
            x,
            y,
            reports: true,
            at_screen: true,
            ..PointerInput::default()
        },
    );
    zone_events(h, out.effects)
}

const SUPER: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    super_: true,
};

/// A step of a wheel or a touchpad over `surface` ("" the cells).
struct Wheel<'a> {
    surface: &'a str,
    at: (f32, f32),
    dy: f64,
    mods: Mods,
    precise: bool,
    phase: ScrollPhase,
    cells: CellsInput,
}

impl Default for Wheel<'_> {
    fn default() -> Self {
        Wheel {
            surface: "",
            at: at(7.0, 4.0),
            dy: 1.0,
            mods: SUPER,
            precise: false,
            phase: ScrollPhase::None,
            cells: CellsInput::default(),
        }
    }
}

fn wheel(h: &mut Host, w: Wheel) -> (bool, Vec<(String, String)>) {
    let out = h.scroll_cells(
        w.surface,
        &ScrollInput {
            device: if w.precise {
                Device::Touchpad
            } else {
                Device::Mouse
            },
            x: w.at.0,
            y: w.at.1,
            dx: 0.0,
            dy: w.dy,
            unit: if w.precise {
                ScrollUnit::Pixels
            } else {
                ScrollUnit::Lines
            },
            precise: w.precise,
            phase: w.phase,
            mods: w.mods,
            ..ScrollInput::default()
        },
        &w.cells,
    );
    let taken = out.taken;
    (taken, zone_events(h, out.effects))
}

/// A direct touchpad scroll over cell (7, 2), in `head`.
fn pad(h: &mut Host, phase: ScrollPhase, dy: f64, cancel: bool) -> (bool, Vec<(String, String)>) {
    wheel(
        h,
        Wheel {
            at: at(7.0, 2.0),
            dy,
            mods: Mods::default(),
            precise: true,
            phase,
            cells: CellsInput {
                direct: true,
                cancel,
                ..CellsInput::default()
            },
            ..Wheel::default()
        },
    )
}

#[test]
fn zones_need_the_terminal_to_offer_them_and_a_query_in_013() {
    // Not offered: refused even in 0.13, and the caps leave it out.
    let mut h = host();
    let effects = h.handle(&cmd(&[("a", "q"), ("v", "0.13"), ("n", "1")], b""));
    let reply = told(&mut h, effects);
    let features = &reply[0].2["features"];
    assert!(!features.to_string().contains("zones"), "{features}");
    assert_eq!(zones(&mut h, Some(both())).as_deref(), Some("EINVAL"));
    // Offered without padswipe: zones, no padswipe.
    let mut h = host();
    h.set_zones(true, false);
    assert_eq!(zones(&mut h, Some(both())).as_deref(), Some("EINVAL"));
    let effects = h.handle(&cmd(&[("a", "q"), ("v", "0.13"), ("n", "1")], b""));
    let reply = told(&mut h, effects);
    let features = reply[0].2["features"].to_string();
    assert!(features.contains("\"zones\""), "{features}");
    assert!(!features.contains("padswipe"), "{features}");
    h.set_scroll_modes(true, true);
    assert_eq!(zones(&mut h, Some(both())), None);
    // A direct touchpad scroll is then the terminal's.
    let (taken, ev) = pad(&mut h, ScrollPhase::Begin, 5.0, false);
    assert!(!taken && ev.is_empty());
    // An older session has none.
    let mut h = host();
    h.set_zones(true, true);
    h.handle(&cmd(&[("a", "q"), ("v", "0.12")], b""));
    assert_eq!(zones(&mut h, Some(both())).as_deref(), Some("EINVAL"));
}

#[test]
fn each_screen_keeps_its_list_and_a_reset_drops_both() {
    let mut h = session(false);
    h.set_scroll_modes(false, true);
    assert_eq!(zones(&mut h, Some(both())), None);
    // The alternate screen starts with none.
    h.set_scroll_modes(true, true);
    assert_eq!(wheel(&mut h, Wheel::default()), (false, vec![]));
    std::thread::sleep(Duration::from_millis(170));
    assert_eq!(
        zones(
            &mut h,
            Some(json!([{"id": "alt", "c": 0, "r": 0, "w": 30, "h": 10, "wheel": [8]}]))
        ),
        None
    );
    let (taken, got) = wheel(&mut h, Wheel::default());
    assert!(taken);
    assert_eq!(got, [ev("wheel", "alt")]);
    // Back on the main screen: its own list; the alternate's is gone.
    std::thread::sleep(Duration::from_millis(170));
    h.set_scroll_modes(false, true);
    assert_eq!(
        wheel(&mut h, Wheel::default()),
        (true, vec![ev("wheel", "work")])
    );
    std::thread::sleep(Duration::from_millis(170));
    h.set_scroll_modes(true, true);
    assert_eq!(wheel(&mut h, Wheel::default()), (false, vec![]));
    // An empty command clears the active screen's.
    h.set_scroll_modes(false, true);
    assert_eq!(zones(&mut h, None), None);
    std::thread::sleep(Duration::from_millis(170));
    assert_eq!(wheel(&mut h, Wheel::default()), (false, vec![]));
    // RIS drops the lists and the negotiation.
    assert_eq!(zones(&mut h, Some(both())), None);
    h.reset();
    assert_eq!(zones(&mut h, Some(both())).as_deref(), Some("EINVAL"));
    h.handle(&cmd(&[("a", "q"), ("v", "0.13")], b""));
    h.set_scroll_modes(false, true);
    std::thread::sleep(Duration::from_millis(170));
    assert_eq!(wheel(&mut h, Wheel::default()), (false, vec![]));
}

/// Starts a swipe in `head` with finger 0: down at (7, 2), past the slop.
fn swipe(h: &mut Host) {
    assert_eq!(finger(h, 0, Phase::Down, at(7.0, 2.0)), []);
    assert_eq!(
        finger(h, 0, Phase::Move, at(5.0, 2.0)),
        [ev("swipestart", "head"), ev("swipe", "head")]
    );
}

#[test]
fn focus_lost_or_the_mouse_unread_cuts_a_swipe_once_and_drains_its_finger() {
    for cause in ["focus", "mouse", "screen"] {
        let mut h = session(false);
        assert_eq!(zones(&mut h, Some(both())), None);
        swipe(&mut h);
        let effects = match cause {
            "focus" => h.cancel_cells_input(),
            "mouse" => {
                h.set_scroll_modes(true, false);
                Vec::new()
            }
            _ => {
                h.set_scroll_modes(false, true);
                Vec::new()
            }
        };
        let got = told(&mut h, effects);
        let cut: Vec<_> = got.iter().filter(|(a, _, _)| a == "swipeend").collect();
        assert_eq!(cut.len(), 1, "{cause}: {got:?}");
        assert_eq!(cut[0].2["cut"], json!(true), "{cause}");
        assert_eq!(cut[0].2["translation"], json!([-20.0, 0.0]), "{cause}");
        // The rest of the finger goes nowhere, and a cut is told once.
        assert_eq!(finger(&mut h, 0, Phase::Move, at(3.0, 2.0)), [], "{cause}");
        assert!(h.cancel_cells_input().is_empty(), "{cause}");
        assert_eq!(finger(&mut h, 0, Phase::Up, at(3.0, 2.0)), [], "{cause}");
        // The next touch starts anew.
        if cause == "focus" {
            swipe(&mut h);
            assert_eq!(
                finger(&mut h, 0, Phase::Up, at(5.0, 2.0)),
                [ev("swipeend", "head")]
            );
        }
    }
}

#[test]
fn a_touch_area_comes_before_a_swipe_zone() {
    let mut h = session(false);
    assert_eq!(zones(&mut h, Some(both())), None);
    let area = rmp_serde::to_vec_named(
        &json!({"areas": [{"c": 0, "r": 2, "w": 30, "h": 1, "drag": "x"}]}),
    )
    .unwrap();
    h.handle(&cmd(&[("a", "touch")], &area));
    assert_eq!(finger(&mut h, 0, Phase::Down, at(7.0, 2.0)), []);
    assert_eq!(finger(&mut h, 0, Phase::Move, at(5.0, 2.0)), []);
    assert_eq!(finger(&mut h, 0, Phase::Up, at(5.0, 2.0)), []);
}

/// A swipe's end says how fast its finger moved over the last 100 ms, by
/// the platform's times, in CSS pixels; a cut one says nothing of it.
#[test]
fn a_swipes_end_says_how_fast_the_finger_moved() {
    let ends = |lift: u32, phase: Phase| {
        let mut h = Host::new(Config {
            metrics: Metrics {
                cell_w: 10,
                cell_h: 20,
                scale: 2.0,
            },
            ..Config::default()
        });
        h.set_zones(true, false);
        h.handle(&cmd(&[("a", "q"), ("v", "0.13")], b""));
        h.set_scroll_modes(true, true);
        assert_eq!(zones(&mut h, Some(both())), None);
        let (x, y) = at(9.0, 2.0);
        let mut last = Vec::new();
        // 16 device pixels, 8 of CSS, every 16 ms.
        for i in 0..=12_u32 {
            let out = h.input(
                None,
                &PointerInput {
                    device: Device::Touch,
                    phase: match i {
                        0 => Phase::Down,
                        12 => phase,
                        _ => Phase::Move,
                    },
                    x: x - 16.0 * i.min(11) as f32,
                    y,
                    reports: true,
                    at_screen: true,
                    time: Some(5000 + if i == 12 { lift } else { i * 16 }),
                    ..PointerInput::default()
                },
            );
            last = told(&mut h, out.effects);
        }
        let (kind, _, body) = last.pop().expect("an end");
        assert_eq!(kind, "swipeend");
        body
    };
    // From the move at 80 ms to the last, at 176, over 100 ms.
    let v = ends(180, Phase::Up)["velocity"].clone();
    assert!(
        (v[0].as_f64().unwrap() + 0.48).abs() < 1e-6 && v[1] == 0.0,
        "{v}"
    );
    assert_eq!(ends(300, Phase::Up)["velocity"], json!([0.0, 0.0]));
    let cut = ends(180, Phase::Cancel);
    assert_eq!(
        (&cut["cut"], &cut["velocity"]),
        (&json!(true), &Value::Null)
    );
}

#[test]
fn a_direct_touchpad_swipes_to_its_stop_and_its_momentum_goes_nowhere() {
    let mut h = session(true);
    assert_eq!(zones(&mut h, Some(both())), None);
    // A begin the terminal guessed from a pause is no swipe.
    let (taken, got) = wheel(
        &mut h,
        Wheel {
            at: at(7.0, 2.0),
            mods: Mods::default(),
            precise: true,
            phase: ScrollPhase::Begin,
            ..Wheel::default()
        },
    );
    assert!(!taken && got.is_empty());
    wheel(
        &mut h,
        Wheel {
            at: at(7.0, 2.0),
            dy: 0.0,
            mods: Mods::default(),
            precise: true,
            phase: ScrollPhase::End,
            ..Wheel::default()
        },
    );
    // A direct one is, wherever the pointer goes after its begin, and its
    // stop carries its last delta.
    assert_eq!(
        pad(&mut h, ScrollPhase::Begin, 5.0, false),
        (true, vec![ev("swipestart", "head"), ev("swipe", "head")])
    );
    assert_eq!(
        pad(&mut h, ScrollPhase::Update, 2.0, false),
        (true, vec![ev("swipe", "head")])
    );
    let out = h.scroll_cells(
        "",
        &ScrollInput {
            device: Device::Touchpad,
            x: 500.0,
            y: 500.0,
            dy: 1.0,
            precise: true,
            phase: ScrollPhase::End,
            velocity: (250.0, -1500.0),
            ..ScrollInput::default()
        },
        &CellsInput::default(),
    );
    assert!(out.taken);
    let got = told(&mut h, out.effects);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, "swipeend");
    // A swipe goes against the content, in pixels a millisecond.
    assert_eq!(got[0].2["velocity"], json!([-0.25, 1.5]));
    assert_eq!(got[0].2["translation"], json!([0.0, -8.0]));
    assert_eq!(got[0].2.get("cut"), None);
    for _ in 0..3 {
        assert_eq!(
            pad(&mut h, ScrollPhase::Momentum, 4.0, false),
            (true, vec![])
        );
    }
    // A cancel cuts it.
    pad(&mut h, ScrollPhase::Begin, 5.0, false);
    let out = h.scroll_cells(
        "",
        &ScrollInput {
            device: Device::Touchpad,
            x: 75.0,
            y: 50.0,
            precise: true,
            phase: ScrollPhase::End,
            ..ScrollInput::default()
        },
        &CellsInput {
            cancel: true,
            ..CellsInput::default()
        },
    );
    let got = told(&mut h, out.effects);
    assert_eq!(got[0].0, "swipeend");
    assert_eq!(got[0].2["cut"], json!(true));
    // The zone going cuts it, and the rest of it and its momentum go
    // nowhere; the next begin is fresh.
    pad(&mut h, ScrollPhase::Begin, 5.0, false);
    let effects = h.handle(&cmd(&[("a", "zones")], b""));
    let got = told(&mut h, effects);
    assert!(
        got.iter()
            .any(|(a, _, b)| a == "swipeend" && b["cut"] == json!(true)),
        "{got:?}"
    );
    assert_eq!(pad(&mut h, ScrollPhase::Update, 5.0, false), (true, vec![]));
    assert_eq!(pad(&mut h, ScrollPhase::End, 5.0, false), (true, vec![]));
    assert_eq!(
        pad(&mut h, ScrollPhase::Momentum, 5.0, false),
        (true, vec![])
    );
    assert_eq!(zones(&mut h, Some(both())), None);
    assert_eq!(
        pad(&mut h, ScrollPhase::Begin, 5.0, false),
        (true, vec![ev("swipestart", "head"), ev("swipe", "head")])
    );
}

#[test]
fn a_wheel_needs_its_exact_keys_and_never_merges_across_keys_or_kind() {
    let mut h = session(false);
    assert_eq!(
        zones(
            &mut h,
            Some(json!([{"id": "w", "c": 0, "r": 0, "w": 30, "h": 10, "wheel": [8, 12]}]))
        ),
        None
    );
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    // Ctrl alone asks for nothing: the terminal's.
    assert_eq!(
        wheel(
            &mut h,
            Wheel {
                mods: ctrl,
                ..Wheel::default()
            }
        ),
        (false, vec![])
    );
    // Super, then Ctrl+Super within the pause: a fresh hit test, two sums.
    let both_keys = Mods {
        ctrl: true,
        super_: true,
        ..Mods::default()
    };
    let a = h.scroll_cells("", &line(SUPER, 1.0), &CellsInput::default());
    let b = h.scroll_cells("", &line(both_keys, 2.0), &CellsInput::default());
    assert!(a.taken && b.taken);
    let mut effects = a.effects;
    effects.extend(b.effects);
    let got: Vec<_> = told(&mut h, effects)
        .into_iter()
        .filter(|(a, _, _)| a == "wheel")
        .collect();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(
        (got[0].2["mods"].clone(), got[0].2["dy"].clone()),
        (json!(8), json!(20.0))
    );
    assert_eq!(
        (got[1].2["mods"].clone(), got[1].2["dy"].clone()),
        (json!(12), json!(40.0))
    );
    // Notches then a touchpad's pixels with the same keys: two sums.
    std::thread::sleep(Duration::from_millis(170));
    let a = h.scroll_cells("", &line(SUPER, 1.0), &CellsInput::default());
    let mut px = line(SUPER, 30.0);
    px.unit = ScrollUnit::Pixels;
    px.precise = true;
    px.device = Device::Touchpad;
    let b = h.scroll_cells("", &px, &CellsInput::default());
    let mut effects = a.effects;
    effects.extend(b.effects);
    let got: Vec<_> = told(&mut h, effects)
        .into_iter()
        .filter(|(a, _, _)| a == "wheel")
        .collect();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[0].2["precise"], json!(false));
    assert_eq!(got[1].2["precise"], json!(true));
    // Within a frame, one sum: in CSS pixels, lines times the cell.
    std::thread::sleep(Duration::from_millis(170));
    let a = h.scroll_cells("", &line(SUPER, 1.0), &CellsInput::default());
    let b = h.scroll_cells("", &line(SUPER, 1.0), &CellsInput::default());
    let mut effects = a.effects;
    effects.extend(b.effects);
    let got: Vec<_> = told(&mut h, effects)
        .into_iter()
        .filter(|(a, _, _)| a == "wheel")
        .collect();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].2["dy"], json!(40.0));
}

/// A wheel's notch of `dy` lines with `mods` over cell (7, 4).
fn line(mods: Mods, dy: f64) -> ScrollInput {
    let (x, y) = at(7.0, 4.0);
    ScrollInput {
        x,
        y,
        dy,
        unit: ScrollUnit::Lines,
        mods,
        ..ScrollInput::default()
    }
}

fn phased(phase: ScrollPhase, mods: Mods) -> Wheel<'static> {
    Wheel {
        dy: 3.0,
        mods,
        precise: true,
        phase,
        ..Wheel::default()
    }
}

#[test]
fn a_phased_wheel_drains_through_its_stop_and_momentum_once_super_is_released() {
    let mut h = session(true);
    assert_eq!(zones(&mut h, Some(both())), None);
    assert_eq!(
        wheel(&mut h, phased(ScrollPhase::Begin, SUPER)),
        (true, vec![ev("wheel", "work")])
    );
    assert_eq!(
        wheel(&mut h, phased(ScrollPhase::Update, SUPER)),
        (true, vec![ev("wheel", "work")])
    );
    // Super let go before the fingers lift: nothing more, to the end.
    let none = Mods::default();
    for phase in [ScrollPhase::Update, ScrollPhase::Update, ScrollPhase::End] {
        assert_eq!(
            wheel(&mut h, phased(phase, none)),
            (true, vec![]),
            "{phase:?}"
        );
    }
    for _ in 0..4 {
        assert_eq!(
            wheel(&mut h, phased(ScrollPhase::Momentum, none)),
            (true, vec![])
        );
    }
    // Pressed again mid-stream, it stays drained.
    assert_eq!(
        wheel(&mut h, phased(ScrollPhase::Begin, SUPER)),
        (true, vec![ev("wheel", "work")])
    );
    wheel(&mut h, phased(ScrollPhase::Update, none));
    assert_eq!(
        wheel(&mut h, phased(ScrollPhase::Update, SUPER)),
        (true, vec![])
    );
    assert_eq!(
        wheel(&mut h, phased(ScrollPhase::End, SUPER)),
        (true, vec![])
    );
    // The next stream with no keys is the terminal's.
    assert_eq!(wheel(&mut h, phased(ScrollPhase::Begin, none)).1, vec![]);
}

#[test]
fn a_wheel_whose_zone_goes_mid_stream_drains_to_its_end() {
    let mut h = session(true);
    assert_eq!(zones(&mut h, Some(both())), None);
    // What was summed before the zone went is told; then nothing.
    let a = h.scroll_cells(
        "",
        &phased_input(ScrollPhase::Begin),
        &CellsInput::default(),
    );
    let effects = h.handle(&cmd(&[("a", "zones"), ("n", "1")], b""));
    let mut all = a.effects;
    all.extend(effects);
    let got = zone_events(&mut h, all);
    assert_eq!(got, [ev("wheel", "work")]);
    // Even with the zone back, the stream it lost stays drained.
    assert_eq!(zones(&mut h, Some(both())), None);
    for phase in [
        ScrollPhase::Update,
        ScrollPhase::End,
        ScrollPhase::Momentum,
        ScrollPhase::Momentum,
    ] {
        assert_eq!(
            wheel(&mut h, phased(phase, SUPER)),
            (true, vec![]),
            "{phase:?}"
        );
    }
    // A new stream hits the zone afresh.
    assert_eq!(
        wheel(&mut h, phased(ScrollPhase::Begin, SUPER)),
        (true, vec![ev("wheel", "work")])
    );
}

fn phased_input(phase: ScrollPhase) -> ScrollInput {
    let (x, y) = at(7.0, 4.0);
    ScrollInput {
        device: Device::Touchpad,
        x,
        y,
        dy: 3.0,
        precise: true,
        phase,
        mods: SUPER,
        ..ScrollInput::default()
    }
}

/// A 0.13 session on the alternate screen, drawing native cells, with a
/// stage `stage` of 10×4 cells at the top left, and zones offered.
fn staged() -> Host {
    let mut h = host();
    h.set_native_cells(true);
    h.set_zones(true, false);
    h.set_scroll_modes(true, true);
    h.set_cursor(0, 0);
    h.handle(&cmd(&[("a", "q"), ("v", "0.13")], b""));
    h
}

fn open_stage(h: &mut Host) {
    h.handle(&cmd(&[("a", "doc"), ("s", "stage")], b"<body></body>"));
    h.handle(&cmd(
        &[
            ("a", "doc"),
            ("s", "ink"),
            ("source", "stage"),
            ("c", "5"),
            ("r", "2"),
        ],
        b"<div style='width:100vw;height:100vh'></div>",
    ));
    let plan = json!({"rev": 1, "views": [{"id": "a", "src": "ink", "r": [0, 0, 50, 30]}]});
    let effects = h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "stage"),
            ("c", "10"),
            ("r", "4"),
            ("C", "1"),
            ("motion", "1"),
        ],
        &rmp_serde::to_vec_named(&plan).unwrap(),
    ));
    let got = told(h, effects);
    assert!(got.iter().all(|(a, _, _)| a != "err"), "{got:?}");
    assert!(h.placement("stage").is_some());
}

/// A Super notch over the stage at cell (7, 2), the zones told where.
fn over_stage() -> Wheel<'static> {
    Wheel {
        surface: "stage",
        at: at(7.0, 2.0),
        cells: CellsInput {
            screen: Some(at(7.0, 2.0)),
            ..CellsInput::default()
        },
        ..Wheel::default()
    }
}

#[test]
fn a_stage_comes_before_a_fresh_wheel_but_not_before_one_a_zone_holds() {
    let mut h = staged();
    assert_eq!(zones(&mut h, Some(both())), None);
    open_stage(&mut h);
    // Fresh over the stage: the stage's.
    let (taken, got) = wheel(&mut h, over_stage());
    assert!(taken);
    assert_eq!(got, []);
    // A stream a zone took over the cells keeps it when a stage opens
    // under it.
    let mut h = staged();
    assert_eq!(zones(&mut h, Some(both())), None);
    assert_eq!(
        wheel(
            &mut h,
            Wheel {
                at: at(7.0, 2.0),
                ..Wheel::default()
            }
        ),
        (true, vec![ev("wheel", "work")])
    );
    open_stage(&mut h);
    assert_eq!(
        wheel(&mut h, over_stage()),
        (true, vec![ev("wheel", "work")])
    );
    // Its zone gone, the rest drains, the stage hearing none of it, even
    // with the zone back, until the stream pauses.
    assert_eq!(zones(&mut h, None), None);
    assert_eq!(zones(&mut h, Some(both())), None);
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(wheel(&mut h, over_stage()), (true, vec![]));
    }
    // The drain expires: the next notch over the stage is the stage's, and
    // over the cells the zone's again.
    std::thread::sleep(Duration::from_millis(170));
    assert_eq!(wheel(&mut h, over_stage()), (true, vec![]));
    std::thread::sleep(Duration::from_millis(170));
    assert_eq!(
        wheel(
            &mut h,
            Wheel {
                at: at(15.0, 6.0),
                ..Wheel::default()
            }
        ),
        (true, vec![ev("wheel", "work")])
    );
    // Other keys in the pause start afresh: a Ctrl+Super notch has no zone.
    let both_keys = Mods {
        ctrl: true,
        super_: true,
        ..Mods::default()
    };
    assert_eq!(
        wheel(
            &mut h,
            Wheel {
                at: at(15.0, 6.0),
                mods: both_keys,
                ..Wheel::default()
            }
        ),
        (false, vec![])
    );
}

/// A 0.13 session with surface `x` placed over cells 0..30 × 0..8 showing
/// `body`, and the zones `both` beneath it.
fn surfaced(body: &str) -> Host {
    let mut h = session(true);
    let html = format!("<style>body{{margin:0}}div{{position:absolute}}</style>{body}");
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        html.as_bytes(),
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "30"),
            ("r", "8"),
            ("q", "2"),
        ],
        b"",
    ));
    h.render_dirty(&mut |_, _, _| {});
    assert_eq!(zones(&mut h, Some(both())), None);
    h
}

#[test]
fn an_element_asking_for_the_wheel_or_a_gesture_comes_before_a_zone() {
    let mut h = surfaced(
        "<div id=g data-on='gesture wheel' style='left:0;top:0;width:100px;height:60px'></div>",
    );
    // Over the element: its own.
    let (taken, got) = wheel(
        &mut h,
        Wheel {
            surface: "x",
            at: at(7.0, 2.0),
            cells: CellsInput {
                screen: Some(at(7.0, 2.0)),
                ..CellsInput::default()
            },
            ..Wheel::default()
        },
    );
    assert!(taken);
    assert_eq!(got, [ev("wheel", "g")]);
    // Over the surface past it: the zone beneath.
    std::thread::sleep(Duration::from_millis(170));
    let (taken, got) = wheel(
        &mut h,
        Wheel {
            surface: "x",
            at: at(15.0, 6.0),
            cells: CellsInput {
                screen: Some(at(15.0, 6.0)),
                ..CellsInput::default()
            },
            ..Wheel::default()
        },
    );
    assert!(taken);
    assert_eq!(got, [ev("wheel", "work")]);
    // A touchpad's pinch the same way.
    let pinch = |h: &mut Host, phase, at: (f32, f32)| {
        let out = h.pinch_cells(
            "x",
            &PinchInput {
                phase,
                x: at.0,
                y: at.1,
                scale: 1.0,
                ..PinchInput::default()
            },
            &CellsInput {
                screen: Some(at),
                ..CellsInput::default()
            },
        );
        (out.taken, zone_events(h, out.effects))
    };
    assert_eq!(
        pinch(&mut h, PinchPhase::Begin, at(7.0, 2.0)),
        (true, vec![ev("gesturestart", "g")])
    );
    assert_eq!(
        pinch(&mut h, PinchPhase::End, at(7.0, 2.0)).1,
        [ev("gestureend", "g")]
    );
    assert_eq!(
        pinch(&mut h, PinchPhase::Begin, at(15.0, 6.0)),
        (true, vec![ev("gesturestart", "work")])
    );
    // Cancelled by the platform: cut.
    let out = h.pinch_cells(
        "x",
        &PinchInput {
            phase: PinchPhase::Cancel,
            scale: 1.0,
            ..PinchInput::default()
        },
        &CellsInput::default(),
    );
    let got = told(&mut h, out.effects);
    assert_eq!(got[0].0, "gestureend");
    assert_eq!(got[0].2["cut"], json!(true));
    // And with no screen place, a surface's pinch is no zone's.
    let out = h.pinch_cells(
        "x",
        &PinchInput {
            phase: PinchPhase::Begin,
            x: 150.0,
            y: 130.0,
            scale: 1.0,
            ..PinchInput::default()
        },
        &CellsInput::default(),
    );
    assert!(!out.taken);
}

#[test]
fn the_old_entry_points_hold_no_zone_context_but_route_the_same() {
    // hotty_host_scroll and Host::scroll: zones still take a modified
    // wheel over the cells, and a phased scroll is never a pad swipe.
    let mut h = session(true);
    assert_eq!(zones(&mut h, Some(both())), None);
    let out = h.scroll("", &line(SUPER, 1.0));
    assert!(out.taken);
    assert_eq!(zone_events(&mut h, out.effects), [ev("wheel", "work")]);
    let (x, y) = at(7.0, 2.0);
    let out = h.scroll(
        "",
        &ScrollInput {
            device: Device::Touchpad,
            x,
            y,
            dy: 5.0,
            precise: true,
            phase: ScrollPhase::Begin,
            ..ScrollInput::default()
        },
    );
    assert!(!out.taken);
}

#[test]
fn a_quick_second_finger_is_a_tap_and_the_swipe_goes_on() {
    let mut h = session(false);
    assert_eq!(zones(&mut h, Some(both())), None);
    assert_eq!(finger(&mut h, 0, Phase::Down, at(7.0, 2.0)), []);
    assert_eq!(finger(&mut h, 1, Phase::Down, at(9.0, 4.0)), []);
    assert_eq!(finger(&mut h, 1, Phase::Up, at(9.0, 4.0)), []);
    assert_eq!(
        finger(&mut h, 0, Phase::Move, at(5.0, 2.0)),
        [ev("swipestart", "head"), ev("swipe", "head")]
    );
    assert_eq!(
        finger(&mut h, 0, Phase::Up, at(5.0, 2.0)),
        [ev("swipeend", "head")]
    );
}

#[test]
fn a_second_finger_cuts_a_swipe_into_a_gesture_and_a_third_joins_it() {
    let mut h = session(false);
    assert_eq!(zones(&mut h, Some(both())), None);
    swipe(&mut h);
    assert_eq!(finger(&mut h, 1, Phase::Down, at(9.0, 6.0)), []);
    let got = {
        let out = h.input(
            None,
            &PointerInput {
                device: Device::Touch,
                id: 1,
                phase: Phase::Move,
                x: at(9.0, 8.0).0,
                y: at(9.0, 8.0).1,
                reports: true,
                at_screen: true,
                ..PointerInput::default()
            },
        );
        told(&mut h, out.effects)
    };
    let kinds: Vec<_> = got
        .iter()
        .map(|(a, t, _)| (a.as_str(), t.as_str()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("swipeend", "head"),
            ("gesturestart", "work"),
            ("gesture", "work")
        ]
    );
    assert_eq!(got[0].2["cut"], json!(true));
    // A third finger inside joins: a `gesture` with three.
    assert_eq!(
        finger(&mut h, 2, Phase::Down, at(12.0, 8.0)),
        [ev("gesture", "work")]
    );
    let out = h.input(
        None,
        &PointerInput {
            device: Device::Touch,
            id: 2,
            phase: Phase::Move,
            x: at(19.0, 10.0).0,
            y: at(19.0, 10.0).1,
            reports: true,
            at_screen: true,
            ..PointerInput::default()
        },
    );
    let got = told(&mut h, out.effects);
    assert_eq!(
        got.last().map(|g| g.2["fingers"].clone()),
        Some(json!(3)),
        "{got:?}"
    );
    // Lifting to two goes on; the next lift ends it; the last is drained.
    assert!(
        finger(&mut h, 2, Phase::Up, at(19.0, 10.0))
            .iter()
            .all(|(a, _)| a != "gestureend")
    );
    assert_eq!(
        finger(&mut h, 1, Phase::Up, at(9.0, 8.0)),
        [ev("gestureend", "work")]
    );
    assert_eq!(finger(&mut h, 0, Phase::Move, at(4.0, 2.0)), []);
    assert_eq!(finger(&mut h, 0, Phase::Up, at(4.0, 2.0)), []);
    // Focus lost mid-gesture cuts it.
    let mut h = session(false);
    assert_eq!(zones(&mut h, Some(both())), None);
    finger(&mut h, 0, Phase::Down, at(4.0, 5.0));
    finger(&mut h, 1, Phase::Down, at(12.0, 5.0));
    finger(&mut h, 1, Phase::Move, at(16.0, 5.0));
    let effects = h.cancel_cells_input();
    let got = told(&mut h, effects);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(
        (got[0].0.as_str(), got[0].2["cut"].clone()),
        ("gestureend", json!(true))
    );
    assert_eq!(finger(&mut h, 1, Phase::Move, at(18.0, 5.0)), []);
}

// Fingers on a surface over a gesture zone (§9.13).

/// Cells of 15×30 device pixels at 1.5 device pixels a CSS pixel, a
/// 0.13 session with `both` zones, and surface `x` holding `body`, placed
/// so its top left is at device pixel `ORIGIN` of the screen's cells:
/// neither cells nor whole.
fn passive(body: &str) -> Host {
    let mut h = Host::new(Config {
        metrics: Metrics {
            cell_w: 15,
            cell_h: 30,
            scale: 1.5,
        },
        ..Config::default()
    });
    h.set_zones(true, false);
    h.handle(&cmd(&[("a", "q"), ("v", "0.13")], b""));
    h.set_scroll_modes(true, true);
    let html = format!("<style>body{{margin:0}}div{{position:absolute}}</style>{body}");
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        html.as_bytes(),
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "30"),
            ("r", "8"),
            ("q", "2"),
        ],
        b"",
    ));
    h.render_dirty(&mut |_, _, _| {});
    assert_eq!(zones(&mut h, Some(both())), None);
    h
}

const ORIGIN: (f32, f32) = (37.5, 52.5);

/// A finger on surface `x` at its device pixel `local`, the terminal
/// telling where that is on the screen (`ORIGIN` from it) or not: whose
/// it is, and every event told, kind, `t` and body.
fn on_x(
    h: &mut Host,
    id: u64,
    phase: Phase,
    local: (f32, f32),
    screen: bool,
) -> (hotty_blitz::Touch, Vec<(String, String, Value)>) {
    let out = h.input_cells(
        Some("x"),
        &PointerInput {
            device: Device::Touch,
            id,
            phase,
            x: local.0,
            y: local.1,
            reports: true,
            at_screen: true,
            ..PointerInput::default()
        },
        &CellsInput {
            screen: screen.then_some((local.0 + ORIGIN.0, local.1 + ORIGIN.1)),
            ..CellsInput::default()
        },
    );
    (out.touch, told(h, out.effects))
}

/// What of `got` is not the terminal's `pointer`: kind and `t`.
fn heard(got: &[(String, String, Value)]) -> Vec<(String, String)> {
    got.iter()
        .filter(|(a, _, _)| a != "pointer")
        .map(|(a, t, _)| (a.clone(), t.clone()))
        .collect()
}

/// Two fingers on `x`, 180 device pixels apart on its row 1, the second
/// then moving halfway in: the events of each step after the downs.
fn pinch_on_x(h: &mut Host, screen: bool) -> Vec<Vec<(String, String, Value)>> {
    let mut steps = Vec::new();
    steps.push(on_x(h, 0, Phase::Down, (20.0, 30.0), screen).1);
    steps.push(on_x(h, 1, Phase::Down, (200.0, 30.0), screen).1);
    steps.push(on_x(h, 1, Phase::Move, (110.0, 30.0), screen).1);
    steps.push(on_x(h, 1, Phase::Up, (110.0, 30.0), screen).1);
    steps.push(on_x(h, 0, Phase::Up, (20.0, 30.0), screen).1);
    steps
}

#[test]
fn two_fingers_on_a_passive_surface_pinch_the_gesture_zone_beneath_at_their_screen_cells() {
    let mut h = passive("<div id=a data-on=click style='inset:0'>a</div>");
    let steps = pinch_on_x(&mut h, true);
    assert!(heard(&steps[0]).is_empty(), "{:?}", steps[0]);
    assert!(heard(&steps[1]).is_empty(), "{:?}", steps[1]);
    // Its first finger is at screen pixel (57.5, 82.5), cell (3, 2), and on
    // the surface's own cell (1, 1), outside the zone: the zone is hit
    // where the fingers are on the screen. Halfway in, the centre is at
    // screen pixel (102.5, 82.5), cell (6, 2), and the spread halved.
    assert_eq!(
        heard(&steps[2]),
        [ev("gesturestart", "work"), ev("gesture", "work")]
    );
    let gesture = &steps[2][steps[2].len() - 1].2;
    assert_eq!(
        (gesture["c"].clone(), gesture["r"].clone()),
        (json!(6), json!(2))
    );
    assert_eq!(gesture["scale"], json!(0.5));
    assert_eq!(heard(&steps[3]), [ev("gestureend", "work")]);
    // The surface heard nothing of them: the first finger's lift is no tap.
    assert!(heard(&steps[4]).is_empty(), "{:?}", steps[4]);
}

#[test]
fn without_its_screen_point_a_finger_on_a_surface_reaches_no_zone() {
    let mut h = passive("<div id=a data-on=click style='inset:0'>a</div>");
    let steps = pinch_on_x(&mut h, false);
    assert!(
        steps.iter().flatten().all(|(_, t, _)| t != "work"),
        "{steps:?}"
    );
}

#[test]
fn a_gesture_listener_on_the_surface_keeps_its_fingers() {
    let mut h = passive("<div id=g data-on=gesture style='inset:0'>g</div>");
    let steps = pinch_on_x(&mut h, true);
    assert_eq!(
        heard(&steps[2]),
        [ev("gesturestart", "g"), ev("gesture", "g")]
    );
    assert_eq!(heard(&steps[3]), [ev("gestureend", "g")]);
    assert!(
        steps.iter().flatten().all(|(_, t, _)| t != "work"),
        "{steps:?}"
    );
}

#[test]
fn a_drag_or_a_pan_already_under_way_keeps_its_finger_from_the_zone() {
    use hotty_blitz::Touch;
    for body in [
        // Nothing scrolls: the finger drags on the surface.
        "<div id=a data-on='click drag' style='inset:0'>a</div>",
        // It scrolls: the finger pans it.
        "<div id=a style='inset:0;overflow:auto'><div style='height:2000px'>a</div></div>",
    ] {
        let mut h = passive(body);
        on_x(&mut h, 0, Phase::Down, (20.0, 30.0), true);
        let (first, _) = on_x(&mut h, 0, Phase::Move, (20.0, 90.0), true);
        assert_ne!(first, Touch::Undecided, "{body}");
        let mut got = Vec::new();
        got.extend(on_x(&mut h, 1, Phase::Down, (200.0, 30.0), true).1);
        got.extend(on_x(&mut h, 1, Phase::Move, (110.0, 30.0), true).1);
        let (again, more) = on_x(&mut h, 0, Phase::Move, (20.0, 120.0), true);
        got.extend(more);
        got.extend(on_x(&mut h, 1, Phase::Up, (110.0, 30.0), true).1);
        got.extend(on_x(&mut h, 0, Phase::Up, (20.0, 120.0), true).1);
        assert!(got.iter().all(|(_, t, _)| t != "work"), "{body}: {got:?}");
        assert_eq!(again, first, "{body}");
    }
}

#[test]
fn a_quick_second_finger_on_a_passive_surface_leaves_the_first_its_tap() {
    let mut h = passive("<div id=a data-on=click style='inset:0'>a</div>");
    on_x(&mut h, 0, Phase::Down, (20.0, 30.0), true);
    on_x(&mut h, 1, Phase::Down, (200.0, 30.0), true);
    let lift = on_x(&mut h, 1, Phase::Up, (200.0, 30.0), true).1;
    assert!(heard(&lift).is_empty(), "{lift:?}");
    let tap = on_x(&mut h, 0, Phase::Up, (20.0, 30.0), true).1;
    assert!(heard(&tap).contains(&ev("click", "a")), "{tap:?}");
}

#[test]
fn a_stage_keeps_the_fingers_on_it_from_the_zone_beneath() {
    let mut h = staged();
    open_stage(&mut h);
    assert_eq!(zones(&mut h, Some(both())), None);
    let mut got = Vec::new();
    for (id, phase, cell) in [
        (0, Phase::Down, (11.0, 5.0)),
        (1, Phase::Down, (19.0, 5.0)),
        (1, Phase::Move, (15.0, 5.0)),
        (1, Phase::Up, (15.0, 5.0)),
        (0, Phase::Up, (11.0, 5.0)),
    ] {
        let screen = at(cell.0, cell.1);
        // The stage is placed at cell (10, 4).
        let local = (screen.0 - 100.0, screen.1 - 80.0);
        let out = h.input_cells(
            Some("stage"),
            &PointerInput {
                device: Device::Touch,
                id,
                phase,
                x: local.0,
                y: local.1,
                reports: true,
                at_screen: true,
                ..PointerInput::default()
            },
            &CellsInput {
                screen: Some(screen),
                ..CellsInput::default()
            },
        );
        assert_eq!(out.touch, hotty_blitz::Touch::Surface);
        got.extend(zone_events(&mut h, out.effects));
    }
    assert!(got.iter().all(|(_, t)| t != "work"), "{got:?}");
}

/// A finger at `screen`, a device pixel of the screen's cells, on the
/// cells or on surface `x` (whose top left is at `ORIGIN`): every event
/// told.
fn mixed(
    h: &mut Host,
    on_surface: bool,
    id: u64,
    phase: Phase,
    screen: (f32, f32),
) -> Vec<(String, String, Value)> {
    if on_surface {
        let local = (screen.0 - ORIGIN.0, screen.1 - ORIGIN.1);
        return on_x(h, id, phase, local, true).1;
    }
    let out = h.input_cells(
        None,
        &PointerInput {
            device: Device::Touch,
            id,
            phase,
            x: screen.0,
            y: screen.1,
            reports: true,
            at_screen: true,
            ..PointerInput::default()
        },
        &CellsInput::default(),
    );
    told(h, out.effects)
}

#[test]
fn a_finger_on_the_cells_and_one_on_a_passive_surface_pinch_the_zone_in_either_order() {
    // Row 4 of the screen, under the surface; cells 3 and 15, the second
    // moving to 9: the centre at cell (6, 4), the spread halved.
    let (a, b, b2) = ((57.5, 135.0), (237.5, 135.0), (147.5, 135.0));
    for first_on_surface in [false, true] {
        let mut h = passive("<div id=a data-on=click style='inset:0'>a</div>");
        let second = !first_on_surface;
        let down = [
            mixed(&mut h, first_on_surface, 0, Phase::Down, a),
            mixed(&mut h, second, 1, Phase::Down, b),
        ];
        assert!(down.iter().all(|got| heard(got).is_empty()), "{down:?}");
        let got = mixed(&mut h, second, 1, Phase::Move, b2);
        assert_eq!(
            heard(&got),
            [ev("gesturestart", "work"), ev("gesture", "work")],
            "first on the surface: {first_on_surface}"
        );
        let g = &got[got.len() - 1].2;
        assert_eq!((g["c"].clone(), g["r"].clone()), (json!(6), json!(4)));
        assert_eq!(g["scale"], json!(0.5));
        // The first finger's moves are the gesture's now, and nothing else's.
        let got = mixed(&mut h, first_on_surface, 0, Phase::Move, (42.5, 135.0));
        assert_eq!(heard(&got), [ev("gesture", "work")], "{got:?}");
        let got = mixed(&mut h, second, 1, Phase::Up, b2);
        assert_eq!(heard(&got), [ev("gestureend", "work")]);
        let got = mixed(&mut h, first_on_surface, 0, Phase::Up, (42.5, 135.0));
        assert!(heard(&got).is_empty(), "{got:?}");
    }
}

#[test]
fn a_pinch_follows_the_screen_points_told_after_its_surface_moves() {
    // Cells 10×20 at one device pixel a CSS pixel; one gesture zone over
    // the first 60×20 cells. Contacts at screen x 175 and 375; the second
    // moves to 325, then the surface moves right by 50 and the second goes
    // to 275 on the screen, 225 on the surface. The pinch is the screen's:
    // centre 225 (cell 22), spread 100 of 200, translation -50.
    for first_on_surface in [true, false] {
        let mut h = session(false);
        let html = "<style>body{margin:0}div{position:absolute;inset:0}</style>\
                    <div id=a data-on=click>a</div>";
        h.handle(&cmd(
            &[("a", "doc"), ("s", "x"), ("q", "2")],
            html.as_bytes(),
        ));
        h.handle(&cmd(
            &[
                ("a", "place"),
                ("s", "x"),
                ("c", "60"),
                ("r", "10"),
                ("q", "2"),
            ],
            b"",
        ));
        h.render_dirty(&mut |_, _, _| {});
        let wide = json!([{"id": "wide", "c": 0, "r": 0, "w": 60, "h": 20, "gesture": true}]);
        assert_eq!(zones(&mut h, Some(wide)), None);
        let y = 50.0;
        // A finger at screen x `sx` while the surface's left edge is at
        // `origin`: on the surface, or (`cells`) on the cells.
        let mut step = |h: &mut Host, id: u64, phase: Phase, sx: f32, origin: f32, cells: bool| {
            let out = h.input_cells(
                (!cells).then_some("x"),
                &PointerInput {
                    device: Device::Touch,
                    id,
                    phase,
                    x: if cells { sx } else { sx - origin },
                    y,
                    reports: true,
                    at_screen: true,
                    ..PointerInput::default()
                },
                &CellsInput {
                    screen: (!cells).then_some((sx, y)),
                    ..CellsInput::default()
                },
            );
            told(h, out.effects)
        };
        let a_cells = !first_on_surface;
        step(&mut h, 0, Phase::Down, 175.0, 0.0, a_cells);
        step(&mut h, 1, Phase::Down, 375.0, 0.0, false);
        let got = step(&mut h, 1, Phase::Move, 325.0, 0.0, false);
        assert!(heard(&got).contains(&ev("gesturestart", "wide")), "{got:?}");
        // The surface moved: the first finger, still, tells nothing.
        let got = step(&mut h, 1, Phase::Move, 275.0, 50.0, false);
        let g = &got.last().expect("a gesture").2;
        assert_eq!(g["scale"], json!(0.5), "{got:?}");
        let got = step(&mut h, 1, Phase::Up, 275.0, 50.0, false);
        let end = got
            .iter()
            .find(|(a, _, _)| a == "gestureend")
            .map(|(_, _, b)| b.clone())
            .expect("gestureend");
        assert_eq!(end["c"], json!(22), "{end}");
        assert_eq!(end["scale"], json!(0.5), "{end}");
        assert_eq!(end["translation"], json!([-50.0, 0.0]), "{end}");
        let got = step(&mut h, 0, Phase::Up, 175.0, 50.0, a_cells);
        assert!(heard(&got).is_empty(), "{got:?}");
    }
}
