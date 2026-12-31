//! The band (SPEC §5.3): where a touchpad's scroll or a finger's pan stops
//! at an edge, the content goes on past it with a resistance that grows,
//! and springs back. CSS `overscroll-behavior` decides where; the offset
//! the program hears of never leaves its range.

mod common;

use common::{body, delta_cmd};
use hotty::Message;
use hotty::host::{Output, Splitter};
use hotty_blitz::{
    Config, Device, Effect, Host, Metrics, Mods, PointerKind, ScrollInput, ScrollPhase, ScrollUnit,
    TouchPhase,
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

/// A host whose program has the alternate screen and no mouse tracking: a
/// scroll that reaches the root's edge goes no further (SPEC §5.3).
fn alt() -> Host {
    let mut h = host();
    h.set_screen(true);
    h
}

fn cmd(pairs: &[(&str, &str)], payload: &str) -> Message {
    Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
}

fn views(effects: &[Effect]) -> usize {
    let mut n = 0;
    let mut s = Splitter::with_max(hotty_blitz::MAX_COMMAND_BYTES);
    for e in effects {
        if let Effect::Reply(b) = e {
            s.feed(b, &mut |ev| {
                if let Output::Command(c) = ev
                    && c.get("e") == Some("view")
                {
                    let _ = body(&c.payload);
                    n += 1;
                }
            });
        }
    }
    n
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

fn place(h: &mut Host, html: &str) {
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("scroll", "3"), ("q", "2")],
        html,
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", "10"),
            ("q", "2"),
        ],
        "",
    ));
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

/// The background behind the rows, which shows where they are pulled away.
const BEHIND: [u8; 3] = [17, 34, 51];

/// A document as high as its place, 200 px, and in it a box of `n` rows
/// of 20 px that scrolls: `css` on the box, `style` beside. It shows no
/// scrollbars unless `css` says so: theirs fade by the clock, not by the
/// frames' times, and a frame compared with a full paint has none.
fn boxed_of(h: &mut Host, n: usize, css: &str, style: &str) {
    let html = format!(
        "<style>html,body{{margin:0;height:100%}}\
         #box{{height:100%;width:150px;overflow:auto;background:#123;scrollbar-width:none;\
         {css}}}\
         #box div{{height:20px;width:100%;background:#4a6;border-bottom:1px solid #fff;\
         box-sizing:border-box}}{style}</style><div id=box>{}</div>",
        rows(n, "")
    );
    place(h, &html);
}

fn boxed(h: &mut Host, css: &str) {
    boxed_of(h, 60, css, "");
}

/// A document of sixty rows that scrolls at its root, `css` on the root
/// element.
fn page(h: &mut Host, css: &str) {
    let html = format!(
        "<style>html{{background:#123;{css}}}body{{margin:0}}\
         div{{height:20px;width:150px;background:#4a6;border-bottom:1px solid #fff;\
         box-sizing:border-box}}</style>{}",
        rows(60, "")
    );
    place(h, &html);
}

/// How far what holds the rows has scrolled, as the program could hear
/// it, in CSS pixels.
fn offset(h: &Host) -> f64 {
    let y = h.element_centre("x", "r0").expect("the first row").1;
    f64::from(10.0 - y)
}

fn behind(h: &Host, x: usize, y: usize) -> bool {
    let f = h.frame("x").unwrap();
    let i = (y * f.width as usize + x) * 4;
    f.rgba[i..i + 3] == BEHIND
}

fn size(h: &Host) -> (usize, usize) {
    let f = h.frame("x").unwrap();
    (f.width as usize, f.height as usize)
}

/// The column the gaps above and below are counted in, and the row of the
/// one at the left: in the rows at every scale, and clear of the other
/// axis's band.
const COLUMN: usize = 100;

/// The device pixels of background above the first row drawn.
fn gap_top(h: &Host) -> usize {
    (0..size(h).1).take_while(|y| behind(h, COLUMN, *y)).count()
}

/// The device pixels of background below the last row drawn.
fn gap_bottom(h: &Host) -> usize {
    let n = size(h).1;
    (0..n).rev().take_while(|y| behind(h, COLUMN, *y)).count()
}

/// The device pixels of background left of the rows.
fn gap_left(h: &Host) -> usize {
    (0..size(h).0).take_while(|x| behind(h, *x, COLUMN)).count()
}

fn pad(phase: ScrollPhase, dx: f64, dy: f64) -> ScrollInput {
    ScrollInput {
        device: Device::Touchpad,
        x: 15.0,
        y: 30.0,
        dx,
        dy,
        unit: ScrollUnit::Pixels,
        precise: true,
        phase,
        ..ScrollInput::default()
    }
}

/// A touchpad's scroll begins by `dy` down, and is drawn. True if taken.
fn begin(h: &mut Host, dy: f64) -> bool {
    let taken = h.scroll("x", &pad(ScrollPhase::Begin, 0.0, dy)).taken;
    render(h);
    taken
}

/// It goes on by `dy`.
fn on(h: &mut Host, dy: f64) {
    h.scroll("x", &pad(ScrollPhase::Update, 0.0, dy));
    render(h);
}

/// The fingers lift, at rest.
fn lift(h: &mut Host) -> Instant {
    h.scroll("x", &pad(ScrollPhase::End, 0.0, 0.0));
    now()
}

/// A scroll latched to what holds the rows, 10 px in, comes back and goes
/// `past` its start. The background shown above the rows then.
fn past_the_start(h: &mut Host, past: f64) -> usize {
    assert!(begin(h, 10.0));
    on(h, -10.0 - past);
    gap_top(h)
}

/// What iOS shows of `raw` px past an edge of a port `port` long.
fn resisted(raw: f64, port: f64) -> f64 {
    (1.0 - 1.0 / (raw * 0.55 / port + 1.0)) * port
}

/// That, as it is painted at scale 1: on a whole pixel.
fn shown(raw: f64, port: f64) -> usize {
    resisted(raw, port).round() as usize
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
fn past_a_boxs_edge_the_content_goes_on_with_a_resistance_that_grows() {
    let mut h = host();
    boxed(&mut h, "");
    assert_eq!(gap_top(&h), 0);
    // 50 px past the start of a box 200 px high: iOS's 24.
    let first = past_the_start(&mut h, 50.0);
    assert_eq!(first, shown(50.0, 200.0));
    let mut gaps = vec![0, first];
    for i in 2..=6 {
        on(&mut h, -50.0);
        gaps.push(gap_top(&h));
        assert_eq!(gap_top(&h), shown(50.0 * f64::from(i), 200.0), "{gaps:?}");
        // The offset the program could hear stays at the edge.
        assert_eq!(offset(&h), 0.0);
    }
    let by: Vec<usize> = gaps.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(by.windows(2).all(|w| w[1] < w[0]), "less and less: {by:?}");
    assert!(*gaps.last().unwrap() < 200);
}

#[test]
fn let_go_the_band_springs_back_once_and_then_no_timer_runs() {
    let mut h = host();
    boxed(&mut h, "");
    let far = past_the_start(&mut h, 120.0);
    let t0 = lift(&mut h);
    let mut gaps = vec![far];
    for t in 1..=60 {
        if *gaps.last().unwrap() > 1 {
            assert!(h.next_frame().is_some(), "a frame is due while it springs");
        }
        frame(&mut h, t0 + ms(t * 16));
        gaps.push(gap_top(&h));
        assert_eq!(offset(&h), 0.0);
    }
    assert!(gaps.windows(2).all(|w| w[1] <= w[0]), "no wobble: {gaps:?}");
    assert!(gaps[12] < far / 2, "back within a moment: {gaps:?}");
    assert_eq!(*gaps.last().unwrap(), 0);
    frame(&mut h, t0 + ms(5000));
    assert_eq!(h.next_frame(), None);
    assert_eq!(differs_from_a_full_paint(&mut h), SAME);
}

#[test]
fn the_hand_brings_a_band_back_before_it_scrolls() {
    let mut h = host();
    boxed(&mut h, "");
    past_the_start(&mut h, 50.0);
    // Half of it back: the band of 25 px.
    on(&mut h, 25.0);
    assert_eq!(gap_top(&h), shown(25.0, 200.0));
    assert_eq!(offset(&h), 0.0);
    // And 40 more: the 25 that were left of the band, then 15 of scroll.
    on(&mut h, 40.0);
    assert_eq!(gap_top(&h), 0);
    assert_eq!(offset(&h), 15.0);
    lift(&mut h);
}

#[test]
fn the_end_bounces_as_the_start_does() {
    let mut h = host();
    boxed(&mut h, "scrollbar-width:auto");
    h.handle(&delta_cmd(
        &[("s", "x")],
        "reveal",
        Some("r59"),
        None,
        "end",
    ));
    render(&mut h);
    assert_eq!(offset(&h), 1000.0);
    assert!(begin(&mut h, -10.0));
    on(&mut h, 60.0);
    assert_eq!(gap_bottom(&h), shown(50.0, 200.0));
    assert_eq!(gap_top(&h), 0);
    // Its thumb is at the end of its track, over what shows behind.
    assert!(behind(&h, 100, 195) && !behind(&h, 143, 195), "the thumb");
    assert_eq!(offset(&h), 1000.0, "the offset stays in its range");
    let t0 = lift(&mut h);
    frame(&mut h, t0 + ms(2000));
    assert_eq!(gap_bottom(&h), 0);
    assert_eq!(offset(&h), 1000.0);
}

#[test]
fn a_coast_that_reaches_an_edge_bounces_by_the_speed_it_has_left() {
    let mut h = host();
    boxed(&mut h, "");
    assert!(begin(&mut h, 10.0));
    h.scroll(
        "x",
        &ScrollInput {
            velocity: (0.0, 12000.0),
            ..pad(ScrollPhase::End, 0.0, 0.0)
        },
    );
    let t0 = now();
    let mut gaps = Vec::new();
    for t in 1..=150 {
        frame(&mut h, t0 + ms(t * 8));
        gaps.push(gap_bottom(&h));
        assert!(offset(&h) <= 1000.0);
    }
    assert_eq!(offset(&h), 1000.0);
    let top = *gaps.iter().max().unwrap();
    assert!(
        top > 20 && top <= 100,
        "out by its speed, half the box at most: {top}"
    );
    let turn = gaps.iter().position(|g| *g == top).unwrap();
    assert!(gaps[..=turn].windows(2).all(|w| w[1] >= w[0]), "{gaps:?}");
    assert!(gaps[turn..].windows(2).all(|w| w[1] <= w[0]), "{gaps:?}");
    assert_eq!(*gaps.last().unwrap(), 0);
    frame(&mut h, t0 + ms(6000));
    assert_eq!(h.next_frame(), None);
}

#[test]
fn the_platforms_momentum_stretches_the_band_and_its_end_lets_it_go() {
    let mut h = host();
    // As on macOS: the platform coasts, and says when it is over.
    h.set_coasts(false);
    boxed(&mut h, "");
    assert!(begin(&mut h, 30.0));
    h.scroll(
        "x",
        &ScrollInput {
            velocity: (0.0, -2000.0),
            ..pad(ScrollPhase::End, 0.0, 0.0)
        },
    );
    let t0 = now();
    for (i, by) in [-20.0, -30.0, -20.0].into_iter().enumerate() {
        h.scroll("x", &pad(ScrollPhase::Momentum, 0.0, by));
        frame(&mut h, t0 + ms(16 * (i as u64 + 1)));
    }
    // 30 px back to the start, and 40 past it.
    assert_eq!(offset(&h), 0.0);
    assert_eq!(gap_top(&h), shown(40.0, 200.0));
    h.scroll("x", &pad(ScrollPhase::MomentumEnd, 0.0, 0.0));
    let t1 = now();
    frame(&mut h, t1 + ms(50));
    assert!(gap_top(&h) < shown(40.0, 200.0));
    frame(&mut h, t1 + ms(2000));
    assert_eq!(gap_top(&h), 0);
}

#[test]
fn overscroll_behavior_decides_whether_a_box_bounces_at_the_edge_it_was_scrolled_to() {
    for (css, bounces) in [
        ("", true),
        ("overscroll-behavior:auto", true),
        ("overscroll-behavior:contain", true),
        ("overscroll-behavior-y:contain", true),
        ("overscroll-behavior-block:contain", true),
        ("overscroll-behavior:none", false),
        ("overscroll-behavior-y:none", false),
        ("overscroll-behavior-block:none", false),
        ("overscroll-behavior:none auto", true),
        ("overscroll-behavior-x:none", true),
        ("overscroll-behavior-inline:none", true),
    ] {
        let mut h = host();
        boxed(&mut h, css);
        let gap = past_the_start(&mut h, 50.0);
        assert_eq!(gap > 0, bounces, "{css:?}: {gap}");
        assert_eq!(offset(&h), 0.0);
    }
}

#[test]
fn a_scroll_that_begins_at_a_boxs_edge_bounces_where_its_way_outward_ends() {
    // (the box's CSS, on the alternate screen, taken, bounces)
    for (css, on_alt, taken, bounces) in [
        // It goes on to the terminal, as today (SPEC §5.3).
        ("", false, false, false),
        // Nothing outside takes it: the outermost box on its way bounces.
        ("", true, true, true),
        ("overscroll-behavior:contain", false, true, true),
        ("overscroll-behavior:contain", true, true, true),
        ("overscroll-behavior:none", false, true, false),
        ("overscroll-behavior:none", true, true, false),
    ] {
        let mut h = if on_alt { alt() } else { host() };
        boxed(&mut h, css);
        assert_eq!(begin(&mut h, -30.0), taken, "{css:?}, alternate {on_alt}");
        on(&mut h, -30.0);
        assert_eq!(gap_top(&h) > 0, bounces, "{css:?}, alternate {on_alt}");
        if bounces {
            assert_eq!(gap_top(&h), shown(60.0, 200.0));
            let t0 = lift(&mut h);
            frame(&mut h, t0 + ms(2000));
            assert_eq!(gap_top(&h), 0);
        }
        assert_eq!(offset(&h), 0.0);
    }
}

/// A touchpad's pull that begins at the edge holds its band as one that
/// scrolled there first does: between its steps, for as long as the
/// gesture lasts.
#[test]
fn a_band_pulled_from_the_edge_is_held_between_the_steps() {
    // (the root or a box, begun at the edge)
    for (root, at_edge) in [(true, true), (true, false), (false, true), (false, false)] {
        let mut h = if root { alt() } else { host() };
        if root {
            page(&mut h, "");
        } else {
            boxed(&mut h, "overscroll-behavior:contain");
        }
        let what = format!("root {root}, at the edge {at_edge}");
        if at_edge {
            begin(&mut h, -30.0);
            on(&mut h, -20.0);
        } else {
            past_the_start(&mut h, 50.0);
        }
        assert_eq!(gap_top(&h), shown(50.0, 200.0), "{what}");
        // Frames while the fingers lie still, short of the gesture's rest.
        let t0 = now();
        for k in 1..=12 {
            frame(&mut h, t0 + ms(8 * k));
            assert_eq!(gap_top(&h), shown(50.0, 200.0), "{what}, {} ms", 8 * k);
        }
        // A step after the pause adds to all of it.
        on(&mut h, -10.0);
        assert_eq!(gap_top(&h), shown(60.0, 200.0), "{what}");
        let t0 = lift(&mut h);
        frame(&mut h, t0 + ms(2000));
        assert_eq!(gap_top(&h), 0, "{what}");
        assert_eq!(offset(&h), 0.0, "{what}");
    }
}

/// A finger's pan keeps to the box it began in. Past the document it goes
/// on as it did before pans were kept: to the terminal on the main screen,
/// with nothing shown past the edge, and it is the document's again once
/// it turns back.
#[test]
fn a_fingers_pan_past_the_document_goes_on_to_the_terminal_on_the_main_screen() {
    // (on the alternate screen, the root scrolls, the box's CSS, taken)
    for (on_alt, root, css, taken) in [
        (false, true, "", false),
        (false, false, "", false),
        (true, true, "", true),
        (true, false, "", true),
        (false, false, "overscroll-behavior:contain", true),
    ] {
        let what = format!("alternate {on_alt}, root {root}, {css:?}");
        let mut h = if on_alt { alt() } else { host() };
        if root {
            page(&mut h, css);
        } else {
            boxed(&mut h, css);
        }
        let pan = |h: &mut Host, phase, dy| {
            let step = ScrollInput {
                device: Device::Touch,
                ..pad(phase, 0.0, dy)
            };
            let taken = h.scroll("x", &step).taken;
            render(h);
            taken
        };
        assert!(pan(&mut h, ScrollPhase::Begin, 30.0), "{what}");
        assert!(pan(&mut h, ScrollPhase::Update, -30.0), "{what}");
        assert_eq!(offset(&h), 0.0, "{what}");
        for _ in 0..2 {
            assert_eq!(pan(&mut h, ScrollPhase::Update, -30.0), taken, "{what}");
            assert_eq!(gap_top(&h) > 0, taken, "{what}");
        }
        assert_eq!(offset(&h), 0.0, "{what}");
        if !taken {
            assert!(pan(&mut h, ScrollPhase::Update, 30.0), "{what}: back");
            assert_eq!(offset(&h), 30.0, "{what}");
        }
        pan(&mut h, ScrollPhase::End, 0.0);
    }
}

#[test]
fn the_root_bounces_by_the_root_elements_overscroll_behavior() {
    // (the root's CSS, on the alternate screen, begun at the edge, bounces)
    for (css, on_alt, at_edge, bounces) in [
        ("", true, false, true),
        ("", true, true, true),
        // On the main screen the terminal takes what begins at the edge.
        ("", false, true, false),
        ("", false, false, true),
        ("overscroll-behavior:contain", false, true, true),
        ("overscroll-behavior-y:contain", false, true, true),
        ("overscroll-behavior:none", true, true, false),
        ("overscroll-behavior:none", true, false, false),
        ("overscroll-behavior-y:none", false, false, false),
        ("overscroll-behavior-x:none", true, false, true),
    ] {
        let mut h = if on_alt { alt() } else { host() };
        page(&mut h, css);
        let gap = if at_edge {
            begin(&mut h, -30.0);
            on(&mut h, -20.0);
            gap_top(&h)
        } else {
            past_the_start(&mut h, 50.0)
        };
        let what = format!("{css:?}, alternate {on_alt}, at the edge {at_edge}");
        assert_eq!(gap > 0, bounces, "{what}: {gap}");
        if bounces {
            // 50 px past the start of a port 200 px high.
            assert_eq!(gap, shown(50.0, 200.0), "{what}");
            assert_eq!(differs_from_a_full_paint(&mut h), SAME, "{what}");
        }
        assert_eq!(offset(&h), 0.0, "{what}");
    }
}

#[test]
fn each_axis_bounces_by_its_own_value() {
    for (css, down, across) in [
        ("", true, true),
        ("overscroll-behavior-x:none", true, false),
        ("overscroll-behavior-y:none", false, true),
        ("overscroll-behavior:contain none", false, true),
        ("overscroll-behavior:none", false, false),
    ] {
        // A box whose rows are wider than it: it scrolls both ways.
        let mut h = host();
        boxed_of(&mut h, 60, css, "#box div{width:400px}");
        assert_eq!(past_the_start(&mut h, 50.0) > 0, down, "{css:?} down");
        let t0 = lift(&mut h);
        frame(&mut h, t0 + ms(2000));
        assert_eq!(gap_top(&h), 0);
        assert!(h.scroll("x", &pad(ScrollPhase::Begin, 10.0, 0.0)).taken);
        h.scroll("x", &pad(ScrollPhase::Update, -60.0, 0.0));
        render(&mut h);
        assert_eq!(gap_left(&h) > 0, across, "{css:?} across");
        if across {
            // Against the port's width, 150 px.
            assert_eq!(gap_left(&h), shown(50.0, 150.0));
        }
        assert_eq!(gap_top(&h), 0);
    }
}

#[test]
fn a_delta_that_changes_overscroll_behavior_counts_from_the_next_step() {
    let mut h = host();
    boxed_of(&mut h, 60, "", ".calm{overscroll-behavior:none}");
    assert!(past_the_start(&mut h, 50.0) > 0);
    h.handle(&delta_cmd(
        &[("s", "x")],
        "attr",
        Some("box"),
        Some("class"),
        "calm",
    ));
    on(&mut h, -20.0);
    assert_eq!(gap_top(&h), 0, "none: no bounce from this step on");
    on(&mut h, -20.0);
    assert_eq!(gap_top(&h), 0);
    h.handle(&delta_cmd(
        &[("s", "x")],
        "unattr",
        Some("box"),
        Some("class"),
        "",
    ));
    on(&mut h, -50.0);
    assert_eq!(gap_top(&h), shown(50.0, 200.0));
    lift(&mut h);
}

#[test]
fn a_documents_own_media_query_turns_the_band_off_under_reduced_motion() {
    let calm = "@media (prefers-reduced-motion: reduce){#box{overscroll-behavior:none}}";
    for (reduce, bounces) in [(false, true), (true, false)] {
        let mut h = host();
        h.set_reduced_motion(reduce);
        boxed_of(&mut h, 60, "", calm);
        assert_eq!(past_the_start(&mut h, 50.0) > 0, bounces, "reduce {reduce}");
    }
    // The host's setting alone turns nothing off.
    let mut h = host();
    h.set_reduced_motion(true);
    boxed(&mut h, "");
    assert!(past_the_start(&mut h, 50.0) > 0);
}

#[test]
fn content_that_fits_and_a_wheels_notches_do_not_bounce() {
    // Five rows in a box of ten: it does not scroll, and nothing bounces.
    let mut h = alt();
    boxed_of(&mut h, 5, "", "");
    begin(&mut h, -30.0);
    on(&mut h, -30.0);
    assert_eq!(gap_top(&h), 0);
    begin(&mut h, 30.0);
    on(&mut h, 30.0);
    assert_eq!(offset(&h), 0.0);
    // A wheel's notch at the edge, and one that reaches it.
    let mut h = alt();
    boxed(&mut h, "");
    for dy in [-40.0, 40.0, -80.0] {
        h.wheel("x", 15.0, 30.0, 0.0, dy, Mods::default());
        h.end_gesture();
        render(&mut h);
        assert_eq!(gap_top(&h), 0, "a notch of {dy}");
    }
    assert_eq!(offset(&h), 0.0);
}

#[test]
fn past_the_edge_a_part_painted_is_what_a_full_paint_draws() {
    for scale in [1.0, 1.5, 2.0] {
        for root in [true, false] {
            for end in [false, true] {
                let mut h = host_at(scale);
                h.set_screen(true);
                if root {
                    page(&mut h, "");
                } else {
                    boxed(&mut h, "");
                }
                let what = format!("scale {scale}, root {root}, end {end}");
                let sign = if end { 1.0 } else { -1.0 };
                if end {
                    h.handle(&delta_cmd(
                        &[("s", "x")],
                        "reveal",
                        Some("r59"),
                        None,
                        "end",
                    ));
                    render(&mut h);
                }
                // Under the hand, step by step, and back a little.
                assert!(begin(&mut h, -10.0 * sign), "{what}");
                for dy in [40.0, 30.0, 55.0, -20.0, 35.0] {
                    on(&mut h, dy * sign);
                    let gap = if end { gap_bottom(&h) } else { gap_top(&h) };
                    assert!(gap > 0, "{what}: past the edge");
                    assert_eq!(differs_from_a_full_paint(&mut h), SAME, "{what}, {dy}");
                }
                // And as it springs back.
                let t0 = lift(&mut h);
                for t in [16, 33, 50, 100, 200, 400, 1500] {
                    frame(&mut h, t0 + ms(t));
                    assert_eq!(differs_from_a_full_paint(&mut h), SAME, "{what}, {t} ms");
                }
                let gap = if end { gap_bottom(&h) } else { gap_top(&h) };
                assert_eq!(gap, 0, "{what}: back");
            }
        }
    }
}

#[test]
fn text_appended_while_a_box_is_past_its_end_neither_jumps_nor_tells_the_program() {
    let mut h = host();
    let html = format!(
        "<style>html,body{{margin:0;height:100%}}\
         #box{{height:100%;width:150px;overflow:auto;background:#123;scrollbar-width:none}}\
         #box div{{height:20px;background:#4a6;border-bottom:1px solid #fff;\
         box-sizing:border-box}}</style><div id=box>{}</div>",
        rows(60, "data-on=view")
    );
    place(&mut h, &html);
    h.handle(&delta_cmd(
        &[("s", "x")],
        "reveal",
        Some("r59"),
        None,
        "end",
    ));
    render(&mut h);
    assert_eq!(offset(&h), 1000.0);
    h.take_events();
    // The conversation stands at its end, and the hand pulls past it.
    assert!(begin(&mut h, -10.0));
    on(&mut h, 10.0);
    h.take_events();
    on(&mut h, 80.0);
    let gap = gap_bottom(&h);
    assert_eq!(gap, shown(80.0, 200.0));
    assert_eq!(
        views(&h.take_events()),
        0,
        "the band tells the program nothing"
    );
    let before = h.frame("x").unwrap().rgba.clone();
    // Three rows arrive.
    let more = "<div id=n0>n</div><div id=n1>n</div><div id=n2>n</div>";
    h.handle(&delta_cmd(&[("s", "x")], "append", Some("box"), None, more));
    render(&mut h);
    // The offset is where a delta leaves it, and what was shown is where
    // it was: the rows above the old end have not moved, and the new ones
    // show where the background did.
    assert_eq!(offset(&h), 1000.0);
    let after = h.frame("x").unwrap().rgba.clone();
    let row = |f: &[u8], y: usize| f[y * 200 * 4..(y + 1) * 200 * 4].to_vec();
    for y in 0..200 - gap {
        assert!(row(&before, y) == row(&after, y), "row {y} did not jump");
    }
    assert_eq!(gap_bottom(&h), 0, "the new rows show past the old end");
    assert_eq!(differs_from_a_full_paint(&mut h), SAME);
    assert_eq!(views(&h.take_events()), 0);
    // Let go, it springs back to the offset it has, and says nothing.
    let t0 = lift(&mut h);
    for t in [16, 50, 120, 400, 2000] {
        frame(&mut h, t0 + ms(t));
        assert_eq!(offset(&h), 1000.0);
    }
    assert_eq!(views(&h.take_events()), 0, "nor does its spring back");
    // Past the new end, more arrives, and the program brings its end into
    // view while the hand still holds: the offset is the new end at once,
    // and the band rides on it.
    assert!(begin(&mut h, -10.0));
    on(&mut h, 90.0);
    assert_eq!(offset(&h), 1060.0);
    assert_eq!(gap_bottom(&h), shown(20.0, 200.0));
    let more = "<div id=m0>m</div><div id=m1>m</div><div id=m2>m</div>";
    h.handle(&delta_cmd(&[("s", "x")], "append", Some("box"), None, more));
    h.handle(&delta_cmd(&[("s", "x")], "reveal", Some("m2"), None, "end"));
    render(&mut h);
    assert_eq!(offset(&h), 1120.0);
    assert_eq!(gap_bottom(&h), shown(20.0, 200.0));
    assert_eq!(differs_from_a_full_paint(&mut h), SAME);
    lift(&mut h);
}

#[test]
fn a_press_ends_the_band_at_once_and_hits_what_is_under_the_pointer() {
    let mut h = host();
    boxed(&mut h, "");
    assert!(past_the_start(&mut h, 150.0) > 40);
    let t0 = lift(&mut h);
    frame(&mut h, t0 + ms(16));
    assert!(gap_top(&h) > 30);
    h.pointer("x", PointerKind::Down, 15.0, 30.0, Mods::default());
    h.pointer("x", PointerKind::Up, 15.0, 30.0, Mods::default());
    render(&mut h);
    assert_eq!(gap_top(&h), 0, "back at once");
    assert_eq!(differs_from_a_full_paint(&mut h), SAME);
    frame(&mut h, t0 + ms(3000));
    assert_eq!(h.next_frame(), None);
}

#[test]
fn a_finger_that_lands_holds_the_band_where_it_is() {
    let mut h = host();
    boxed(&mut h, "");
    past_the_start(&mut h, 150.0);
    let t0 = lift(&mut h);
    frame(&mut h, t0 + ms(48));
    let held = gap_top(&h);
    assert!(held > 10, "{held}");
    h.touch("x", TouchPhase::Down, 15.0, 30.0, Mods::default());
    for t in [100, 400, 1500] {
        frame(&mut h, t0 + ms(t));
        assert!(gap_top(&h).abs_diff(held) <= 1, "under the finger it stays");
    }
    // It lifts without a pan: the band goes back.
    h.touch("x", TouchPhase::Up, 15.0, 30.0, Mods::default());
    let t1 = now();
    frame(&mut h, t1 + ms(16));
    assert!(gap_top(&h) < held);
    frame(&mut h, t1 + ms(2000));
    assert_eq!(gap_top(&h), 0);
}

#[test]
fn a_box_fixed_to_the_root_stays_put_while_the_root_bounces() {
    let mut h = alt();
    let html = format!(
        "<style>html{{background:#123}}body{{margin:0}}\
         div{{height:20px;width:150px;background:#4a6}}\
         #fx{{position:fixed;top:0;left:160px;margin:0;width:20px;height:20px;background:#f00}}</style>\
         {}<p id=fx></p>",
        rows(60, "")
    );
    place(&mut h, &html);
    let red = |h: &Host| {
        let f = h.frame("x").unwrap();
        let i = (5 * f.width as usize + 170) * 4;
        f.rgba[i..i + 3] == [255, 0, 0]
    };
    assert!(red(&h));
    assert!(past_the_start(&mut h, 80.0) > 20);
    assert!(red(&h), "the fixed box is where it was");
    assert_eq!(differs_from_a_full_paint(&mut h), SAME);
    let t0 = lift(&mut h);
    frame(&mut h, t0 + ms(40));
    assert!(red(&h));
    assert_eq!(differs_from_a_full_paint(&mut h), SAME);
}

#[test]
fn a_band_held_still_while_its_content_changes_is_what_a_full_paint_draws() {
    let style = ".thin{width:60px!important;background:#c33!important}\
                 .low{height:9px!important}\
                 @keyframes slide{from{transform:translateX(0)}to{transform:translateX(40px)}}\
                 .go{animation:slide 400ms linear infinite alternate}";
    for scale in [1.0, 1.5, 2.0] {
        for root in [true, false] {
            let mut h = host_at(scale);
            h.set_screen(true);
            // A box out of the flow rides with the rows, over the 57th.
            let dot = "#dot{position:absolute;left:100px;top:1130px;width:20px;height:12px;\
                       background:#f0f}";
            let html = if root {
                format!(
                    "<style>html{{background:#123;scrollbar-width:none}}body{{margin:0}}\
                     div{{height:20px;width:150px;background:#4a6;\
                     border-bottom:1px solid #fff;box-sizing:border-box}}{dot}{style}</style>\
                     {}<i id=dot></i>",
                    rows(60, "")
                )
            } else {
                format!(
                    "<style>html,body{{margin:0;height:100%}}\
                     #box{{position:relative;height:100%;width:150px;overflow:auto;\
                     background:#123;scrollbar-width:none}}\
                     #box div{{height:20px;width:100%;background:#4a6;\
                     border-bottom:1px solid #fff;box-sizing:border-box}}{dot}{style}</style>\
                     <div id=box>{}<i id=dot></i></div>",
                    rows(60, "")
                )
            };
            place(&mut h, &html);
            let what = format!("scale {scale}, root {root}");
            h.handle(&delta_cmd(
                &[("s", "x")],
                "reveal",
                Some("r59"),
                None,
                "end",
            ));
            render(&mut h);
            // A finger pulls past the end and rests there: no further
            // step, and the band is held for as long as it stays down.
            let finger = |phase, dy| ScrollInput {
                device: Device::Touch,
                ..pad(phase, 0.0, dy)
            };
            assert!(
                h.scroll("x", &finger(ScrollPhase::Begin, -10.0)).taken,
                "{what}"
            );
            render(&mut h);
            h.scroll("x", &finger(ScrollPhase::Update, 140.0));
            render(&mut h);
            assert!(gap_bottom(&h) > (25.0 * scale) as usize, "{what}: held");
            assert_eq!(differs_from_a_full_paint(&mut h), SAME, "{what}");
            // The box out of the flow moves: it moves nothing else, so
            // where it was painted is all that says where to paint.
            h.handle(&delta_cmd(
                &[("s", "x")],
                "attr",
                Some("dot"),
                Some("style"),
                "left:20px;top:1090px",
            ));
            render(&mut h);
            assert_eq!(
                differs_from_a_full_paint(&mut h),
                SAME,
                "{what}, out of the flow"
            );
            let class = |h: &mut Host, id: &str, class: &str| {
                h.handle(&delta_cmd(
                    &[("s", "x")],
                    "attr",
                    Some(id),
                    Some("class"),
                    class,
                ));
                render(h);
            };
            // A row's class changes what it looks like and how wide it is.
            class(&mut h, "r57", "thin");
            assert_eq!(differs_from_a_full_paint(&mut h), SAME, "{what}, a class");
            // A row gets shorter.
            class(&mut h, "r55", "low");
            assert_eq!(differs_from_a_full_paint(&mut h), SAME, "{what}, shorter");
            // A row is removed.
            h.handle(&delta_cmd(&[("s", "x")], "remove", Some("r53"), None, ""));
            render(&mut h);
            assert_eq!(differs_from_a_full_paint(&mut h), SAME, "{what}, removed");
            // A row moves by an animation of its transform. Its frames are
            // due a frame of the display, 16.67 ms, after the one before:
            // sooner than that nothing is drawn, and a full paint would
            // show the row further on than the last frame has it.
            class(&mut h, "r58", "go");
            let t0 = now();
            for t in [17, 34, 51, 120, 250, 450, 700] {
                frame(&mut h, t0 + ms(t));
                assert_eq!(
                    differs_from_a_full_paint(&mut h),
                    SAME,
                    "{what}, the animation at {t} ms"
                );
            }
            assert!(gap_bottom(&h) > 0, "{what}: still held");
            h.scroll("", &finger(ScrollPhase::End, 0.0));
        }
    }
}
