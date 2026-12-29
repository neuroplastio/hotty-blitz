//! Local feedback (SPEC §9.11) and scroll snap events (§9.12) beyond what
//! the shared vectors check: what it paints, and which scrolls report.

mod common;

use common::{body, delta_cmd};
use hotty::Message;
use hotty::host::{Output, Splitter};
use hotty_blitz::{
    Config, Device, Effect, Host, Metrics, Mods, Phase, PointerInput, PointerKind, ScrollInput,
    ScrollPhase, ScrollUnit, TouchPhase,
};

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

/// Surface `x`, 40 by 8 cells, showing `doc`, paced.
fn placed(doc: &str) -> Host {
    placed_in("0.12", doc)
}

/// [`placed`] in a session of version `v`.
fn placed_in(v: &str, doc: &str) -> Host {
    let mut h = host();
    let q = cmd(&[("a", "q"), ("n", "1"), ("v", v)], "");
    let fx = h.handle(&q);
    h.pace(fx);
    h.handle(&cmd(&[("a", "doc"), ("s", "x"), ("scroll", "3")], doc));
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
    h
}

/// Renders, and returns the events the effects and the host hold.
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
                if let Output::Command(c) = ev {
                    out.push(c);
                }
            });
        }
    }
    out
}

fn pointer(h: &mut Host, kind: PointerKind, x: f32, y: f32) {
    let fx = h.pointer("x", kind, x, y, Mods::default());
    events(h, fx);
}

/// The pixels that differ between the frame as painted piece by piece and
/// the same state painted whole.
fn unlike_a_full_paint(h: &mut Host) -> usize {
    h.render_dirty(&mut |_, _, _| {});
    let piecewise = h.frame("x").unwrap().rgba.clone();
    h.repaint();
    h.render_dirty(&mut |_, _, _| {});
    let whole = &h.frame("x").unwrap().rgba;
    piecewise
        .chunks(4)
        .zip(whole.chunks(4))
        .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 1))
        .count()
}

const CARD: &str = "<style>body{margin:0;background:#222;color:#eee;font:14px sans-serif}
    #card{position:absolute;left:100px;top:40px;width:120px;height:60px;background:#468;
    translate:calc(var(--hotty-translate-x,0)*1px) calc(var(--hotty-translate-y,0)*1px)}
    #card:active{background:#6a8;box-shadow:0 4px 12px #000}
    #card[data-hotty-moving]{outline:3px solid #f44}
    #card[aria-busy]{opacity:.8}
    #pad{position:absolute;left:0;top:110px;width:400px;height:50px;background:#333;
    --hotty-ink:4px #fc0}</style>
    <div id=card data-on=drag>card</div><div id=pad data-on=drag data-ink></div>";

#[test]
fn what_a_drag_shows_paints_as_a_full_paint_does() {
    let mut h = placed(CARD);
    events(&mut h, Vec::new());
    for (from, moves) in [
        ((130.0, 60.0), [(170.0, 70.0), (240.0, 90.0), (60.0, 20.0)]),
        (
            (20.0, 120.0),
            [(90.0, 150.0), (200.0, 125.0), (390.0, 158.0)],
        ),
    ] {
        pointer(&mut h, PointerKind::Move, from.0, from.1);
        let before = h.frame("x").unwrap().rgba.clone();
        pointer(&mut h, PointerKind::Down, from.0, from.1);
        if from.1 < 100.0 {
            let style = |h: &Host| h.computed_style("x", "#card", "outline-style", false);
            assert_eq!(style(&h), "solid", "[data-hotty-moving] matches");
        }
        for (x, y) in moves {
            pointer(&mut h, PointerKind::Move, x, y);
            assert_ne!(h.frame("x").unwrap().rgba, before);
            assert_eq!(unlike_a_full_paint(&mut h), 0, "moved to {x},{y}");
        }
        pointer(&mut h, PointerKind::Up, moves[2].0, moves[2].1);
        assert_eq!(unlike_a_full_paint(&mut h), 0, "released");
        pointer(&mut h, PointerKind::Leave, 0.0, 0.0);
        let fx = h.handle(&cmd(&[("a", "ready"), ("s", "x"), ("ack", "99")], ""));
        events(&mut h, fx);
        assert_eq!(unlike_a_full_paint(&mut h), 0, "answered");
    }
}

#[test]
fn ink_goes_with_the_answer_to_the_drags_end() {
    let mut h = placed(CARD);
    events(&mut h, Vec::new());
    let clean = h.frame("x").unwrap().rgba.clone();
    pointer(&mut h, PointerKind::Down, 20.0, 120.0);
    pointer(&mut h, PointerKind::Move, 200.0, 150.0);
    pointer(&mut h, PointerKind::Up, 200.0, 150.0);
    pointer(&mut h, PointerKind::Leave, 0.0, 0.0);
    assert_ne!(h.frame("x").unwrap().rgba, clean, "ink shows");
    let fx = h.handle(&cmd(&[("a", "ready"), ("s", "x"), ("ack", "99")], ""));
    events(&mut h, fx);
    assert!(h.frame("x").unwrap().rgba == clean, "ink is gone");
}

#[test]
fn ink_that_turns_and_commits_paints_as_a_full_paint_does() {
    let mut h = placed(
        "<style>body{margin:0;background:#222}
         html{transform-origin:0 0;transform:translate(5px,3px) scale(1.2)}
         #pad{width:320px;height:120px;background:#333;--hotty-ink:5px #fc0}</style>
         <div id=pad data-on='drag path' data-steps='320 120' data-ink></div>",
    );
    events(&mut h, Vec::new());
    pointer(&mut h, PointerKind::Down, 20.0, 80.0);
    let turns = [
        (24.0, 20.0),
        (90.0, 18.0),
        (92.0, 130.0),
        (200.0, 132.0),
        (201.0, 131.0),
        (60.0, 40.0),
        (340.0, 30.0),
        (338.0, 120.0),
    ];
    for (i, (x, y)) in turns.into_iter().enumerate() {
        pointer(&mut h, PointerKind::Move, x, y);
        assert_eq!(unlike_a_full_paint(&mut h), 0, "moved to {x},{y}");
        let ack = i.to_string();
        let before = h.frame("x").unwrap().rgba.clone();
        let fx = h.handle(&cmd(&[("a", "ready"), ("s", "x"), ("ack", &ack)], ""));
        events(&mut h, fx);
        let committed = h.frame("x").unwrap().rgba != before;
        assert_eq!(committed, i > 1, "round {i} takes its ink");
        assert_eq!(unlike_a_full_paint(&mut h), 0, "round {i} answered");
    }
}

#[test]
fn in_a_scaled_root_a_dragged_element_stays_under_the_pointer_on_its_grid() {
    let drag = |root: &str, release: &str| {
        let mut h = placed(&format!(
            "<style>body{{margin:0}}html{{transform-origin:0 0;{root}}}
             #a{{width:40px;height:20px}}</style>
             <div id=a data-on=drag data-release='{release}'></div>",
        ));
        events(&mut h, Vec::new());
        pointer(&mut h, PointerKind::Down, 10.0, 10.0);
        pointer(&mut h, PointerKind::Move, 40.0, 55.0);
        let shown = |h: &Host| {
            ["--hotty-translate-x", "--hotty-translate-y"]
                .map(|p| h.computed_style("x", "#a", p, false))
        };
        let moving = shown(&h);
        pointer(&mut h, PointerKind::Up, 40.0, 55.0);
        assert_eq!(shown(&h), moving, "held as it was let go");
        moving
    };
    assert_eq!(drag("", ""), ["30", "45"]);
    assert_eq!(drag("transform:scale(1.5,2)", ""), ["20", "22.5"]);
    assert_eq!(drag("scale:1.5 2", ""), ["20", "22.5"]);
    assert_eq!(drag("transform:scale(1.5,2)", "grid(8)"), ["24", "24"]);
}

#[test]
fn under_a_transformed_root_ink_and_steps_are_where_the_pointer_is() {
    // Drawn at 50,25 and 300 by 90.
    let mut h = placed(
        "<style>body{margin:0;background:#000}
         html{transform-origin:0 0;transform:translate(20px,10px) scale(1.5)}
         #pad{position:absolute;left:20px;top:10px;width:200px;height:60px;
         --hotty-ink:4px #f00}</style>
         <div id=pad data-on='drag click' data-steps='200 60' data-ink></div>",
    );
    events(&mut h, Vec::new());
    let last = |h: &mut Host, fx| {
        let evs = events(h, fx);
        let of_pad = evs.iter().rev().find(|e| e.get("t") == Some("pad"));
        body(&of_pad.expect("an event").payload)
    };
    let answer = cmd(&[("a", "ready"), ("s", "x"), ("ack", "99")], "");

    pointer(&mut h, PointerKind::Move, 200.0, 70.0);
    h.pointer("x", PointerKind::Down, 200.0, 70.0, Mods::default());
    h.handle(&answer);
    let fx = h.pointer("x", PointerKind::Up, 200.0, 70.0, Mods::default());
    let click = last(&mut h, fx);
    assert_eq!((&click["x"], &click["y"]), (&100.into(), &30.into()));
    let area = ["c", "r", "w", "h"].map(|k| click["area"][k].as_u64().unwrap());
    assert_eq!(area, [5, 1, 30, 5]);
    h.handle(&answer);

    pointer(&mut h, PointerKind::Down, 80.0, 70.0);
    pointer(&mut h, PointerKind::Move, 320.0, 70.0);
    let frame = h.frame("x").unwrap();
    let inked = (0..160)
        .filter(|y| frame.rgba[(y * frame.width as usize + 300) * 4] > 200)
        .collect::<Vec<_>>();
    assert_eq!(inked, (67..73).collect::<Vec<_>>(), "the ink at x=300");
    let fx = h.handle(&answer);
    let drag = last(&mut h, fx);
    assert_eq!((&drag["x"], &drag["y"]), (&180.into(), &30.into()));
}

#[test]
fn a_finger_drags_what_the_host_moves_and_holds_active_until_it_lifts() {
    let mut h = placed(
        "<style>body{margin:0}#t{width:100px;height:40px;touch-action:none}</style>
         <div id=t data-on=drag>t</div>",
    );
    events(&mut h, Vec::new());
    let finger = |h: &mut Host, phase, x, y| {
        let out = h.touch("x", phase, x, y, Mods::default());
        events(h, out.effects);
        let names = ["--hotty-translate-x".to_string()];
        let look = h.look("x", "t", &names).unwrap();
        (look.properties[0].clone(), look.active)
    };
    finger(&mut h, TouchPhase::Down, 20.0, 20.0);
    let moved = finger(&mut h, TouchPhase::Move, 90.0, 20.0);
    assert_eq!(moved, (Some("70".into()), true));
    // Held where it was let go until the program answers.
    let lifted = finger(&mut h, TouchPhase::Up, 90.0, 20.0);
    assert_eq!(lifted, (Some("70".into()), false));
}

/// A toast's rail: a gap, the toast, a gap, resting on the toast.
const RAIL: &str = "<style>body{margin:0}b{flex:none;width:100px;height:40px;scroll-snap-align:start}
    #sc{display:flex;width:100px;overflow-x:scroll;scroll-snap-type:x mandatory;scrollbar-width:none}
    </style><div id=sc><b id=p>gap</b><b id=q>toast</b><b id=r>gap</b></div>";

/// A slow pan, with the finger held still longer than a wheel gesture lasts
/// and a delta arriving meanwhile: the rail goes with the finger pixel for
/// pixel and snaps only once it lifts.
#[test]
fn a_held_fingers_pan_snaps_only_after_the_lift() {
    let mut h = placed(RAIL);
    events(&mut h, Vec::new());
    let reveal = delta_cmd(
        &[("s", "x"), ("q", "2")],
        "reveal",
        Some("q"),
        Some("start"),
        "",
    );
    let fx = h.handle(&reveal);
    events(&mut h, fx);
    let offset = |h: &Host| 50.0 - h.element_centre("x", "p").expect("the first gap").0;
    assert_eq!(offset(&h), 100.0);
    let pan = |h: &mut Host, phase, dx| {
        let out = h.scroll(
            "x",
            &ScrollInput {
                device: Device::Touch,
                x: 50.0,
                y: 20.0,
                dx,
                unit: ScrollUnit::Pixels,
                precise: true,
                phase,
                ..ScrollInput::default()
            },
        );
        assert!(out.taken);
        events(h, out.effects);
    };
    pan(&mut h, ScrollPhase::Begin, 3.0);
    assert_eq!(offset(&h), 103.0);
    for (i, to) in (1..=20).map(|i| (i, 103.0 + 4.0 * i as f32)) {
        if i % 7 == 0 {
            std::thread::sleep(std::time::Duration::from_millis(200));
            events(&mut h, Vec::new());
            let fill = delta_cmd(&[("s", "x"), ("q", "2")], "text", Some("r"), None, "filled");
            let fx = h.handle(&fill);
            events(&mut h, fx);
            assert_eq!(offset(&h), to - 4.0, "held before move {i}");
        }
        pan(&mut h, ScrollPhase::Update, 4.0);
        assert_eq!(offset(&h), to, "move {i}");
    }
    // As hottyterm ends it: no surface, no position.
    let end = h.scroll(
        "",
        &ScrollInput {
            device: Device::Touch,
            phase: ScrollPhase::End,
            precise: true,
            ..ScrollInput::default()
        },
    );
    events(&mut h, end.effects);
    // The lift carries the speed of the pan's last steps where a scroll
    // coasts (SPEC §5.3): the rail goes on to its snap position.
    h.animate(std::time::Instant::now() + std::time::Duration::from_secs(5));
    events(&mut h, Vec::new());
    assert_eq!(offset(&h), 200.0);
}

/// How many pixels the ink of a stroke left to right covers in column `x`.
fn inked(v: &str, ink: &str, pressures: [f32; 2]) -> [usize; 2] {
    let mut h = placed_in(
        v,
        &format!(
            "<style>body{{margin:0;background:#000}}
             #pad{{width:400px;height:160px;--hotty-ink:20px #fff}}</style>
             <div id=pad data-on=drag data-ink='{ink}'></div>"
        ),
    );
    events(&mut h, Vec::new());
    for (i, phase) in [Phase::Down, Phase::Move, Phase::Move]
        .into_iter()
        .enumerate()
    {
        let out = h.input(
            Some("x"),
            &PointerInput {
                device: Device::Pen,
                phase,
                x: 50.0 + 150.0 * i as f32,
                y: 80.0,
                time: Some(1000 + 10 * i as u32),
                pressure: Some(pressures[i.min(1)]),
                ..PointerInput::default()
            },
        );
        events(&mut h, out.effects);
    }
    assert_eq!(unlike_a_full_paint(&mut h), 0);
    let f = h.frame("x").unwrap();
    [50, 300].map(|x| {
        (0..f.height)
            .filter(|y| f.rgba[(4 * (y * f.width + x)) as usize] > 127)
            .count()
    })
}

#[test]
fn variable_ink_is_as_wide_as_the_pen_presses() {
    let [start, end] = inked("0.13", "variable", [0.0, 1.0]);
    assert!((4..=6).contains(&start), "{start}");
    assert!((19..=21).contains(&end), "{end}");
    // Any other value is constant ink, as every one is before 0.13.
    for (v, ink) in [("0.13", ""), ("0.13", "wide"), ("0.12", "variable")] {
        let [start, end] = inked(v, ink, [0.0, 1.0]);
        assert!((19..=21).contains(&start) && start == end, "{v} {ink}");
    }
}

#[test]
fn a_pan_gain_is_a_decimal_from_a_tenth_to_ten() {
    let pan = |v: &str, gain: &str, precise: bool| {
        let mut h = placed_in(
            v,
            &format!(
                "<style>body{{margin:0}}#m{{width:400px;height:160px}}</style>
                 <div id=m data-on=wheel data-wheel=move data-pan-gain='{gain}'></div>"
            ),
        );
        events(&mut h, Vec::new());
        let out = h.scroll(
            "x",
            &ScrollInput {
                x: 50.0,
                y: 50.0,
                dy: 8.0,
                unit: ScrollUnit::Pixels,
                precise,
                ..ScrollInput::default()
            },
        );
        let mut sent = events(&mut h, out.effects);
        // It waits for the answer to the event before it.
        let fx = h.handle(&cmd(&[("a", "ready"), ("s", "x"), ("ack", "1")], ""));
        sent.extend(events(&mut h, fx));
        let wheel = sent.iter().find(|m| m.get("e") == Some("wheel")).unwrap();
        let shown = h.computed_style("x", "#m", "--hotty-translate-y", false);
        (body(&wheel.payload)["dy"].as_f64().unwrap(), shown)
    };
    let (plain, at) = pan("0.13", "", true);
    for (gain, by) in [("2", 2.0), ("0.1", 0.1), ("10", 10.0), (".5", 0.5)] {
        let (dy, shown) = pan("0.13", gain, true);
        assert!((dy - plain * by).abs() < 1e-3, "{gain}: {dy}");
        let (shown, at): (f64, f64) = (shown.parse().unwrap(), at.parse().unwrap());
        assert!((shown - at * by).abs() < 1e-2, "{gain}: {shown}");
    }
    for gain in ["0", "0.09", "10.1", "-2", "+2", "2px", "1e0", "nan", "inf"] {
        assert_eq!(pan("0.13", gain, true), (plain, at.clone()), "{gain}");
    }
    assert_eq!(pan("0.12", "2", true), (plain, at));
    assert_eq!(pan("0.13", "2", false), pan("0.13", "", false));
}
