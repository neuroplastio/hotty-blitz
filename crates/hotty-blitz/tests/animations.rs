//! CSS animations and transitions play over time, and stop.

mod common;

use common::delta_cmd;
use hotty::Message;
use hotty_blitz::{Config, Damage, Host, Metrics, Mods, PointerKind};
use std::time::{Duration, Instant};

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

fn render(h: &mut Host) -> Vec<(String, u32, u32, Damage)> {
    let mut frames = Vec::new();
    h.render_dirty(&mut |name, f, damage| {
        frames.push((name.to_string(), f.width, f.height, damage.clone()))
    });
    frames
}

/// The pixel at `(x, y)` of the surface's last frame, as RGB.
fn pixel(h: &Host, s: &str, x: u32, y: u32) -> [u8; 3] {
    let f = h.frame(s).unwrap();
    let i = ((y * f.width + x) * 4) as usize;
    [f.rgba[i], f.rgba[i + 1], f.rgba[i + 2]]
}

/// An 80x10 surface (800x200 px, large enough that a small change repaints
/// only part of it) whose document is `html`.
fn doc(h: &mut Host, html: &str) {
    h.handle(&cmd(&[("a", "doc"), ("s", "x")], html));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "80"), ("r", "10")],
        "",
    ));
    render(h);
}

const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const GREEN: [u8; 3] = [0, 128, 0];

/// The colour `p` of the way from `from` to `to` rounds to.
fn at(from: [u8; 3], to: [u8; 3], p: f64) -> [u8; 3] {
    [0, 1, 2]
        .map(|c| (f64::from(from[c]) + (f64::from(to[c]) - f64::from(from[c])) * p).round() as u8)
}

/// The colour the transition or animation shows somewhere between `lo` and
/// `hi` of the way from `from` to `to`: each channel between what the ends
/// round to, a rounding step either side.
fn between(got: [u8; 3], from: [u8; 3], to: [u8; 3], lo: f64, hi: f64) {
    let (a, b) = (at(from, to, lo), at(from, to, hi));
    for c in 0..3 {
        let (x, y) = (
            a[c].min(b[c]).saturating_sub(1),
            a[c].max(b[c]).saturating_add(1),
        );
        assert!(
            got[c] >= x && got[c] <= y,
            "channel {c} is {}, between {x} and {y} (at {lo}..={hi} of the way)",
            got[c]
        );
    }
}

/// A `div` that transitions its background from red to blue, `8s` linear,
/// at the top left of the surface.
const BOX: &str = "position:absolute;left:0;top:0;width:50px;height:50px;";

#[test]
fn a_transition_animates_over_its_duration_and_stops() {
    let mut h = host();
    doc(
        &mut h,
        &format!(
            "<body style='margin:0'><div id=a style='{BOX}background:rgb(255,0,0);transition:background-color 8s linear'></div></body>"
        ),
    );
    assert!(h.next_frame().is_none(), "nothing is animating yet");
    assert_eq!(pixel(&h, "x", 10, 10), RED);

    // The style changes: the transition starts at the render that shows it.
    h.handle(&delta_cmd(
        &[("s", "x"), ("n", "1")],
        "attr",
        Some("a"),
        Some("style"),
        &format!("{BOX}background:rgb(0,0,255);transition:background-color 8s linear"),
    ));
    let before = Instant::now();
    render(&mut h);
    let after = Instant::now();
    assert_eq!(
        pixel(&h, "x", 10, 10),
        RED,
        "a transition starts at its from value"
    );
    assert!(h.next_frame().is_some(), "the transition wants frames");

    // A quarter of the way in, and three quarters, whatever the render that
    // started it took: the transition began between `before` and `after`.
    for (secs, p) in [(2.0, 0.25), (6.0, 0.75)] {
        h.animate(after + Duration::from_secs_f64(secs));
        render(&mut h);
        between(
            pixel(&h, "x", 10, 10),
            RED,
            BLUE,
            p,
            p + (after - before).as_secs_f64() / 8.0,
        );
    }

    // Its box, and only its box, is repainted as it goes.
    h.animate(after + Duration::from_secs_f64(6.5));
    match render(&mut h).remove(0).3 {
        Damage::Rects(rs) => assert!(
            rs.iter().all(|r| r.x + r.w <= 80 && r.y + r.h <= 80),
            "{rs:?}"
        ),
        d => panic!("a transition repaints the div's box, not the frame: {d:?}"),
    }

    // Past its end the transition is gone: the style stands, and the host
    // asks for no frame any more.
    h.animate(after + Duration::from_secs_f64(9.0));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 10, 10), BLUE);
    assert!(h.next_frame().is_none(), "the transition has ended");
}

#[test]
fn a_keyframes_animation_plays_its_iterations_and_stops() {
    let mut h = host();
    let before = Instant::now();
    doc(
        &mut h,
        "<style>@keyframes go{from{background:rgb(255,0,0)}to{background:rgb(0,0,255)}}</style>\
<body style='margin:0'>\
<div id=a style='position:absolute;left:0;top:0;width:50px;height:50px;\
background:rgb(0,128,0);animation:go 4s linear 2'></div></body>",
    );
    let after = Instant::now();
    assert_eq!(
        pixel(&h, "x", 10, 10),
        RED,
        "the animation starts at its from keyframe"
    );
    assert!(h.next_frame().is_some(), "the animation wants frames");

    // Halfway through the first iteration, and a quarter into the second:
    // the same clock runs across both.
    let dt = (after - before).as_secs_f64() / 4.0;
    for (secs, p) in [(2.0, 0.5), (5.0, 0.25)] {
        h.animate(after + Duration::from_secs_f64(secs));
        render(&mut h);
        between(pixel(&h, "x", 10, 10), RED, BLUE, p, p + dt);
    }

    // Two iterations of 4s, no fill: the element is back at its style.
    h.animate(after + Duration::from_secs_f64(8.5));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 10, 10), GREEN);
    assert!(h.next_frame().is_none(), "the animation has ended");
}

/// A green box animated with `animation`, its background from red to blue.
fn animated(h: &mut Host, animation: &str) {
    doc(
        h,
        &format!(
            "<style>@keyframes go{{from{{background:rgb(255,0,0)}}to{{background:rgb(0,0,255)}}}}</style>\
<body style='margin:0'><div id=a style='{BOX}background:rgb(0,128,0);animation:{animation}'></div></body>"
        ),
    );
}

/// The frames the host is asked for over the second after the next one,
/// rendering each when it is due, and the frames that drew something.
fn frames_in_a_second(h: &mut Host) -> (usize, usize) {
    let start = h.next_frame().expect("the animation wants frames");
    let (mut asked, mut drawn) = (0, 0);
    let mut t = start;
    while t < start + Duration::from_secs(1) {
        h.animate(t);
        asked += 1;
        drawn += render(h).len();
        t = h.next_frame().expect("the animation wants frames");
    }
    (asked, drawn)
}

#[test]
fn a_steps_animation_asks_for_a_frame_at_each_step() {
    // Ten steps a second, for ten seconds.
    let mut h = host();
    animated(&mut h, "go 10s steps(100)");
    let (asked, drawn) = frames_in_a_second(&mut h);
    assert!((9..=11).contains(&asked), "{asked} frames asked for");
    assert!((9..=11).contains(&drawn), "{drawn} frames drawn");
}

#[test]
fn a_linear_animation_asks_for_every_frame() {
    let mut h = host();
    animated(&mut h, "go 120s linear");
    // A resolve advances the surface tick to at least the real clock. Put
    // the sampled second well ahead of it so rendering time cannot overtake
    // the test's synthetic deadlines and make frames appear to be skipped.
    let future = h.next_frame().expect("the animation wants frames") + Duration::from_secs(30);
    h.animate(future);
    render(&mut h);
    let (asked, drawn) = frames_in_a_second(&mut h);
    assert!((59..=61).contains(&asked), "{asked} frames asked for");
    assert!((59..=61).contains(&drawn), "{drawn} frames drawn");
}

#[test]
fn an_animation_in_its_delay_asks_for_nothing_until_it_starts() {
    let mut h = host();
    let before = Instant::now();
    animated(&mut h, "go 10s linear 2s");
    let after = Instant::now();
    let due = h.next_frame().expect("the animation will start");
    assert!(
        due >= before + Duration::from_secs(2) && due <= after + Duration::from_millis(2010),
        "the first frame is due when the delay ends, {:?} after the document",
        due - before
    );
    assert_eq!(
        pixel(&h, "x", 10, 10),
        GREEN,
        "before it starts, its own style"
    );
    h.animate(due);
    render(&mut h);
    let p = pixel(&h, "x", 10, 10);
    assert!(
        p[0] >= 250 && p[2] <= 5,
        "it starts at its from keyframe: {p:?}"
    );
    let (asked, _) = frames_in_a_second(&mut h);
    assert!((59..=61).contains(&asked), "{asked} frames asked for");
}

#[test]
fn a_paused_animation_asks_for_nothing() {
    let mut h = host();
    animated(&mut h, "go 10s linear paused");
    assert!(
        h.next_frame().is_none(),
        "a paused animation wants no frames"
    );
}

/// A surface that sat idle since its last render takes a delta that changes
/// a class, and something resolves it before the frame does (a pointer hit
/// test): the transition starts at that resolve, now, not at the idle
/// surface's old clock, and the frame shows it under way.
#[test]
fn a_class_change_after_idle_transitions_from_now() {
    let mut h = host();
    doc(
        &mut h,
        "<style>.a{position:absolute;left:0;top:0;width:50px;height:50px;background:rgb(255,0,0);transition:background-color 400ms linear}.a.b{background:rgb(0,0,255)}</style><body style='margin:0'><div id=a class=a></div></body>",
    );
    assert_eq!(pixel(&h, "x", 10, 10), RED);
    // Idle for longer than the transition lasts.
    std::thread::sleep(Duration::from_millis(500));
    h.handle(&delta_cmd(
        &[("s", "x"), ("n", "1")],
        "attr",
        Some("a"),
        Some("class"),
        "a b",
    ));
    // Something resolves the document before the frame does: the terminal
    // asks whether the surface takes the pointer.
    h.takes_pointer("x", 10.0, 10.0);
    let before = Instant::now();
    render(&mut h);
    let after = Instant::now();
    let first = pixel(&h, "x", 10, 10);
    assert!(
        h.next_frame().is_some(),
        "the transition wants frames (first frame {first:?})"
    );
    // It began at the resolve before the render, a moment ago: in its first
    // quarter, not over.
    assert!(first[0] >= 190 && first[2] <= 65, "{first:?}");
    // Halfway through its 400ms, whatever the resolve and the render took.
    h.animate(after + Duration::from_millis(200));
    render(&mut h);
    let slack = (after - before).as_secs_f64() / 0.4;
    between(pixel(&h, "x", 10, 10), RED, BLUE, 0.5, 0.55 + slack);
}

#[test]
fn forwards_fill_survives_restyle_and_is_removed_when_canceled() {
    let mut h = host();
    animated(&mut h, "go 1s linear forwards");
    let start = h.next_frame().expect("animation starts");
    h.animate(start + Duration::from_secs(2));
    render(&mut h);
    assert_eq!(
        pixel(&h, "x", 10, 10),
        BLUE,
        "finished animation fills forwards"
    );
    assert!(
        h.next_frame().is_none(),
        "a finished fill does not request frames"
    );
    h.handle(&delta_cmd(
        &[("s", "x"), ("n", "1")],
        "attr",
        Some("a"),
        Some("style"),
        &format!(
            "{BOX}background:rgb(0,128,0);animation:go 1s linear forwards;border:1px solid white"
        ),
    ));
    render(&mut h);
    assert_eq!(
        pixel(&h, "x", 10, 10),
        BLUE,
        "unrelated restyle must retain the fill"
    );
    assert!(
        h.next_frame().is_none(),
        "restyling a finished fill does not restart it"
    );
    h.handle(&delta_cmd(
        &[("s", "x"), ("n", "2")],
        "attr",
        Some("a"),
        Some("style"),
        &format!("{BOX}background:rgb(0,128,0);animation:none;border:1px solid white"),
    ));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 10, 10), GREEN, "canceling removes the fill");
    assert!(h.next_frame().is_none());
}

/// Replay input and display deadlines while a delayed animation starts.
/// The delay puts the replay ahead of the wall clock even in debug builds.
fn under_input(h: &mut Host, mut input: impl FnMut(&mut Host, u32)) -> usize {
    let start = h.next_frame().expect("the delayed animation's first frame");
    let interval = Duration::from_secs_f64(1.0 / 120.0);
    let mut drawn = 0;
    for i in 0..60 {
        let now = start + interval * i;
        h.animate(now);
        input(h, i);
        if let Some(due) = h.next_frame()
            && due < now + interval
        {
            h.animate(due.max(now));
            drawn += render(h).len();
        }
    }
    drawn
}

/// The pointer moves over a surface whose animation plays, at 120 Hz, as a
/// terminal hands the moves on: each asks whether the surface takes the
/// pointer, then is a move. The animation keeps playing, at its frames'
/// cadence, rather than waiting for the pointer to rest.
#[test]
fn an_animation_plays_on_while_the_pointer_moves() {
    let mut h = host();
    animated(&mut h, "go 2s linear 30s");
    let drawn = under_input(&mut h, |h, i| {
        let x = 100.0 + (i % 40) as f32;
        if h.takes_pointer("x", x, 100.0) {
            h.pointer("x", PointerKind::Move, x, 100.0, Mods::default());
        }
    });
    assert!(
        drawn >= 20,
        "{drawn} frames drawn in half a second of moves"
    );
    let got = pixel(&h, "x", 10, 10);
    assert!(got[2] > 30, "the animation has moved on: {got:?}");
}

/// A touchpad or touchscreen scrolls the surface at 120 Hz while an
/// animation plays on it: the animation keeps playing.
#[test]
fn an_animation_plays_on_while_the_surface_scrolls() {
    let mut h = host();
    doc(
        &mut h,
        &format!(
            "<style>@keyframes go{{from{{background:rgb(255,0,0)}}to{{background:rgb(0,0,255)}}}}</style>\
<body style='margin:0;height:4000px'><div id=a style='position:fixed;left:0;top:0;width:50px;height:50px;animation:go 2s linear 30s'></div></body>"
        ),
    );
    let drawn = under_input(&mut h, |h, i| {
        let dy = if (i / 30) % 2 == 0 { 4.0 } else { -4.0 };
        h.takes_pointer("x", 400.0, 100.0);
        h.wheel("x", 400.0, 100.0, 0.0, dy, Mods::default());
    });
    assert!(
        drawn >= 20,
        "{drawn} frames drawn in half a second of scrolling"
    );
    let got = pixel(&h, "x", 10, 10);
    assert!(got[2] > 30, "the animation has moved on: {got:?}");
}

/// A spinner plays, and the pointer comes onto a sibling whose `:hover`
/// rule restyles it, and onto the spinner's own parent, whose rule does
/// too: the spinner goes on from where it was, as in a browser, where an
/// animation starts over only when its name changes or its element goes.
#[test]
fn a_hover_elsewhere_does_not_restart_an_animation() {
    let mut h = host();
    doc(
        &mut h,
        "<style>@keyframes go{from{background:rgb(255,0,0)}to{background:rgb(0,0,255)}}\
#p{position:absolute;left:0;top:0;width:100px;height:100px}#p:hover{outline:2px solid white}\
#b{position:absolute;left:200px;top:0;width:100px;height:100px;background:#444}#b:hover{background:#888}\
#a{position:absolute;left:0;top:0;width:50px;height:50px;animation:go 4s linear}</style>\
<body style='margin:0'><div id=p><div id=a></div></div><div id=b></div></body>",
    );
    let start = h.next_frame().expect("the animation wants frames");
    h.animate(start + Duration::from_secs(2));
    render(&mut h);
    let half = pixel(&h, "x", 10, 10);
    between(half, RED, BLUE, 0.45, 0.55);
    // Onto the sibling, then off it onto the spinner's parent (a point
    // of the parent outside the spinner).
    for (x, y, secs) in [(250.0, 50.0, 2.1), (80.0, 80.0, 2.2), (500.0, 150.0, 2.3)] {
        h.pointer("x", PointerKind::Move, x, y, Mods::default());
        h.animate(start + Duration::from_secs_f64(secs));
        render(&mut h);
        let got = pixel(&h, "x", 10, 10);
        assert!(
            got[2] >= half[2],
            "after a hover change at {secs}s the spinner went back: {got:?}, was {half:?}"
        );
    }
}

/// A box whose animation moves it with `transform` leaves nothing where it
/// was: each frame repaints its old place as well as its new one, as the
/// render before the move painted it.
#[test]
fn a_box_a_transform_animation_moves_leaves_no_trail() {
    let mut h = host();
    doc(
        &mut h,
        "<style>@keyframes sp{from{transform:translateX(0)}to{transform:translateX(400px)}}\
#a{position:absolute;left:0;top:0;width:20px;height:20px;background:rgb(255,0,0);animation:sp 1s linear infinite}</style>\
<body style='margin:0'><div id=a></div></body>",
    );
    let start = h.next_frame().expect("the animation wants frames");
    for k in 1..=40u64 {
        h.animate(start + Duration::from_millis(16 * k));
        render(&mut h);
        let red: Vec<u32> = (0..800).filter(|&x| pixel(&h, "x", x, 10) == RED).collect();
        assert!(
            red.len() <= 20 && red.last().unwrap_or(&0) - red.first().unwrap_or(&0) < 20,
            "frame {k}: red from {:?} to {:?}, {} px: a trail",
            red.first(),
            red.last(),
            red.len()
        );
    }
}

/// A box a transition moves leaves nothing where a whole frame painted it.
/// The frame that starts the transition can be whole, and so can one while
/// it runs (the embedder asks for it, or a `:has()` rule's match changes):
/// the frame after it repaints the box's old place, as after any other.
#[test]
fn a_box_a_transition_moves_leaves_no_trail_after_a_whole_frame() {
    for whole in [0u64, 3] {
        let mut h = host();
        doc(
            &mut h,
            "<style>#a{position:absolute;left:calc(var(--x)*1px);top:0;width:20px;height:20px;background:rgb(255,0,0);transition:left 160ms linear}</style>\
<body style='margin:0'><div id=a style='--x:0'></div></body>",
        );
        h.handle(&delta_cmd(
            &[("s", "x"), ("n", "1")],
            "attr",
            Some("a"),
            Some("style"),
            "--x:400",
        ));
        let mut start = None;
        for k in 0..=12u64 {
            if k == whole {
                h.repaint();
            }
            if let Some(start) = start {
                h.animate(start + Duration::from_millis(16 * k));
            }
            let damage = render(&mut h).pop().map(|f| f.3);
            if k == whole {
                assert_eq!(damage, Some(Damage::Full), "frame {k} is whole");
            }
            start.get_or_insert_with(Instant::now);
            let red: Vec<u32> = (0..800).filter(|&x| pixel(&h, "x", x, 10) == RED).collect();
            assert!(
                red.len() <= 20 && red.last().unwrap_or(&0) - red.first().unwrap_or(&0) < 20,
                "whole frame {whole}, frame {k}: red from {:?} to {:?}, {} px: a trail",
                red.first(),
                red.last(),
                red.len()
            );
        }
        assert_eq!(pixel(&h, "x", 410, 10), RED, "the box arrived");
    }
}
