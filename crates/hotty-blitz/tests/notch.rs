//! A wheel's notches (SPEC §5.3): where the style of the box that scrolls
//! asks for it, `--hotty-wheel-behavior: smooth`, a notch goes to its
//! target over a short time, timed as Chromium times a wheel's. Apart from
//! `scroll-behavior`, which is the program's scrolls and the keys'
//! (smooth.rs).

mod common;

use common::{body, delta_cmd};
use hotty::Message;
use hotty::host::{Output, Splitter};
use hotty_blitz::{
    Config, Device, Effect, Host, Metrics, Mods, PointerKind, ScrollInput, ScrollPhase, ScrollUnit,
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

thread_local! {
    /// The latest time a frame of this test was drawn at.
    static DRAWN: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Now, as the host's surfaces have it: the time of the last frame, which
/// the tests draw ahead of the clock.
fn now() -> Instant {
    let real = Instant::now();
    DRAWN.get().map_or(real, |t| t.max(real))
}

/// The frame at `at`.
fn frame(h: &mut Host, at: Instant) {
    DRAWN.set(Some(DRAWN.get().map_or(at, |t| t.max(at))));
    h.animate(at);
    render(h);
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn place_at(h: &mut Host, r: &str) {
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", r),
            ("q", "2"),
        ],
        "",
    ));
}

fn place(h: &mut Host, html: &str) {
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("scroll", "3"), ("q", "2")],
        html,
    ));
    place_at(h, "10");
    render(h);
    // The surface's time is a minute ahead of the clock from here on: a
    // frame drawn at a time a test names is drawn at that time, however
    // long the machine takes over the frames before it. A test's next
    // host goes on from the time its last one came to.
    frame(h, now().max(Instant::now() + Duration::from_secs(60)));
}

fn rows(n: usize, more: &str) -> String {
    (0..n)
        .map(|i| format!("<div id=r{i} {more}>{i}</div>"))
        .collect()
}

/// A document as high as its place, 200 px, and in it a box of sixty rows
/// of 20 px that scrolls and takes the focus: `css` on the box, `style`
/// beside, `more` on each row. Its scrollbars do not show: theirs fade by
/// the clock, not by the frames' times.
fn boxed_with(h: &mut Host, css: &str, style: &str, more: &str) {
    let html = format!(
        "<style>html,body{{margin:0;height:100%}}\
         #box{{height:100%;width:150px;overflow-y:auto;background:#123;scrollbar-width:none;\
         {css}}}\
         #box div{{height:20px;background:#4a6;border-bottom:1px solid #fff;\
         box-sizing:border-box}}{style}</style><div id=box tabindex=0>{}</div>",
        rows(60, more)
    );
    place(h, &html);
}

fn boxed(h: &mut Host, css: &str) {
    boxed_with(h, css, "", "");
}

/// A document of sixty rows that scrolls at its root: `css` on the root
/// element, `style` beside.
fn page(h: &mut Host, css: &str, style: &str) {
    let html = format!(
        "<style>html{{background:#123;{css}}}body{{margin:0}}\
         div{{height:20px;width:150px;background:#4a6;border-bottom:1px solid #fff;\
         box-sizing:border-box}}{style}</style><main id=m tabindex=0>{}</main>",
        rows(60, "")
    );
    place(h, &html);
}

fn offset_at(h: &Host, scale: f32) -> f64 {
    let y = h.element_centre("x", "r0").expect("the first row").1;
    f64::from(10.0 - y / scale)
}

/// How far what holds the rows has scrolled, in CSS pixels.
fn offset(h: &Host) -> f64 {
    offset_at(h, 1.0)
}

/// The program's `reveal` of element `id`, as `how` says. Returns when.
fn reveal(h: &mut Host, id: &str, how: &str) -> Instant {
    h.handle(&delta_cmd(&[("s", "x")], "reveal", Some(id), None, how));
    now()
}

/// The offsets at each frame from `t0`, `step` ms apart, until `until` ms.
fn frames(h: &mut Host, t0: Instant, step: u64, until: u64) -> Vec<f64> {
    let mut at = Vec::new();
    let mut t = 0;
    while t < until {
        t += step;
        frame(h, t0 + ms(t));
        at.push(offset(h));
    }
    at
}

fn rises(at: &[f64]) -> bool {
    at.windows(2).all(|w| w[1] >= w[0])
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

/// A wheel's notch over the rows, down by `by` CSS pixels. Returns when.
fn notch_at(h: &mut Host, by: f32, scale: f32) -> Instant {
    let out = h.wheel("x", 15.0, 30.0, 0.0, by * scale, Mods::default());
    assert!(out.taken);
    now()
}

fn notch(h: &mut Host, by: f32) -> Instant {
    notch_at(h, by, 1.0)
}

const ASKS: &str = "--hotty-wheel-behavior:smooth";

/// A notch of up to 120 px lasts twelve frames of a sixtieth: 200 ms.
const NOTCH: u64 = 200;

#[test]
fn a_notch_goes_there_over_a_short_time_where_the_box_asks_for_it() {
    let mut h = host();
    boxed(&mut h, ASKS);
    let t0 = notch(&mut h, 100.0);
    render(&mut h);
    assert!(offset(&h) < 1.0, "not there at once: {}", offset(&h));
    let at = frames(&mut h, t0, 16, NOTCH - 8);
    assert!(rises(&at), "{at:?}");
    assert!(at[0] > 0.0 && *at.last().unwrap() < 100.0, "{at:?}");
    // Chromium's curve for a wheel eases in and out: half-way at half
    // its time.
    assert!((at[5] - 47.0).abs() < 8.0, "{at:?}");
    frame(&mut h, t0 + ms(NOTCH + 1));
    assert_eq!(offset(&h), 100.0);
    // At rest no timer runs.
    frame(&mut h, t0 + ms(3000));
    assert_eq!(offset(&h), 100.0);
    assert_eq!(h.next_frame(), None);

    // Further takes less long, as Chromium has it: 480 px, 100 ms.
    let t0 = notch(&mut h, 480.0);
    frame(&mut h, t0 + ms(50));
    assert!(offset(&h) > 100.0 && offset(&h) < 580.0, "{}", offset(&h));
    frame(&mut h, t0 + ms(101));
    assert_eq!(offset(&h), 580.0);
}

#[test]
fn the_document_asks_at_its_root_element_and_a_box_inherits_it() {
    // The document's own scroll goes by its root element's style.
    let mut h = host();
    page(&mut h, ASKS, "");
    let t0 = notch(&mut h, 100.0);
    frame(&mut h, t0 + ms(100));
    assert!(offset(&h) > 0.0 && offset(&h) < 100.0, "{}", offset(&h));
    frame(&mut h, t0 + ms(NOTCH + 1));
    assert_eq!(offset(&h), 100.0);

    // A box inherits it, as a custom property is inherited.
    let mut h = host();
    boxed_with(&mut h, "", "html{--hotty-wheel-behavior:smooth}", "");
    let t0 = notch(&mut h, 100.0);
    frame(&mut h, t0 + ms(100));
    assert!(offset(&h) > 0.0 && offset(&h) < 100.0, "{}", offset(&h));
    frame(&mut h, t0 + ms(NOTCH + 1));
    assert_eq!(offset(&h), 100.0);

    // And says otherwise for itself.
    let mut h = host();
    boxed_with(
        &mut h,
        "--hotty-wheel-behavior:auto",
        "html{--hotty-wheel-behavior:smooth}",
        "",
    );
    notch(&mut h, 100.0);
    render(&mut h);
    assert_eq!(offset(&h), 100.0);
}

#[test]
fn auto_anything_else_and_none_are_at_once() {
    for css in [
        "",
        "--hotty-wheel-behavior:auto",
        "--hotty-wheel-behavior:fast",
        "--hotty-wheel-behavior:smooth always",
        // The program's scrolls and the keys', not the wheel's.
        "scroll-behavior:smooth",
    ] {
        let mut h = host();
        boxed(&mut h, css);
        let t0 = notch(&mut h, 100.0);
        render(&mut h);
        assert_eq!(offset(&h), 100.0, "{css:?}");
        h.end_gesture();
        let after = frames(&mut h, t0, 50, 500);
        assert!(after.iter().all(|a| *a == 100.0), "{css:?}: {after:?}");
    }
}

#[test]
fn it_is_apart_from_scroll_behavior() {
    // The wheel's property never touches the program's scroll.
    let mut h = host();
    boxed(&mut h, ASKS);
    reveal(&mut h, "r10", "start");
    render(&mut h);
    assert_eq!(offset(&h), 200.0);
    // Both: each goes by its own.
    let mut h = host();
    boxed(
        &mut h,
        "--hotty-wheel-behavior:smooth;scroll-behavior:smooth",
    );
    let t0 = reveal(&mut h, "r10", "start");
    frame(&mut h, t0 + ms(50));
    assert!(offset(&h) > 0.0 && offset(&h) < 200.0, "{}", offset(&h));
    frame(&mut h, t0 + ms(1000));
    assert_eq!(offset(&h), 200.0);
    let t0 = notch(&mut h, 100.0);
    frame(&mut h, t0 + ms(100));
    assert!(offset(&h) > 200.0 && offset(&h) < 300.0, "{}", offset(&h));
    frame(&mut h, t0 + ms(NOTCH + 1));
    assert_eq!(offset(&h), 300.0);
}

#[test]
fn a_notch_on_the_way_adds_to_the_target_and_keeps_the_speed() {
    let mut h = host();
    boxed(&mut h, ASKS);
    let t0 = notch(&mut h, 100.0);
    let mut at = frames(&mut h, t0, 16, 96);
    let t1 = notch(&mut h, 100.0);
    assert_eq!(offset(&h), *at.last().unwrap(), "the notch moves nothing");
    // What is left, some 150 px, takes less than 200 ms.
    at.extend(frames(&mut h, t1, 16, 176));
    let by: Vec<f64> = at.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(by.iter().all(|d| *d > 0.0), "{by:?}");
    assert!(by[5] > by[4] * 0.5, "it went on at its speed: {by:?}");
    frame(&mut h, t1 + ms(NOTCH + 1));
    assert_eq!(offset(&h), 200.0);
    frame(&mut h, t1 + ms(3000));
    assert_eq!(offset(&h), 200.0);
    assert_eq!(h.next_frame(), None);

    // Three at once: one scroll to where the three go.
    let mut h = host();
    boxed(&mut h, ASKS);
    let t0 = notch(&mut h, 100.0);
    notch(&mut h, 100.0);
    notch(&mut h, 100.0);
    let at = frames(&mut h, t0, 16, 144);
    assert!(rises(&at) && *at.last().unwrap() < 300.0, "{at:?}");
    frame(&mut h, t0 + ms(NOTCH + 1));
    assert_eq!(offset(&h), 300.0);

    // One back on the way turns it round, and nothing jumps.
    let mut h = host();
    boxed(&mut h, ASKS);
    let t0 = notch(&mut h, 100.0);
    let there = *frames(&mut h, t0, 16, 96).last().unwrap();
    let t1 = notch(&mut h, -100.0);
    assert_eq!(offset(&h), there);
    let back = frames(&mut h, t1, 16, 192);
    assert!(
        back.windows(2).all(|w| (w[1] - w[0]).abs() < 16.0),
        "{back:?}"
    );
    frame(&mut h, t1 + ms(NOTCH + 1));
    assert_eq!(offset(&h), 0.0);
}

#[test]
fn where_it_rests_does_not_depend_on_the_frame_rate() {
    let mut rests = Vec::new();
    for step in [4, 7, 16, 33, 120] {
        let mut h = host();
        boxed(&mut h, ASKS);
        let t0 = notch(&mut h, 100.0);
        frames(&mut h, t0, step, 96);
        let t1 = notch(&mut h, 57.0);
        frames(&mut h, t1, step, 480);
        rests.push(offset(&h));
    }
    assert!(rests.iter().all(|r| *r == 157.0), "{rests:?}");
}

#[test]
fn with_snapping_it_goes_for_the_snap_position() {
    let mut h = host();
    boxed_with(
        &mut h,
        "--hotty-wheel-behavior:smooth;scroll-snap-type:y mandatory",
        "#box div{scroll-snap-align:start}",
        "",
    );
    // 50 px on comes to rest on a row.
    let t0 = notch(&mut h, 50.0);
    let at = frames(&mut h, t0, 16, NOTCH + 16);
    let rest = *at.last().unwrap();
    assert!(rises(&at) && at[1] > 0.0, "{at:?}");
    assert!(rest >= 40.0 && rest % 20.0 == 0.0, "{at:?}");
    // Nothing follows once the gesture rests: it was the snap position
    // all along.
    h.end_gesture();
    let after = frames(&mut h, t0 + ms(NOTCH + 16), 50, 1000);
    assert!(after.iter().all(|a| *a == rest), "{rest}: {after:?}");
    assert_eq!(h.next_frame(), None);

    // A second notch on the way: the snap position the two come to.
    let t0 = notch(&mut h, 50.0);
    let mut at = frames(&mut h, t0, 16, 64);
    let t1 = notch(&mut h, 50.0);
    at.extend(frames(&mut h, t1, 16, NOTCH + 16));
    let last = *at.last().unwrap();
    assert!(rises(&at), "{at:?}");
    assert!(last >= rest + 80.0 && last % 20.0 == 0.0, "{at:?}");
    h.end_gesture();
    let after = frames(&mut h, t1 + ms(NOTCH + 16), 50, 1000);
    assert!(after.iter().all(|a| *a == last), "{last}: {after:?}");
}

/// Whether the last frame's bottom row shows the box's own background:
/// the content is past its end.
fn past_the_end(h: &Host) -> bool {
    let f = h.frame("x").unwrap();
    let i = ((f.height as usize - 1) * f.width as usize + 100) * 4;
    f.rgba[i..i + 3] == [0x11, 0x22, 0x33]
}

#[test]
fn at_the_edge_it_stops_with_no_band_and_no_coast() {
    let mut h = host();
    boxed(&mut h, ASKS);
    // The box ends at 1000 px.
    reveal(&mut h, "r45", "start");
    render(&mut h);
    assert_eq!(offset(&h), 900.0);
    let t0 = notch(&mut h, 300.0);
    let mut t = 0;
    let mut at = Vec::new();
    while t < 400 {
        t += 16;
        frame(&mut h, t0 + ms(t));
        at.push(offset(&h));
        assert!(!past_the_end(&h), "{t} ms");
    }
    assert!(rises(&at), "{at:?}");
    assert_eq!(offset(&h), 1000.0);
    frame(&mut h, t0 + ms(3000));
    assert_eq!(h.next_frame(), None);
    // At the end already: a notch further does nothing.
    h.wheel("x", 15.0, 30.0, 0.0, 100.0, Mods::default());
    let t0 = now();
    h.end_gesture();
    let after = frames(&mut h, t0, 50, 500);
    assert!(after.iter().all(|a| *a == 1000.0), "{after:?}");
    assert!(!past_the_end(&h));
    assert_eq!(h.next_frame(), None);
}

#[test]
fn a_touchpad_and_a_finger_follow_the_hand_whatever_it_says() {
    for device in [Device::Touchpad, Device::Touch] {
        let mut h = host();
        boxed(&mut h, ASKS);
        let hand = |phase, dy| ScrollInput {
            device,
            x: 15.0,
            y: 30.0,
            dy,
            unit: ScrollUnit::Pixels,
            precise: true,
            phase,
            ..ScrollInput::default()
        };
        assert!(h.scroll("x", &hand(ScrollPhase::Begin, 30.0)).taken);
        render(&mut h);
        assert_eq!(offset(&h), 30.0, "{device:?}");
        h.scroll("x", &hand(ScrollPhase::Update, 12.0));
        render(&mut h);
        assert_eq!(offset(&h), 42.0, "{device:?}");
        h.scroll("x", &hand(ScrollPhase::End, 0.0));
    }
}

#[test]
fn a_press_stops_it_and_the_programs_scroll_takes_it_over_at_once() {
    // A press: where it is.
    let mut h = host();
    boxed(&mut h, ASKS);
    let t0 = notch(&mut h, 100.0);
    let there = *frames(&mut h, t0, 16, 96).last().unwrap();
    assert!(there > 0.0 && there < 100.0);
    h.pointer("x", PointerKind::Down, 15.0, 30.0, Mods::default());
    h.pointer("x", PointerKind::Up, 15.0, 30.0, Mods::default());
    let after = frames(&mut h, t0 + ms(96), 50, 1000);
    assert!(after.iter().all(|a| *a == there), "{after:?}");
    assert_eq!(h.next_frame(), None);

    // A touchpad's fingers: from where it is.
    let mut h = host();
    boxed(&mut h, ASKS);
    let t0 = notch(&mut h, 100.0);
    let there = *frames(&mut h, t0, 16, 96).last().unwrap();
    let pad = |phase, dy| ScrollInput {
        device: Device::Touchpad,
        x: 15.0,
        y: 30.0,
        dy,
        unit: ScrollUnit::Pixels,
        precise: true,
        phase,
        ..ScrollInput::default()
    };
    assert!(h.scroll("x", &pad(ScrollPhase::Begin, 5.0)).taken);
    h.scroll("x", &pad(ScrollPhase::End, 0.0));
    let after = frames(&mut h, t0 + ms(96), 50, 1000);
    assert!(after.iter().all(|a| *a == there + 5.0), "{after:?}");

    // The program's `reveal`: there at once, and the notch's scroll is
    // over.
    let mut h = host();
    boxed(&mut h, ASKS);
    let t0 = notch(&mut h, 100.0);
    frames(&mut h, t0, 16, 96);
    reveal(&mut h, "r30", "start");
    render(&mut h);
    assert_eq!(offset(&h), 600.0);
    let after = frames(&mut h, t0 + ms(96), 50, 1000);
    assert!(after.iter().all(|a| *a == 600.0), "{after:?}");
}

#[test]
fn a_view_tells_of_it_on_the_way_and_last_at_its_rest() {
    let mut h = host();
    boxed_with(&mut h, ASKS, "", "data-on=view");
    h.take_events();
    let t0 = notch(&mut h, 100.0);
    notch(&mut h, 100.0);
    notch(&mut h, 100.0);
    let mut heard = Vec::new();
    let mut t = 0;
    while t < 208 {
        t += 16;
        frame(&mut h, t0 + ms(t));
        let views: Vec<_> = events(&h.take_events())
            .into_iter()
            .filter(|(e, _)| e == "view")
            .collect();
        assert!(views.len() <= 1, "one a frame at most");
        heard.extend(views.into_iter().map(|(_, detail)| detail));
    }
    // While it moves, a `view` comes as a row enters or leaves (SPEC
    // §9.5), and the last tells where everything rests: row 15 at the top.
    assert_eq!(offset(&h), 300.0);
    assert!(heard.len() > 3, "{}", heard.len());
    let last = heard.last().unwrap();
    assert_eq!(last["in"]["r15"]["r"], 0, "{last}");
    assert!(last["in"].get("r14").is_none() && last["in"].get("r25").is_none());
    h.end_gesture();
    frame(&mut h, t0 + ms(3000));
    let more = events(&h.take_events());
    assert!(
        more.iter().all(|(e, _)| e != "view"),
        "nothing more at rest"
    );
}

#[test]
fn a_delta_that_changes_it_counts_from_the_next_notch() {
    let mut h = host();
    boxed_with(&mut h, "", ".calm{--hotty-wheel-behavior:smooth}", "");
    notch(&mut h, 100.0);
    render(&mut h);
    assert_eq!(offset(&h), 100.0);
    h.end_gesture();
    h.handle(&delta_cmd(
        &[("s", "x")],
        "attr",
        Some("box"),
        Some("class"),
        "calm",
    ));
    let t0 = notch(&mut h, 100.0);
    frame(&mut h, t0 + ms(100));
    let there = offset(&h);
    assert!(there > 100.0 && there < 200.0, "{there}");
    // No longer asked for, on the way: the next notch is at once, from
    // where it is.
    h.handle(&delta_cmd(
        &[("s", "x")],
        "unattr",
        Some("box"),
        Some("class"),
        "",
    ));
    notch(&mut h, 100.0);
    render(&mut h);
    assert_eq!(offset(&h), there + 100.0);
    h.end_gesture();
    let after = frames(&mut h, t0 + ms(100), 50, 1000);
    assert!(after.iter().all(|a| *a == there + 100.0), "{after:?}");
}

#[test]
fn a_notchs_scroll_paints_in_part_what_a_full_paint_draws() {
    for scale in [1.0, 1.5, 2.0] {
        for root in [true, false] {
            let mut h = host_at(scale);
            if root {
                page(&mut h, ASKS, "");
            } else {
                boxed(&mut h, ASKS);
            }
            let t0 = notch_at(&mut h, 100.0, scale);
            for t in [16, 33, 50, 100, 150, NOTCH + 1] {
                frame(&mut h, t0 + ms(t));
                let at = offset_at(&h, scale);
                assert_eq!(
                    differs_from_a_full_paint(&mut h),
                    SAME,
                    "scale {scale}, root {root}, {t} ms, at {at}"
                );
            }
            assert_eq!(offset_at(&h, scale), 100.0);
        }
    }
}

/// A second surface, `y`, whose document scrolls at its root.
fn beside(h: &mut Host) {
    let rows: String = (0..60).map(|i| format!("<p>{i}</p>")).collect();
    let html = format!("<style>body{{margin:0}}p{{margin:0;height:20px}}</style>{rows}");
    h.handle(&cmd(
        &[("a", "doc"), ("s", "y"), ("scroll", "3"), ("q", "2")],
        &html,
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "y"),
            ("c", "20"),
            ("r", "10"),
            ("q", "2"),
        ],
        "",
    ));
    render(h);
}

#[test]
fn input_in_another_surface_leaves_a_notchs_scroll_to_reach_its_target() {
    let inputs: [(&str, fn(&mut Host)); 3] = [
        ("a press", |h| {
            h.pointer("y", PointerKind::Down, 15.0, 30.0, Mods::default());
            h.pointer("y", PointerKind::Up, 15.0, 30.0, Mods::default());
        }),
        ("a touchpad's scroll", |h| {
            let pad = |phase, dy| ScrollInput {
                device: Device::Touchpad,
                x: 15.0,
                y: 30.0,
                dy,
                unit: ScrollUnit::Pixels,
                precise: true,
                phase,
                ..ScrollInput::default()
            };
            assert!(h.scroll("y", &pad(ScrollPhase::Begin, 5.0)).taken);
            h.scroll("y", &pad(ScrollPhase::End, 0.0));
        }),
        ("a wheel's notch", |h| {
            assert!(h.wheel("y", 15.0, 30.0, 0.0, 40.0, Mods::default()).taken);
        }),
    ];
    for (what, input) in inputs {
        let mut h = host();
        boxed(&mut h, ASKS);
        beside(&mut h);
        let t0 = notch(&mut h, 100.0);
        let there = *frames(&mut h, t0, 16, 96).last().unwrap();
        assert!(there > 0.0 && there < 100.0, "{what}");
        input(&mut h);
        let after = frames(&mut h, t0 + ms(96), 50, 1000);
        assert_eq!(*after.last().unwrap(), 100.0, "{what}: {after:?}");

        // The program's smooth scroll goes on past a notch beside it too.
        let mut h = host();
        boxed(&mut h, "scroll-behavior:smooth");
        beside(&mut h);
        let t0 = reveal(&mut h, "r50", "start");
        frames(&mut h, t0, 16, 96);
        input(&mut h);
        let after = frames(&mut h, t0 + ms(96), 50, 1000);
        assert_eq!(
            *after.last().unwrap(),
            1000.0,
            "{what}, a reveal: {after:?}"
        );
    }
}
