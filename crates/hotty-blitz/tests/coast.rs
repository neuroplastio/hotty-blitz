//! A coast (SPEC §5.3): a touchpad's scroll or a finger's pan that ends
//! with a speed carries what it scrolled on, slowing. Where it rests, what
//! ends it, and what it paints.

mod common;

use common::{body, delta_cmd};
use hotty::Message;
use hotty::host::{Output, Splitter};
use hotty_blitz::{
    Config, Device, Effect, Host, Key, KeyName, Metrics, Mods, PointerKind, ScrollInput,
    ScrollPhase, ScrollUnit, TouchPhase,
};
use std::time::{Duration, Instant};

fn host_at(scale: f32) -> Host {
    let mut h = Host::new(Config {
        metrics: Metrics {
            cell_w: (10.0 * scale) as u32,
            cell_h: (20.0 * scale) as u32,
            scale,
        },
        ..Config::default()
    });
    // As on a platform that sends no momentum of its own.
    h.set_coasts(true);
    h
}

fn host() -> Host {
    host_at(1.0)
}

fn cmd(pairs: &[(&str, &str)], payload: &str) -> Message {
    Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
}

fn events(effects: &[Effect]) -> Vec<(String, serde_json::Value)> {
    let mut out = Vec::new();
    let mut s = Splitter::with_max(hotty_blitz::MAX_COMMAND_BYTES);
    for e in effects {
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

fn render(h: &mut Host) {
    h.render_dirty(&mut |_, _, _| {});
}

fn place(h: &mut Host, html: &str, c: &str, r: &str) {
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("scroll", "3"), ("q", "2")],
        html,
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", c), ("r", r), ("q", "2")],
        "",
    ));
    render(h);
    // The surface's time is a minute ahead of the clock from here on: a
    // frame drawn at a time a test names is drawn at that time, however
    // long the machine takes over the frames before it. A test's next
    // host goes on from the time its last one came to.
    frame(h, now().max(Instant::now() + Duration::from_secs(60)));
}

fn rows(n: usize) -> String {
    (0..n).map(|i| format!("<div id=r{i}>{i}</div>")).collect()
}

/// A document of sixty rows of 20 px that scrolls at its root, in a
/// placement ten rows high.
fn page(h: &mut Host) {
    let html = format!(
        "<style>body{{margin:0}}div{{height:20px;width:120px;background:#4a6;\
         border-bottom:1px solid #fff;box-sizing:border-box}}</style>\
         <main id=m tabindex=0>{}</main>",
        rows(60)
    );
    place(h, &html, "20", "10");
}

/// A document as high as its place, and in it a box of sixty rows that
/// scrolls: `css` on the box, `row` on its rows.
fn boxed(h: &mut Host, css: &str, row: &str) {
    let html = format!(
        "<style>html,body{{margin:0;height:100%}}\
         #box{{height:100%;width:150px;overflow-y:auto;background:#123;{css}}}\
         #box div{{height:20px;background:#4a6;border-bottom:1px solid #fff;\
         box-sizing:border-box;{row}}}</style><div id=box>{}</div>",
        rows(60)
    );
    place(h, &html, "20", "10");
}

/// How far what holds the rows has scrolled, in CSS pixels.
fn offset(h: &Host) -> f64 {
    offset_at(h, 1.0)
}

fn offset_at(h: &Host, scale: f32) -> f64 {
    let y = h.element_centre("x", "r0").expect("the first row").1;
    f64::from(10.0 - y / scale)
}

fn pad(phase: ScrollPhase, dy: f64, speed: f32) -> ScrollInput {
    ScrollInput {
        device: Device::Touchpad,
        x: 15.0,
        y: 30.0,
        dy,
        unit: ScrollUnit::Pixels,
        precise: true,
        phase,
        velocity: (0.0, speed),
        ..ScrollInput::default()
    }
}

/// A touchpad's scroll down by 30 px whose fingers lift at `speed` CSS px
/// a second. Returns when they lifted.
fn swipe(h: &mut Host, speed: f32) -> Instant {
    assert!(h.scroll("x", &pad(ScrollPhase::Begin, 10.0, 0.0)).taken);
    for _ in 0..2 {
        assert!(h.scroll("x", &pad(ScrollPhase::Update, 10.0, 0.0)).taken);
    }
    h.scroll("x", &pad(ScrollPhase::End, 0.0, speed));
    now()
}

thread_local! {
    /// The latest time a frame of this test was drawn at.
    static DRAWN: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Now, as the host's surfaces have it: the clock's, or the time of the
/// last frame where a test drew one ahead of the clock.
fn now() -> Instant {
    let real = Instant::now();
    DRAWN.get().map_or(real, |t| t.max(real))
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// The frame at `at`.
fn frame(h: &mut Host, at: Instant) {
    DRAWN.set(Some(DRAWN.get().map_or(at, |t| t.max(at))));
    h.animate(at);
    render(h);
}

/// How far a coast from `speed` CSS px per ms goes, and for how long (ms):
/// the curve's, 0.996 of the speed kept each millisecond less 0.172.
fn coast(speed: f64) -> (f64, f64) {
    let k = -(0.996f64).ln();
    let t = ((speed + 0.172) / 0.172).ln() / k;
    (speed / k - 0.172 * t, t)
}

/// The pixels where the last frame and a full paint of the same state
/// differ: how many, and the rectangle they lie in (x0, y0, x1, y1).
fn differs_from_a_full_paint(h: &mut Host) -> (usize, [usize; 4]) {
    let f = h.frame("x").unwrap();
    let (w, before) = (f.width as usize, f.rgba.clone());
    h.repaint();
    render(h);
    let after = &h.frame("x").unwrap().rgba;
    let mut n = 0;
    let mut r = [usize::MAX, usize::MAX, 0, 0];
    for (i, (p, q)) in before.chunks(4).zip(after.chunks(4)).enumerate() {
        if p.iter().zip(q.iter()).any(|(a, b)| a.abs_diff(*b) > 1) {
            n += 1;
            let (x, y) = (i % w, i / w);
            r = [r[0].min(x), r[1].min(y), r[2].max(x), r[3].max(y)];
        }
    }
    (n, if n == 0 { [0; 4] } else { r })
}

const SAME: (usize, [usize; 4]) = (0, [0; 4]);

#[test]
fn a_scroll_that_ends_with_a_speed_coasts_on_slowing_and_rests() {
    let mut h = host();
    page(&mut h);
    let t0 = swipe(&mut h, 1000.0);
    let (len, all) = coast(1.0);
    let mut at = vec![30.0];
    let mut t = 0;
    while (t as f64) < all + 40.0 {
        // A terminal sets its timer to this, and renders when it fires.
        if (t as f64) < all {
            assert!(
                h.next_frame().is_some(),
                "a frame is due at {t} of {all} ms"
            );
        }
        t += 16;
        frame(&mut h, t0 + ms(t));
        at.push(offset(&h));
    }
    let by: Vec<f64> = at.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(by[0] > 10.0, "it goes on at the fingers' speed: {by:?}");
    assert!(
        by.windows(2).all(|w| w[1] <= w[0] + 0.01),
        "slowing: {by:?}"
    );
    assert!((at.last().unwrap() - (30.0 + len)).abs() < 0.01, "{at:?}");
    // At rest it stays, and once its scrollbar has faded no timer runs.
    frame(&mut h, t0 + ms(5000));
    assert!((offset(&h) - (30.0 + len)).abs() < 0.01);
    assert_eq!(h.next_frame(), None);
}

#[test]
fn where_a_coast_rests_does_not_depend_on_the_frame_rate() {
    let rest = |step: u64| {
        let mut h = host();
        page(&mut h);
        let t0 = swipe(&mut h, 2200.0);
        let mut t = 0;
        while t < 1500 {
            t += step;
            frame(&mut h, t0 + ms(t));
        }
        offset(&h)
    };
    let (len, _) = coast(2.2);
    for step in [4, 16, 33, 250] {
        assert!(
            (rest(step) - (30.0 + len)).abs() < 0.01,
            "frames of {step} ms"
        );
    }
}

#[test]
fn a_coast_is_the_boxs_and_stops_at_its_edge() {
    let mut h = host();
    boxed(&mut h, "", "");
    // Fast enough to reach the end: 1200 px of rows in a box of 200.
    let t0 = swipe(&mut h, 12000.0);
    for t in 1..=120 {
        frame(&mut h, t0 + ms(t * 16));
    }
    assert_eq!(offset(&h), 1000.0);
    frame(&mut h, t0 + ms(6000));
    assert_eq!(offset(&h), 1000.0);
    assert_eq!(h.next_frame(), None, "no timer once it rests");
}

#[test]
fn a_coast_paints_in_part_what_a_full_paint_draws() {
    for scale in [1.0, 1.5, 2.0] {
        for root in [true, false] {
            let mut h = host_at(scale);
            if root {
                page(&mut h);
            } else {
                boxed(&mut h, "", "");
            }
            let t0 = swipe(&mut h, 900.0);
            for t in [16, 33, 50, 120, 300] {
                frame(&mut h, t0 + ms(t));
                let at = offset_at(&h, scale);
                assert!(at > 30.0, "it moved");
                assert_eq!(
                    differs_from_a_full_paint(&mut h),
                    SAME,
                    "scale {scale}, root {root}, {t} ms, at {at}"
                );
            }
        }
    }
}

/// Mid-coast: scrolled with a speed, and two frames on.
fn coasting(h: &mut Host) -> Instant {
    let t0 = swipe(h, 1500.0);
    frame(h, t0 + ms(16));
    frame(h, t0 + ms(32));
    assert!(offset(h) > 60.0);
    t0
}

/// Nothing moves any more, long after `t0`.
fn stays(h: &mut Host, t0: Instant, what: &str) {
    render(h);
    let at = offset(h);
    for t in [200, 400, 3000] {
        frame(h, t0 + ms(t));
        assert_eq!(offset(h), at, "{what}: it stopped where it was");
    }
}

#[test]
fn a_press_a_touch_and_the_next_scroll_end_a_coast_where_it_is() {
    let mut h = host();
    page(&mut h);
    let t0 = coasting(&mut h);
    h.pointer("x", PointerKind::Down, 15.0, 30.0, Mods::default());
    h.pointer("x", PointerKind::Up, 15.0, 30.0, Mods::default());
    stays(&mut h, t0, "a press");

    let t0 = coasting(&mut h);
    h.touch("x", TouchPhase::Down, 15.0, 30.0, Mods::default());
    h.touch("x", TouchPhase::Up, 15.0, 30.0, Mods::default());
    stays(&mut h, t0, "a touch");

    // The fingers laid on the touchpad again: its scroll begins, by nothing.
    let t0 = coasting(&mut h);
    h.scroll("x", &pad(ScrollPhase::Begin, 0.0, 0.0));
    stays(&mut h, t0, "the fingers on the touchpad");
    h.scroll("x", &pad(ScrollPhase::End, 0.0, 0.0));

    // The same from a terminal that hears of the fingers alone, as a
    // touchpad's hold (GTK): a scroll that moves nothing, in no phase.
    let t0 = coasting(&mut h);
    h.scroll("x", &pad(ScrollPhase::None, 0.0, 0.0));
    stays(&mut h, t0, "a hold on the touchpad");

    // A wheel's notch stops it, and scrolls from there.
    let t0 = coasting(&mut h);
    let before = offset(&h);
    assert!(h.wheel("x", 15.0, 30.0, 0.0, 20.0, Mods::default()).taken);
    h.end_gesture();
    render(&mut h);
    assert_eq!(offset(&h), before + 20.0);
    stays(&mut h, t0, "a notch");
}

#[test]
fn a_key_that_scrolls_and_the_programs_scroll_end_a_coast_at_once() {
    let mut h = host();
    page(&mut h);
    h.handle(&cmd(
        &[("a", "focus"), ("s", "x"), ("t", "m"), ("q", "2")],
        "",
    ));
    let t0 = coasting(&mut h);
    let before = offset(&h);
    let down = Key {
        name: KeyName::PageDown,
        names: Vec::new(),
        mods: Mods::default(),
    };
    assert!(h.key("x", &down).consumed);
    render(&mut h);
    assert!(offset(&h) > before + 100.0, "the key's own step");
    stays(&mut h, t0, "a key");

    let t0 = coasting(&mut h);
    h.handle(&delta_cmd(
        &[("s", "x")],
        "reveal",
        Some("r50"),
        None,
        "start",
    ));
    render(&mut h);
    assert_eq!(offset(&h), 1000.0);
    stays(&mut h, t0, "reveal");

    h.handle(&delta_cmd(
        &[("s", "x")],
        "reveal",
        Some("r0"),
        None,
        "start",
    ));
    render(&mut h);
    let t0 = coasting(&mut h);
    let before = offset(&h);
    h.handle(&delta_cmd(
        &[("s", "x")],
        "scroll",
        None,
        None,
        "scroll-down",
    ));
    render(&mut h);
    assert!(offset(&h) > before);
    stays(&mut h, t0, "the scroll op");
}

#[test]
fn another_size_a_hide_and_a_new_document_end_a_coast() {
    let mut h = host();
    page(&mut h);
    let t0 = coasting(&mut h);
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", "8"),
            ("q", "2"),
        ],
        "",
    ));
    stays(&mut h, t0, "another size");

    let t0 = coasting(&mut h);
    h.handle(&cmd(&[("a", "hide"), ("s", "x"), ("q", "2")], ""));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", "8"),
            ("q", "2"),
        ],
        "",
    ));
    stays(&mut h, t0, "a hide");

    let t0 = coasting(&mut h);
    page(&mut h);
    assert_eq!(offset(&h), 0.0, "a new document starts at the top");
    stays(&mut h, t0, "a new document");
}

#[test]
fn a_coast_ends_on_the_snap_position_it_would_have_come_to() {
    let mut h = host();
    boxed(
        &mut h,
        "scroll-snap-type:y mandatory",
        "scroll-snap-align:start",
    );
    let t0 = swipe(&mut h, 1000.0);
    let (len, all) = coast(1.0);
    let mut at = vec![offset(&h)];
    let mut t = 0;
    while (t as f64) < all + 40.0 {
        t += 16;
        frame(&mut h, t0 + ms(t));
        at.push(offset(&h));
    }
    // It would have rested at 30 + 167: the row past it, or the one before.
    let rest = *at.last().unwrap();
    assert_eq!(rest % 20.0, 0.0, "on a row: {at:?}");
    assert!((rest - (30.0 + len)).abs() <= 20.0, "{rest}");
    // One motion: never back, and no step larger than its first.
    let by: Vec<f64> = at.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(by.iter().all(|d| *d >= 0.0), "{by:?}");
    assert!(by.iter().all(|d| *d <= by[0] + 0.01), "{by:?}");
    frame(&mut h, t0 + ms(4000));
    assert_eq!(offset(&h), rest);
}

#[test]
fn a_coast_stopped_where_the_box_snaps_comes_to_rest_on_a_row() {
    let mut h = host();
    boxed(
        &mut h,
        "scroll-snap-type:y mandatory",
        "scroll-snap-align:start",
    );
    let t0 = swipe(&mut h, 2500.0);
    frame(&mut h, t0 + ms(16));
    frame(&mut h, t0 + ms(50));
    h.pointer("x", PointerKind::Down, 15.0, 30.0, Mods::default());
    h.pointer("x", PointerKind::Up, 15.0, 30.0, Mods::default());
    render(&mut h);
    assert_eq!(offset(&h) % 20.0, 0.0);
    stays(&mut h, t0, "a press");
}

#[test]
fn a_wheels_notches_and_fingers_that_rested_do_not_coast() {
    let mut h = host();
    page(&mut h);
    let t0 = now();
    assert!(h.wheel("x", 15.0, 30.0, 0.0, 40.0, Mods::default()).taken);
    h.end_gesture();
    stays(&mut h, t0, "a notch");
    assert_eq!(offset(&h), 40.0);
    // A touchpad whose fingers rested before they lifted: no speed.
    let t0 = swipe(&mut h, 0.0);
    stays(&mut h, t0, "fingers that rested");
    assert_eq!(offset(&h), 70.0);
    // And one too slow to fling.
    let t0 = swipe(&mut h, 30.0);
    stays(&mut h, t0, "a slow lift");
}

#[test]
fn where_the_platform_sends_momentum_nothing_coasts() {
    let mut h = host();
    h.set_coasts(false);
    page(&mut h);
    let t0 = swipe(&mut h, 1500.0);
    stays(&mut h, t0, "a platform with momentum");
    assert_eq!(offset(&h), 30.0);
}

#[test]
fn an_element_that_takes_the_wheel_gets_no_coast() {
    let mut h = host();
    let html = format!(
        "<style>body{{margin:0}}div{{height:20px}}</style>\
         <section id=w data-on=wheel>{}</section>",
        rows(60)
    );
    place(&mut h, &html, "20", "10");
    let t0 = swipe(&mut h, 1500.0);
    stays(&mut h, t0, "an element's wheel");
    assert_eq!(offset(&h), 0.0, "the wheel is the element's (SPEC §9.9)");
}

fn finger(phase: ScrollPhase, dy: f64) -> ScrollInput {
    ScrollInput {
        device: Device::Touch,
        x: 15.0,
        y: 100.0,
        dy,
        unit: ScrollUnit::Pixels,
        precise: true,
        phase,
        ..ScrollInput::default()
    }
}

/// A finger pans down by 12 px every 8 ms, six times.
fn pan(h: &mut Host) {
    assert!(h.scroll("x", &finger(ScrollPhase::Begin, 12.0)).taken);
    for _ in 0..5 {
        std::thread::sleep(ms(8));
        assert!(h.scroll("x", &finger(ScrollPhase::Update, 12.0)).taken);
    }
}

#[test]
fn a_fingers_pan_coasts_with_the_speed_it_lifts_with() {
    let mut h = host();
    page(&mut h);
    pan(&mut h);
    // The terminal ends a finger's pan over no surface, with no speed.
    h.scroll("", &finger(ScrollPhase::End, 0.0));
    let t0 = now();
    frame(&mut h, t0 + ms(3000));
    // About 1.5 px a ms as it lifted, however the machine kept the time:
    // well past where the finger left it.
    assert!(offset(&h) > 72.0 + coast(0.3).0, "{}", offset(&h));
    assert!(offset(&h) < 72.0 + coast(3.0).0, "{}", offset(&h));
}

#[test]
fn a_finger_that_rested_before_it_lifted_flings_nothing() {
    let mut h = host();
    page(&mut h);
    pan(&mut h);
    std::thread::sleep(ms(130));
    h.scroll("", &finger(ScrollPhase::End, 0.0));
    let t0 = now();
    stays(&mut h, t0, "a finger that rested");
    assert_eq!(offset(&h), 72.0);
}

#[test]
fn a_fingers_pan_keeps_to_its_box_at_the_boxs_edge() {
    let mut h = host();
    // A box of five rows in a page that scrolls too.
    let html = format!(
        "<style>body{{margin:0}}#box{{height:60px;overflow-y:auto}}\
         div{{height:20px}}</style><div id=box>{}</div>{}",
        (0..5)
            .map(|i| format!("<div id=b{i}>{i}</div>"))
            .collect::<String>(),
        rows(60)
    );
    place(&mut h, &html, "20", "10");
    let at = ScrollInput {
        y: 30.0,
        ..finger(ScrollPhase::Begin, 30.0)
    };
    assert!(h.scroll("x", &at).taken);
    // Past the box's end, 40 px on: the page stays, as under a touchpad.
    for _ in 0..3 {
        let on = ScrollInput {
            phase: ScrollPhase::Update,
            ..at
        };
        assert!(h.scroll("x", &on).taken);
    }
    h.scroll("", &finger(ScrollPhase::End, 0.0));
    render(&mut h);
    assert_eq!(h.element_centre("x", "b0").unwrap().1, 10.0 - 40.0);
    assert_eq!(
        offset(&h),
        -60.0,
        "the page did not move: r0 is under the box"
    );
    // The next pan begins at the box's edge, and goes outward.
    assert!(h.scroll("x", &at).taken);
    h.scroll("", &finger(ScrollPhase::End, 0.0));
    render(&mut h);
    assert_eq!(offset(&h), -30.0);
}

#[test]
fn a_view_waits_for_the_coasts_rest() {
    let mut h = host();
    let html = format!(
        "<style>body{{margin:0}}div{{height:20px;width:40px}}</style>{}",
        (0..60)
            .map(|i| format!("<div id=r{i} data-on=view>{i}</div>"))
            .collect::<String>()
    );
    place(&mut h, &html, "20", "10");
    h.take_events();
    let views = |h: &mut Host| {
        events(&h.take_events())
            .into_iter()
            .filter(|(e, _)| e == "view")
            .count()
    };
    let t0 = swipe(&mut h, 2000.0);
    let (len, all) = coast(2.0);
    let mut heard = Vec::new();
    let mut t = 0;
    while (t as f64) < all + 40.0 {
        t += 16;
        frame(&mut h, t0 + ms(t));
        for (e, detail) in events(&h.take_events()) {
            if e == "view" {
                heard.push(detail);
            }
        }
    }
    // While it moves, a `view` comes as a row enters or leaves (SPEC
    // §9.5), one a frame at most, and the last tells where everything
    // rests: 30 + 390 px on, row 21 at the top.
    assert!((len - 390.2).abs() < 0.1, "{len}");
    assert!(heard.len() > 3 && heard.len() <= 21, "{}", heard.len());
    let last = heard.last().unwrap();
    assert_eq!(last["in"]["r21"]["r"], 0, "{last}");
    assert!(last["in"].get("r20").is_none() && last["in"].get("r31").is_none());
    frame(&mut h, t0 + ms(4000));
    assert_eq!(views(&mut h), 0, "nothing more at rest");
}

/// A box of sixty rows that scrolls, a box of its own at its head (`in`,
/// 100 px high, twenty rows) and one beside it (`side`), which has the
/// focus.
fn nested(h: &mut Host) {
    let inner: String = (0..20).map(|i| format!("<div id=i{i}>{i}</div>")).collect();
    let side: String = (0..30).map(|i| format!("<p id=s{i}>{i}</p>")).collect();
    let html = format!(
        "<style>html,body{{margin:0;height:100%}}\
         #box{{height:100%;width:150px;overflow-y:auto;background:#123}}\
         #box div{{height:20px;background:#4a6;border-bottom:1px solid #fff;\
         box-sizing:border-box}}\
         #in{{display:block;height:100px;overflow-y:auto}}\
         #side{{position:absolute;left:150px;top:0;width:50px;height:100%;overflow-y:auto}}\
         #side p{{margin:0;height:20px}}</style>\
         <div id=box><section id=in>{inner}</section>{}</div>\
         <nav id=side tabindex=0>{side}</nav>",
        rows(60)
    );
    place(h, &html, "20", "10");
    h.handle(&cmd(
        &[("a", "focus"), ("s", "x"), ("t", "side"), ("q", "2")],
        "",
    ));
    render(h);
}

/// Where the top of element `id` is, in CSS pixels of the surface.
fn top(h: &Host, id: &str) -> f64 {
    f64::from(h.element_centre("x", id).expect("the element").1) - 10.0
}

/// The box of `nested` coasts from a swipe over its rows, and a frame
/// later `then` happens. Returns the host, how far the box had scrolled
/// then, and where it came to rest.
fn rest_after(then: &dyn Fn(&mut Host)) -> (Host, f64, f64) {
    let mut h = host();
    nested(&mut h);
    let over = |phase, dy, speed| ScrollInput {
        y: 150.0,
        ..pad(phase, dy, speed)
    };
    assert!(h.scroll("x", &over(ScrollPhase::Begin, 10.0, 0.0)).taken);
    h.scroll("x", &over(ScrollPhase::Update, 10.0, 0.0));
    h.scroll("x", &over(ScrollPhase::End, 0.0, 1500.0));
    let t0 = now();
    frame(&mut h, t0 + ms(16));
    let there = 100.0 - top(&h, "r0");
    assert!(there > 20.0 && there < 80.0, "{there}");
    then(&mut h);
    render(&mut h);
    for t in [32, 100, 300, 3000] {
        frame(&mut h, t0 + ms(t));
    }
    let rest = 100.0 - top(&h, "r0");
    (h, there, rest)
}

#[test]
fn the_programs_scroll_ends_a_coast_only_where_it_moves_that_scroller() {
    let (_, there, alone) = rest_after(&|_| {});
    assert!(alone > there + 100.0, "it coasts: {there} to {alone}");
    let reveal = |id: &'static str, how: &'static str| {
        move |h: &mut Host| {
            h.handle(&delta_cmd(&[("s", "x")], "reveal", Some(id), None, how));
        }
    };
    // An element in view already: nothing moves, and the coast goes on.
    let (_, _, rest) = rest_after(&reveal("r3", ""));
    assert!((rest - alone).abs() < 0.01, "in view: {rest}, not {alone}");
    // One the box inside brings into view by itself.
    let (h, _, rest) = rest_after(&reveal("i10", ""));
    assert!(top(&h, "i0") < top(&h, "in") - 100.0, "the inner box moved");
    assert!((rest - alone).abs() < 0.01, "inside: {rest}, not {alone}");
    // One in the box beside.
    let (h, _, rest) = rest_after(&reveal("s20", "start"));
    assert_eq!(top(&h, "s20"), 0.0, "the box beside moved");
    assert!((rest - alone).abs() < 0.01, "beside: {rest}, not {alone}");
    // The `scroll` op for the box beside.
    let (h, _, rest) = rest_after(&|h| {
        h.handle(&delta_cmd(
            &[("s", "x")],
            "scroll",
            Some("side"),
            None,
            "scroll-down",
        ));
    });
    assert!(top(&h, "s0") < 0.0, "the box beside moved");
    assert!((rest - alone).abs() < 0.01, "the op: {rest}, not {alone}");
    // Where the program moves the coasting box, the coast is over.
    let (_, _, rest) = rest_after(&reveal("r50", "start"));
    assert_eq!(rest, 1100.0);
    // A key is the user's: its step ends every coast, where it is.
    let (h, there, rest) = rest_after(&|h| {
        let down = Key {
            name: KeyName::PageDown,
            names: Vec::new(),
            mods: Mods::default(),
        };
        assert!(h.key("x", &down).consumed);
    });
    assert!(
        top(&h, "s0") < 0.0,
        "the key scrolled the box with the focus"
    );
    assert_eq!(rest, there, "a key");
}
