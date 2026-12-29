//! A smooth scroll (SPEC §5.3, CSS `scroll-behavior`): where the style of
//! the box that scrolls says `smooth`, the program's `reveal` and `scroll`,
//! the focus brought into view and a key that scrolls go to their target
//! over a short time, timed as Chromium times them.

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

fn focus(h: &mut Host, id: &str) {
    h.handle(&cmd(
        &[("a", "focus"), ("s", "x"), ("t", id), ("q", "2")],
        "",
    ));
}

/// A key pressed, with the focus where it is. Returns when.
fn key(h: &mut Host, name: KeyName) -> Instant {
    let k = Key {
        name,
        names: Vec::new(),
        mods: Mods::default(),
    };
    assert!(h.key("x", &k).consumed);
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

/// The program's scroll by 1000 px lasts the square root of that in
/// frames of a sixtieth: 527 ms.
const FAR: u64 = 527;

#[test]
fn a_reveal_goes_there_over_a_short_time_where_the_boxs_style_says_smooth() {
    let mut h = host();
    boxed(&mut h, "scroll-behavior:smooth");
    let t0 = reveal(&mut h, "r50", "start");
    render(&mut h);
    assert!(offset(&h) < 1.0, "not there at once: {}", offset(&h));
    let at = frames(&mut h, t0, 16, FAR - 15);
    assert!(rises(&at), "{at:?}");
    assert!(at[0] > 0.0 && *at.last().unwrap() < 1000.0, "{at:?}");
    // Chromium's curve for the program's scroll is most of the way at half
    // its time.
    let half = at[(FAR / 32) as usize];
    assert!((half - 861.0).abs() < 40.0, "{half}");
    frame(&mut h, t0 + ms(FAR + 1));
    assert_eq!(offset(&h), 1000.0);
    // At rest no timer runs.
    frame(&mut h, t0 + ms(3000));
    assert_eq!(offset(&h), 1000.0);
    assert_eq!(h.next_frame(), None);

    // `auto`, and no word of it: at once, as ever.
    for css in ["", "scroll-behavior:auto"] {
        let mut h = host();
        boxed(&mut h, css);
        reveal(&mut h, "r50", "start");
        render(&mut h);
        assert_eq!(offset(&h), 1000.0, "{css:?}");
    }
}

#[test]
fn the_document_scrolls_smoothly_by_its_root_elements_style() {
    let mut h = host();
    page(&mut h, "scroll-behavior:smooth", "");
    let t0 = reveal(&mut h, "r50", "start");
    let at = frames(&mut h, t0, 16, FAR - 15);
    assert!(rises(&at) && at[3] > 0.0 && at[3] < 1000.0, "{at:?}");
    frame(&mut h, t0 + ms(FAR + 1));
    assert_eq!(offset(&h), 1000.0);
    // The body's does not count for the viewport (CSSOM View).
    let mut h = host();
    page(&mut h, "", "body{scroll-behavior:smooth}");
    reveal(&mut h, "r50", "start");
    render(&mut h);
    assert_eq!(offset(&h), 1000.0);
}

#[test]
fn where_it_rests_does_not_depend_on_the_frame_rate() {
    for step in [7, 16, 40, 300] {
        let mut h = host();
        boxed(&mut h, "scroll-behavior:smooth");
        let t0 = reveal(&mut h, "r33", "start");
        let at = frames(&mut h, t0, step, 600);
        assert!(rises(&at), "{step} ms: {at:?}");
        assert_eq!(offset(&h), 660.0, "{step} ms");
        frame(&mut h, t0 + ms(3000));
        assert_eq!(h.next_frame(), None, "{step} ms");
    }
}

#[test]
fn a_key_that_scrolls_takes_150_ms_and_the_next_adds_to_its_target() {
    for root in [true, false] {
        let mut h = host();
        if root {
            page(&mut h, "scroll-behavior:smooth", "");
            focus(&mut h, "m");
        } else {
            boxed(&mut h, "scroll-behavior:smooth");
            focus(&mut h, "box");
        }
        // A page is 175 px of a port of 200.
        let t0 = key(&mut h, KeyName::PageDown);
        frame(&mut h, t0 + ms(75));
        assert!((offset(&h) - 87.5).abs() < 0.5, "half-way: {}", offset(&h));
        frame(&mut h, t0 + ms(151));
        assert_eq!(offset(&h), 175.0);
        frame(&mut h, t0 + ms(1000));
        assert_eq!(h.next_frame(), None, "root {root}");

        // A second key on the way: both pages, and no stall between.
        let t0 = key(&mut h, KeyName::PageDown);
        let mut at = frames(&mut h, t0, 15, 75);
        let t1 = key(&mut h, KeyName::PageDown);
        assert_eq!(t1, t0 + ms(75));
        at.extend(frames(&mut h, t1, 15, 150));
        let by: Vec<f64> = at.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(by.iter().all(|d| *d > 0.0), "root {root}: {by:?}");
        // The step after the second key is no slower than half the one
        // before it: it went on at its speed.
        assert!(by[4] > by[3] * 0.5, "root {root}: {by:?}");
        frame(&mut h, t1 + ms(151));
        assert_eq!(offset(&h), 175.0 * 3.0, "root {root}");
    }
    // Without `smooth` a key steps at once.
    let mut h = host();
    boxed(&mut h, "");
    focus(&mut h, "box");
    key(&mut h, KeyName::PageDown);
    render(&mut h);
    assert_eq!(offset(&h), 175.0);
}

#[test]
fn the_programs_scroll_goes_straight_to_the_snap_position() {
    let mut h = host();
    boxed_with(
        &mut h,
        "scroll-behavior:smooth;scroll-snap-type:y mandatory",
        "#box div{scroll-snap-align:start}",
        "",
    );
    h.handle(&delta_cmd(
        &[("s", "x")],
        "scroll",
        Some("box"),
        None,
        "scroll-page-down",
    ));
    let t0 = now();
    // A page of 175 px comes to rest on a row: 160 px, no further than
    // the step. The program's 160 px take the square root of that in
    // frames, 211 ms.
    let at = frames(&mut h, t0, 16, 192);
    assert!(rises(&at) && at[1] > 0.0, "{at:?}");
    assert!(*at.last().unwrap() < 160.0, "{at:?}");
    frame(&mut h, t0 + ms(212));
    assert_eq!(offset(&h), 160.0);
    // Nothing follows: it was the snap position all along.
    let after = frames(&mut h, t0 + ms(212), 50, 1000);
    assert!(after.iter().all(|a| *a == 160.0), "{after:?}");
    assert_eq!(h.next_frame(), None);
}

#[test]
fn the_focus_is_brought_into_view_smoothly() {
    for (css, smooth) in [("scroll-behavior:smooth", true), ("", false)] {
        let mut h = host();
        boxed_with(&mut h, css, "", "tabindex=0");
        // Row 40's bottom at the box's: 41 rows less the box's 200 px.
        focus(&mut h, "r40");
        let t0 = now();
        render(&mut h);
        if !smooth {
            assert_eq!(offset(&h), 620.0);
            continue;
        }
        assert!(offset(&h) < 1.0);
        let at = frames(&mut h, t0, 16, 400);
        assert!(rises(&at) && at[2] > 0.0 && at[2] < 620.0, "{at:?}");
        // The square root of 620 px in frames: 415 ms.
        frame(&mut h, t0 + ms(416));
        assert_eq!(offset(&h), 620.0);
    }
}

#[test]
fn a_new_target_on_the_way_goes_on_from_there_with_its_speed() {
    // Further on: it never stalls.
    let mut h = host();
    boxed(&mut h, "scroll-behavior:smooth");
    let t0 = reveal(&mut h, "r30", "start");
    let mut at = frames(&mut h, t0, 16, 96);
    let t1 = reveal(&mut h, "r50", "start");
    let there = offset(&h);
    assert_eq!(there, *at.last().unwrap(), "the new target moves nothing");
    at.extend(frames(&mut h, t1, 16, 240));
    let by: Vec<f64> = at.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(by.iter().all(|d| *d > 0.0), "{by:?}");
    assert!(by[5] > by[4] * 0.5, "it went on at its speed: {by:?}");
    frame(&mut h, t1 + ms(FAR + 1));
    assert_eq!(offset(&h), 1000.0);

    // Behind it: it goes on a little at the speed it has, turns and comes
    // back, as Chromium's does. Nothing jumps.
    let mut h = host();
    boxed(&mut h, "scroll-behavior:smooth");
    let t0 = reveal(&mut h, "r50", "start");
    let mut at = frames(&mut h, t0, 16, 96);
    let there = *at.last().unwrap();
    assert!(there > 100.0, "{at:?}");
    let t1 = reveal(&mut h, "r2", "start");
    at.extend(frames(&mut h, t1, 16, 480));
    let by: Vec<f64> = at.windows(2).map(|w| w[1] - w[0]).collect();
    // Its speed was still rising: the next step is no longer than that.
    assert!(
        by[5] > 0.0 && by[5] < 2.0 * by[4] - by[3],
        "no jump: {by:?}"
    );
    let turn = by.iter().position(|d| *d < 0.0).expect("it turns");
    assert!(by[turn..].iter().all(|d| *d <= 0.0), "once: {by:?}");
    assert!(
        by.iter().all(|d| d.abs() <= by[5]),
        "no step longer: {by:?}"
    );
    frame(&mut h, t1 + ms(FAR + 1));
    assert_eq!(offset(&h), 40.0);
    assert_eq!(h.next_frame(), None);

    // The same target again changes nothing: it arrives when it would have.
    let mut h = host();
    boxed(&mut h, "scroll-behavior:smooth");
    let t0 = reveal(&mut h, "r50", "start");
    frames(&mut h, t0, 16, 96);
    reveal(&mut h, "r50", "start");
    frame(&mut h, t0 + ms(FAR - 20));
    assert!(offset(&h) < 1000.0);
    frame(&mut h, t0 + ms(FAR + 1));
    assert_eq!(offset(&h), 1000.0);
}

#[test]
fn the_users_scroll_or_press_takes_over_where_it_is() {
    // A wheel's notch.
    let mut h = host();
    boxed(&mut h, "scroll-behavior:smooth");
    let t0 = reveal(&mut h, "r50", "start");
    let at = frames(&mut h, t0, 16, 96);
    let there = *at.last().unwrap();
    assert!(there > 0.0 && there < 900.0);
    h.wheel("x", 15.0, 30.0, 0.0, 40.0, Mods::default());
    h.end_gesture();
    let after = frames(&mut h, t0 + ms(96), 50, 1000);
    assert!(after.iter().all(|a| *a == there + 40.0), "{after:?}");

    // A touchpad's fingers.
    let mut h = host();
    boxed(&mut h, "scroll-behavior:smooth");
    let t0 = reveal(&mut h, "r50", "start");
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
    assert!(h.scroll("x", &pad(ScrollPhase::Begin, -5.0)).taken);
    h.scroll("x", &pad(ScrollPhase::End, 0.0));
    let after = frames(&mut h, t0 + ms(96), 50, 1000);
    assert!(after.iter().all(|a| *a == there - 5.0), "{after:?}");

    // A press.
    let mut h = host();
    boxed(&mut h, "scroll-behavior:smooth");
    let t0 = reveal(&mut h, "r50", "start");
    let there = *frames(&mut h, t0, 16, 96).last().unwrap();
    h.pointer("x", PointerKind::Down, 15.0, 30.0, Mods::default());
    h.pointer("x", PointerKind::Up, 15.0, 30.0, Mods::default());
    let after = frames(&mut h, t0 + ms(96), 50, 1000);
    assert!(after.iter().all(|a| *a == there), "{after:?}");
    assert_eq!(h.next_frame(), None);
}

#[test]
fn a_view_tells_of_a_smooth_scroll_as_of_any_that_moves_and_rests() {
    let mut h = host();
    boxed_with(&mut h, "scroll-behavior:smooth", "", "data-on=view");
    h.take_events();
    let t0 = reveal(&mut h, "r30", "start");
    let mut heard = Vec::new();
    let mut t = 0;
    while t < 520 {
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
    // §9.5), and the last tells where everything rests: row 30 at the top.
    assert_eq!(offset(&h), 600.0);
    assert!(heard.len() > 3, "{}", heard.len());
    let last = heard.last().unwrap();
    assert_eq!(last["in"]["r30"]["r"], 0, "{last}");
    assert!(last["in"].get("r29").is_none() && last["in"].get("r40").is_none());
    frame(&mut h, t0 + ms(3000));
    let more = events(&h.take_events());
    assert!(
        more.iter().all(|(e, _)| e != "view"),
        "nothing more at rest"
    );
}

/// A document that scrolls at its root, 800 px of it, with a box of sixty
/// rows 300 px down: `root` on the root element, `css` on the box.
fn nested(h: &mut Host, root: &str, css: &str) {
    let html = format!(
        "<style>html{{{root}}}body{{margin:0}}p{{margin:0;height:300px}}\
         #box{{height:200px;width:150px;overflow-y:auto;scrollbar-width:none;{css}}}\
         #box div{{height:20px}}</style><p></p><div id=box>{}</div><p></p>",
        rows(60, "")
    );
    place(h, &html);
}

/// How far the root of [`nested`] has scrolled, and its box.
fn offsets(h: &Host) -> (f64, f64) {
    let centre = |id| f64::from(h.element_centre("x", id).expect("an element").1);
    let root = 400.0 - centre("box");
    (root, 310.0 - root - centre("r0"))
}

#[test]
fn each_scroller_goes_by_its_own_style() {
    // The box eases, the root is there at once.
    let mut h = host();
    nested(&mut h, "", "scroll-behavior:smooth");
    let t0 = reveal(&mut h, "r50", "start");
    frame(&mut h, t0 + ms(100));
    let (root, inner) = offsets(&h);
    assert_eq!(root, 300.0);
    assert!(inner > 0.0 && inner < 1000.0, "{inner}");
    frame(&mut h, t0 + ms(FAR + 1));
    assert_eq!(offsets(&h), (300.0, 1000.0));

    // The other way round.
    let mut h = host();
    nested(&mut h, "scroll-behavior:smooth", "");
    let t0 = reveal(&mut h, "r50", "start");
    frame(&mut h, t0 + ms(100));
    let (root, inner) = offsets(&h);
    assert_eq!(inner, 1000.0);
    assert!(root > 0.0 && root < 300.0, "{root}");
    // 300 px: the square root of that in frames, 289 ms.
    frame(&mut h, t0 + ms(290));
    assert_eq!(offsets(&h), (300.0, 1000.0));
    // The root's scrollbar has faded by then.
    frame(&mut h, t0 + ms(3000));
    assert_eq!(h.next_frame(), None);
}

#[test]
fn a_smooth_scroll_goes_on_while_another_box_is_scrolled() {
    let mut h = host();
    nested(&mut h, "", "scroll-behavior:smooth");
    let t0 = reveal(&mut h, "r50", "start");
    frame(&mut h, t0 + ms(96));
    let (root, inner) = offsets(&h);
    assert_eq!(root, 300.0);
    // The program steps the root, which goes at once: the box's scroll
    // is neither at its target by that nor stopped.
    h.handle(&delta_cmd(&[("s", "x")], "scroll", None, None, "scroll-up"));
    render(&mut h);
    let (root, still) = offsets(&h);
    assert_eq!(root, 260.0);
    assert_eq!(still, inner, "where it was");
    frame(&mut h, t0 + ms(FAR - 20));
    let (_, inner) = offsets(&h);
    assert!(inner > still && inner < 1000.0, "{inner}");
    frame(&mut h, t0 + ms(FAR + 1));
    assert_eq!(offsets(&h), (260.0, 1000.0));
}

#[test]
fn a_delta_that_changes_scroll_behavior_counts_from_the_next_scroll() {
    let mut h = host();
    boxed_with(&mut h, "", ".calm{scroll-behavior:smooth}", "");
    reveal(&mut h, "r10", "start");
    render(&mut h);
    assert_eq!(offset(&h), 200.0);
    h.handle(&delta_cmd(
        &[("s", "x")],
        "attr",
        Some("box"),
        Some("class"),
        "calm",
    ));
    let t0 = reveal(&mut h, "r50", "start");
    frame(&mut h, t0 + ms(100));
    assert!(offset(&h) > 200.0 && offset(&h) < 1000.0, "{}", offset(&h));
    // Back to `auto` on the way: the next scroll is there at once.
    h.handle(&delta_cmd(
        &[("s", "x")],
        "unattr",
        Some("box"),
        Some("class"),
        "",
    ));
    reveal(&mut h, "r20", "start");
    render(&mut h);
    assert_eq!(offset(&h), 400.0);
    frame(&mut h, t0 + ms(3000));
    assert_eq!(offset(&h), 400.0);
    assert_eq!(h.next_frame(), None);
}

#[test]
fn reduced_motion_turns_it_off_only_where_the_document_says_so() {
    let mut h = host();
    h.set_reduced_motion(true);
    boxed(&mut h, "scroll-behavior:smooth");
    let t0 = reveal(&mut h, "r50", "start");
    frame(&mut h, t0 + ms(100));
    assert!(
        offset(&h) > 0.0 && offset(&h) < 1000.0,
        "the host's setting alone"
    );

    let own = "@media (prefers-reduced-motion: reduce){#box{scroll-behavior:auto}}";
    for (reduce, smooth) in [(false, true), (true, false)] {
        let mut h = host();
        h.set_reduced_motion(reduce);
        boxed_with(&mut h, "scroll-behavior:smooth", own, "");
        let t0 = reveal(&mut h, "r50", "start");
        frame(&mut h, t0 + ms(100));
        assert_eq!(offset(&h) < 1000.0, smooth, "reduce {reduce}");
    }
}

#[test]
fn another_size_or_a_hide_and_it_is_at_its_target() {
    for hide in [false, true] {
        let mut h = host();
        boxed(&mut h, "scroll-behavior:smooth");
        let t0 = reveal(&mut h, "r40", "start");
        frame(&mut h, t0 + ms(100));
        assert!(offset(&h) < 800.0);
        if hide {
            h.handle(&cmd(&[("a", "hide"), ("s", "x"), ("q", "2")], ""));
        }
        place_at(&mut h, "8");
        render(&mut h);
        assert_eq!(
            offset(&h),
            800.0,
            "hide {hide}: where the program wanted it"
        );
        frame(&mut h, t0 + ms(3000));
        assert_eq!(offset(&h), 800.0);
        assert_eq!(h.next_frame(), None);
    }
}

#[test]
fn a_coast_the_program_takes_over_goes_on_to_its_target() {
    let mut h = host();
    boxed(&mut h, "scroll-behavior:smooth");
    let pad = |phase, dy, speed| ScrollInput {
        device: Device::Touchpad,
        x: 15.0,
        y: 30.0,
        dy,
        unit: ScrollUnit::Pixels,
        precise: true,
        phase,
        velocity: (0.0, speed),
        ..ScrollInput::default()
    };
    assert!(h.scroll("x", &pad(ScrollPhase::Begin, 10.0, 0.0)).taken);
    h.scroll("x", &pad(ScrollPhase::Update, 10.0, 0.0));
    h.scroll("x", &pad(ScrollPhase::End, 0.0, 1500.0));
    let t0 = now();
    let mut at = frames(&mut h, t0, 16, 64);
    let t1 = reveal(&mut h, "r50", "start");
    at.extend(frames(&mut h, t1, 16, 160));
    let by: Vec<f64> = at.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(by.iter().all(|d| *d > 0.0), "{by:?}");
    assert!(by[3] > by[2] * 0.5, "it went on at its speed: {by:?}");
    frame(&mut h, t1 + ms(FAR + 1));
    assert_eq!(offset(&h), 1000.0);
    frame(&mut h, t1 + ms(3000));
    assert_eq!(offset(&h), 1000.0, "and the coast is over");
    assert_eq!(h.next_frame(), None);
}

#[test]
fn a_smooth_scroll_paints_in_part_what_a_full_paint_draws() {
    for scale in [1.0, 1.5, 2.0] {
        for root in [true, false] {
            let mut h = host_at(scale);
            if root {
                page(&mut h, "scroll-behavior:smooth", "");
            } else {
                boxed(&mut h, "scroll-behavior:smooth");
            }
            let t0 = reveal(&mut h, "r50", "start");
            for t in [16, 33, 50, 100, 200, 400, FAR + 1] {
                frame(&mut h, t0 + ms(t));
                let at = offset_at(&h, scale);
                assert_eq!(
                    differs_from_a_full_paint(&mut h),
                    SAME,
                    "scale {scale}, root {root}, {t} ms, at {at}"
                );
            }
            assert_eq!(offset_at(&h, scale), 1000.0);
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

fn touchpad(phase: ScrollPhase, dy: f64, speed: f32) -> ScrollInput {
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

/// The user's inputs, each on surface `y`.
fn inputs_beside() -> [(&'static str, fn(&mut Host)); 4] {
    [
        ("a press", |h| {
            h.pointer("y", PointerKind::Down, 15.0, 30.0, Mods::default());
            h.pointer("y", PointerKind::Up, 15.0, 30.0, Mods::default());
        }),
        ("a touch", |h| {
            h.touch("y", TouchPhase::Down, 15.0, 30.0, Mods::default());
            h.touch("y", TouchPhase::Up, 15.0, 30.0, Mods::default());
        }),
        ("a touchpad's scroll", |h| {
            assert!(h.scroll("y", &touchpad(ScrollPhase::Begin, 5.0, 0.0)).taken);
            h.scroll("y", &touchpad(ScrollPhase::End, 0.0, 0.0));
        }),
        ("a wheel's notch", |h| {
            assert!(h.wheel("y", 15.0, 30.0, 0.0, 40.0, Mods::default()).taken);
            h.end_gesture();
        }),
    ]
}

#[test]
fn input_in_another_surface_leaves_a_smooth_scroll_to_reach_its_target() {
    for (what, input) in inputs_beside() {
        // The program's `reveal`.
        let mut h = host();
        boxed(&mut h, "scroll-behavior:smooth");
        beside(&mut h);
        let t0 = reveal(&mut h, "r50", "start");
        let there = *frames(&mut h, t0, 16, 96).last().unwrap();
        assert!(there > 0.0 && there < 900.0, "{what}");
        input(&mut h);
        let after = frames(&mut h, t0 + ms(96), 50, 1000);
        assert_eq!(*after.last().unwrap(), 1000.0, "{what}: {after:?}");

        // A key's step.
        let mut h = host();
        boxed(&mut h, "scroll-behavior:smooth");
        beside(&mut h);
        focus(&mut h, "box");
        let t0 = key(&mut h, KeyName::PageDown);
        let there = *frames(&mut h, t0, 16, 64).last().unwrap();
        input(&mut h);
        let after = frames(&mut h, t0 + ms(64), 50, 600);
        let rest = *after.last().unwrap();
        assert!(
            rest > there + 20.0,
            "{what}, a key's step: {there}, {after:?}"
        );

        // A coast is the hand's own: it ends wherever the next input lands.
        let mut h = host();
        boxed(&mut h, "");
        beside(&mut h);
        assert!(
            h.scroll("x", &touchpad(ScrollPhase::Begin, 10.0, 0.0))
                .taken
        );
        h.scroll("x", &touchpad(ScrollPhase::Update, 10.0, 0.0));
        h.scroll("x", &touchpad(ScrollPhase::End, 0.0, 1500.0));
        let t0 = now();
        let there = *frames(&mut h, t0, 16, 32).last().unwrap();
        assert!(there > 40.0, "{what}: it coasts");
        input(&mut h);
        let after = frames(&mut h, t0 + ms(32), 50, 1000);
        assert!(
            after.iter().all(|a| *a == there),
            "{what}, a coast: {after:?}"
        );
    }
}
