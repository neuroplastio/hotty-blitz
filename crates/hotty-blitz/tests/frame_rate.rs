//! Motion is paced at the display's refresh rate, as the terminal gives it
//! (`Host::set_refresh_rate`): CSS animations and scrollbars fading ask for
//! a frame each frame of the display, at 60 Hz until it is given.

use hotty::Message;
use hotty_blitz::{Config, Host, Metrics, Mods};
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

fn render(h: &mut Host) -> usize {
    let mut drawn = 0;
    h.render_dirty(&mut |_, _, _| drawn += 1);
    drawn
}

const ANIMATED: &str = "<style>@keyframes go{from{background:rgb(255,0,0)}to{background:rgb(0,0,255)}}</style>\
<body style='margin:0'><div style='position:absolute;left:0;top:0;width:50px;height:50px;\
animation:go 1000s linear'></div></body>";

/// Surface `x`, 80×10, whose document is `html`, with `extra` keys on its
/// `a=doc`, placed and drawn.
fn doc(h: &mut Host, extra: &[(&str, &str)], html: &str) {
    let mut pairs = vec![("a", "doc"), ("s", "x")];
    pairs.extend_from_slice(extra);
    h.handle(&cmd(&pairs, html));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "80"), ("r", "10")],
        "",
    ));
    render(h);
}

/// The frames a linear animation asks for over a second, rendering each
/// when it is due. The second sampled is well ahead of the clock, so that
/// rendering time cannot overtake the test's own deadlines.
fn css_frames_in_a_second(h: &mut Host) -> usize {
    let future = h.next_frame().expect("the animation wants frames") + Duration::from_secs(30);
    h.animate(future);
    render(h);
    let start = h.next_frame().expect("the animation wants frames");
    let mut asked = 0;
    let mut t = start;
    while t < start + Duration::from_secs(1) {
        h.animate(t);
        asked += 1;
        assert_eq!(render(h), 1, "each frame asked for draws");
        t = h.next_frame().expect("the animation wants frames");
    }
    asked
}

fn around(got: usize, want: usize) {
    assert!(
        got.abs_diff(want) <= 1,
        "{got} frames asked for, not {want}"
    );
}

#[test]
fn a_css_animation_asks_for_frames_at_the_rate_given() {
    let mut h = host();
    doc(&mut h, &[], ANIMATED);
    around(css_frames_in_a_second(&mut h), 60);
    h.set_refresh_rate(120_000);
    around(css_frames_in_a_second(&mut h), 120);
    h.set_refresh_rate(30_000);
    around(css_frames_in_a_second(&mut h), 30);
    // Unknown again: 60 Hz.
    h.set_refresh_rate(0);
    around(css_frames_in_a_second(&mut h), 60);
}

/// When a wheel turned the root, and the instants frames are asked for at
/// from then until nothing is due, each frame advanced to when it is due.
/// Not rendered: a render paces the next frame from the real clock once it
/// has caught up with these, and a slow build's would.
fn fade_frames(h: &mut Host) -> (Instant, Vec<Instant>) {
    fade_fired(h, |_, t| t)
}

/// As [`fade_frames`], each frame advanced to the instant `fire` gives for
/// it, from when it is due.
fn fade_fired(
    h: &mut Host,
    mut fire: impl FnMut(&mut Host, Instant) -> Instant,
) -> (Instant, Vec<Instant>) {
    let rows: String = (0..20).map(|i| format!("<div>{i}</div>")).collect();
    let html = format!("<style>body{{margin:0}}div{{height:20px}}</style>{rows}");
    doc(h, &[("scroll", "1")], &html);
    let turned = Instant::now();
    assert!(h.wheel("x", 15.0, 10.0, 0.0, 30.0, Mods::default()).taken);
    h.end_gesture();
    render(h);
    let mut due: Vec<Instant> = Vec::new();
    while let Some(t) = h.next_frame() {
        assert!(t < turned + Duration::from_secs(2), "the fade ends");
        // A fade whose next frame stays where it was would ask for it for
        // ever: fail, rather than spin.
        assert!(
            due.last().is_none_or(|l| t > *l),
            "a frame asked for twice at {t:?}"
        );
        assert!(due.len() < 1000, "the fade asks for frames without end");
        let at = fire(h, t);
        h.animate(at);
        due.push(t);
    }
    (turned, due)
}

/// The frames of a fade's 200 ms, which begins 500 ms after the wheel
/// turned (`turned`, a hair before): a frame that the real clock asks for
/// besides, such as the wheel's scroll coming to rest after a slow render,
/// is no frame of the fade.
fn the_fade((turned, frames): (Instant, Vec<Instant>)) -> Vec<Instant> {
    let mut fade = frames
        .into_iter()
        .skip_while(|t| *t < turned + Duration::from_millis(500));
    let Some(first) = fade.next() else {
        return Vec::new();
    };
    std::iter::once(first)
        .chain(fade.take_while(|t| *t <= first + Duration::from_millis(200)))
        .collect()
}

/// The gaps between the frames of a fade.
fn fade_gaps(frames: &[Instant]) -> Vec<Duration> {
    frames.windows(2).map(|w| w[1] - w[0]).collect()
}

#[test]
fn a_scrollbar_fades_at_the_rate_given() {
    for (mhz, hz) in [(0, 60), (60_000, 60), (120_000, 120), (30_000, 30)] {
        let mut h = host();
        h.set_refresh_rate(mhz);
        let frames = the_fade(fade_frames(&mut h));
        let frame = Duration::from_nanos(1_000_000_000_000 / (hz * 1000));
        assert_eq!(h.frame_interval(), frame);
        let gaps = fade_gaps(&frames);
        assert!(!gaps.is_empty(), "the fade takes frames at {hz} Hz");
        assert!(
            gaps.iter().all(|g| *g == frame),
            "every frame of the fade a {hz} Hz frame after the last: {gaps:?}"
        );
        // A fade of 200 ms.
        around(frames.len(), 200 * hz as usize / 1000 + 1);
    }
}

#[test]
fn a_rate_is_sixty_until_given_and_kept_within_reason() {
    let mut h = host();
    let sixty = Duration::from_nanos(1_000_000_000 / 60);
    assert_eq!(h.frame_interval(), sixty);
    h.set_refresh_rate(144_000);
    assert_eq!(h.frame_interval(), Duration::from_nanos(6_944_444));
    // GTK's millihertz, as a monitor gives them.
    h.set_refresh_rate(59_951);
    assert_eq!(h.frame_interval(), Duration::from_nanos(16_680_288));
    h.set_refresh_rate(1_000_000);
    assert_eq!(
        h.frame_interval(),
        Duration::from_nanos(2_777_777),
        "at most 360 Hz"
    );
    h.set_refresh_rate(1_000);
    assert_eq!(
        h.frame_interval(),
        Duration::from_nanos(41_666_666),
        "at least 24 Hz"
    );
    h.set_refresh_rate(0);
    assert_eq!(h.frame_interval(), sixty, "unknown is 60 Hz");
}

#[test]
fn a_rate_holds_for_a_document_replaced_detached_or_made_after_a_reset() {
    let mut h = host();
    h.set_refresh_rate(120_000);
    doc(&mut h, &[], ANIMATED);
    around(css_frames_in_a_second(&mut h), 120);
    // Detached (SPEC §5.5), then the program's again: new documents both.
    doc(&mut h, &[("d", "1")], ANIMATED);
    doc(&mut h, &[], ANIMATED);
    around(css_frames_in_a_second(&mut h), 120);
    // The program's session ends; the next one's surfaces keep the rate.
    h.reset();
    doc(&mut h, &[], ANIMATED);
    around(css_frames_in_a_second(&mut h), 120);
}

#[test]
fn a_rate_changed_mid_fade_paces_the_rest_of_it() {
    let mut h = host();
    // 60 Hz for the fade's first four frames, then 120.
    let mut n = 0;
    let frames = the_fade(fade_fired(&mut h, |h, t| {
        n += 1;
        if n == 4 {
            h.set_refresh_rate(120_000);
        }
        t
    }));
    let gaps = fade_gaps(&frames);
    assert!(gaps.len() > 8, "{gaps:?}");
    let (sixty, one_twenty) = gaps.split_at(3);
    assert!(
        sixty.iter().all(|g| *g == Duration::from_nanos(16_666_666)),
        "{gaps:?}"
    );
    assert!(
        one_twenty
            .iter()
            .all(|g| *g == Duration::from_nanos(8_333_333)),
        "{gaps:?}"
    );
}

/// A terminal's timer, as hottyterm's runs: asked at `asked` for a frame due
/// at `due`, it is armed for whole milliseconds, rounded up as
/// `hotty_host_next_frame` gives them, and fires up to a millisecond after
/// that, as a loop is slow to wake (`jitter`, from 0 to 1).
fn fired(asked: Instant, due: Instant, jitter: f64) -> Instant {
    let ms = due
        .saturating_duration_since(asked)
        .as_nanos()
        .div_ceil(1_000_000) as u64;
    asked + Duration::from_millis(ms) + Duration::from_secs_f64(jitter / 1000.0)
}

/// The same jitter every run: a small linear congruential generator.
fn jitter(seed: &mut u64) -> f64 {
    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    (*seed >> 11) as f64 / (1u64 << 53) as f64
}

/// The mean interval between the frames a linear animation draws over two
/// seconds, each drawn when the terminal's timer fires (`fired`), ahead of
/// the clock as `css_frames_in_a_second` is.
fn css_late_interval(h: &mut Host) -> Duration {
    let future = h.next_frame().expect("the animation wants frames") + Duration::from_secs(30);
    h.animate(future);
    render(h);
    let mut seed = 7;
    let mut asked = future;
    let mut drawn = Vec::new();
    while drawn.len() < 2 || *drawn.last().unwrap() < drawn[0] + Duration::from_secs(2) {
        let due = h.next_frame().expect("the animation wants frames");
        let at = fired(asked, due, jitter(&mut seed));
        h.animate(at);
        assert_eq!(render(h), 1, "each frame asked for draws");
        drawn.push(at);
        asked = at;
    }
    (*drawn.last().unwrap() - drawn[0]) / (drawn.len() as u32 - 1)
}

fn within_a_percent(got: Duration, want: Duration, what: &str) {
    let off = (got.as_secs_f64() / want.as_secs_f64() - 1.0).abs();
    assert!(
        off <= 0.01,
        "{what}: frames {got:?} apart, not {want:?} ({:.1}% off)",
        off * 100.0
    );
}

#[test]
fn a_css_animation_drawn_late_keeps_the_display_rate() {
    for hz in [60u64, 120, 144] {
        let mut h = host();
        h.set_refresh_rate(hz as u32 * 1000);
        doc(&mut h, &[], ANIMATED);
        let want = Duration::from_nanos(1_000_000_000 / hz);
        within_a_percent(css_late_interval(&mut h), want, &format!("{hz} Hz"));
    }
}

#[test]
fn a_scrollbar_fading_late_keeps_the_display_rate() {
    for hz in [60u64, 120, 144] {
        let mut h = host();
        h.set_refresh_rate(hz as u32 * 1000);
        let mut seed = 11;
        let mut asked: Option<Instant> = None;
        let frames = the_fade(fade_fired(&mut h, |_, due| {
            let at = fired(asked.unwrap_or(due), due, jitter(&mut seed));
            asked = Some(at);
            at
        }));
        let want = Duration::from_nanos(1_000_000_000 / hz);
        let mean = (*frames.last().unwrap() - frames[0]) / (frames.len() as u32 - 1);
        within_a_percent(mean, want, &format!("the fade at {hz} Hz"));
    }
}

/// A pointer moving once a frame on the host's own clock, a few
/// milliseconds off the CSS frames' phase and a little early or late each
/// time: each frame its input draws is the frame the animation shows in,
/// so none of the animation's own is asked for between two, and once the
/// pointer stops the animation keeps the display's rate from the last.
#[test]
fn input_once_a_frame_is_the_animations_frame() {
    for hz in [60u64, 120, 144] {
        let mut h = host();
        h.set_refresh_rate(hz as u32 * 1000);
        doc(&mut h, &[], ANIMATED);
        let interval = Duration::from_nanos(1_000_000_000 / hz);
        let future = h.next_frame().expect("the animation wants frames") + Duration::from_secs(30);
        h.animate(future);
        render(&mut h);
        let mut seed = 5;
        let mut at = future + Duration::from_millis(3);
        for _ in 0..200 {
            h.animate(at);
            h.repaint();
            assert_eq!(render(&mut h), 1, "input draws");
            let due = h.next_frame().expect("the animation wants frames");
            assert!(
                due >= at + interval,
                "{hz} Hz: a frame of its own {:?} after input's",
                due - at
            );
            // The next input up to a tenth of a frame early or late.
            at += interval - interval / 10 + interval.mul_f64(jitter(&mut seed) / 5.0);
            if at >= due {
                // Late: the animation's frame came first, on time.
                h.animate(due);
                assert_eq!(render(&mut h), 1, "the frame asked for draws");
            }
        }
        // The pointer stops: frames as asked, at the display's rate.
        let last = at - interval;
        let first = h.next_frame().expect("the animation wants frames");
        assert!(
            first >= last,
            "{hz} Hz: the animation's frame before the last input's"
        );
        let mut css = vec![first];
        let mut asked = first;
        while css.len() < 2 || *css.last().unwrap() < css[0] + Duration::from_secs(2) {
            let due = h.next_frame().expect("the animation wants frames");
            let at = fired(asked, due, jitter(&mut seed));
            h.animate(at);
            assert_eq!(render(&mut h), 1, "each frame asked for draws");
            css.push(at);
            asked = at;
        }
        let mean = (*css.last().unwrap() - css[1]) / (css.len() as u32 - 2);
        within_a_percent(mean, interval, &format!("{hz} Hz after input"));
    }
}
