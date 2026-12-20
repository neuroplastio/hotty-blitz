//! Infinite CSS animations played from memory: once a loop has been seen
//! through its period, its frames are what a full paint at the same moment
//! paints. Time is driven ahead of the clock (`Host::animate` moves a
//! surface's time forward only), so every frame is at a known moment.

mod common;

use hotty::Message;
use hotty_blitz::{Config, Host, Metrics};
use std::time::{Duration, Instant};

/// How far ahead of the clock the frames are: further than any run takes,
/// so that a resolve never takes the clock's time instead.
const AHEAD: Duration = Duration::from_secs(3600);

fn cmd(pairs: &[(&str, &str)], payload: &str) -> Message {
    Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
}

fn host() -> Host {
    let mut h = Host::new(Config {
        metrics: Metrics {
            cell_w: 10,
            cell_h: 20,
            scale: 2.0,
        },
        ..Config::default()
    });
    h.set_refresh_rate(60_000);
    h
}

fn render(h: &mut Host) -> Vec<hotty_blitz::Damage> {
    let mut out = Vec::new();
    h.render_dirty(&mut |_, _, d| out.push(d.clone()));
    out
}

const STYLE: &str = "<style>
  body{margin:0;font:14px sans-serif;background:#1b1b1f;color:#ddd}
  .bar{display:flex;gap:8px;align-items:center;padding:6px 8px}
  @keyframes p{0%,100%{opacity:1}50%{opacity:.3}}
  @keyframes r{to{transform:rotate(360deg)}}
  @keyframes f{50%{opacity:.1}}
  @keyframes grow{50%{width:120px}}
  .dot{width:10px;height:10px;border-radius:50%;background:#6c6;animation:p 400ms ease-in-out infinite}
  .spin{display:inline-flex}.spin>svg{animation:r 400ms linear infinite}
  .t i{display:inline-block;width:5px;height:5px;border-radius:50%;background:currentColor;opacity:.35;margin-left:4px}
  .d1{animation:p 400ms linear infinite}.d2{animation:p 400ms linear infinite .1s}.d3{animation:p 400ms linear infinite .2s}
  .mini{position:relative;height:120px;margin:8px;border:1px solid #555}
  .tint{position:absolute;top:0;right:0;bottom:0;left:0;background:#48f;opacity:.35;animation:f 800ms ease-in-out infinite}
  .tint ~ *{position:relative}
  .grow{height:10px;width:20px;background:#c66;animation:grow 400ms linear infinite}
  .s2{animation:p 400ms linear infinite .3s}.s3{animation:p 400ms linear infinite .6s}
  .fast{margin:0 24px}.fast>svg{width:48px;height:48px;animation-duration:350ms}
  .orbit{width:8px;height:8px;margin:0 14px;background:#6c6;box-shadow:12px 0 0 #c66;animation:r 400ms linear infinite}
</style>";

const SPIN: &str = "<span class=spin><svg width=16 height=16 viewBox='0 0 16 16'><circle cx=8 cy=8 r=6 stroke='#6af' stroke-width=2 fill=none stroke-dasharray='24 14'/></svg></span>";

/// Plays `body` for five periods of `period` and returns how many frames
/// came from memory; every frame of the last of them is checked against a
/// full paint at the same moment, one period later.
fn plays_as_painted(body: &str, cols: &str, rows: &str, period: Duration) -> u64 {
    plays_as_painted_from(body, cols, rows, period, AHEAD)
}

/// As `plays_as_painted`, the first frame `ahead` past the document's
/// start.
fn plays_as_painted_from(
    body: &str,
    cols: &str,
    rows: &str,
    period: Duration,
    ahead: Duration,
) -> u64 {
    let mut h = host();
    h.handle(&cmd(&[("a", "doc"), ("s", "x")], &format!("{STYLE}{body}")));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", cols), ("r", rows)],
        "",
    ));
    // Put the first resolve on the synthetic clock too. With zero
    // delay, a slow paint could otherwise let wall time overtake a
    // step and compare two different phases of the animation.
    let start = Instant::now() + AHEAD;
    h.animate(start);
    render(&mut h);
    let fi = h.frame_interval();
    let per = (period.as_secs_f64() / fi.as_secs_f64()).round() as u32;
    let mut t = start + ahead;
    let mut step = |h: &mut Host| {
        t += fi;
        h.animate(t);
        render(h);
        h.frame("x").unwrap().rgba.clone()
    };
    // Seen: two periods, the first to settle.
    for _ in 0..2 * per {
        step(&mut h);
    }
    let before = h.loop_frames("x");
    // From memory for three periods, nothing resolved: the first paint
    // after must find the animation where the clock is, not iterations
    // behind.
    let kept: Vec<Vec<u8>> = (0..3 * per)
        .map(|_| step(&mut h))
        .skip(2 * per as usize)
        .collect();
    let from_memory = h.loop_frames("x") - before;
    // Each painted whole, one period on.
    let w = h.frame("x").unwrap().width as usize;
    for (k, kept) in kept.iter().enumerate() {
        h.repaint();
        let painted = step(&mut h);
        let worst = kept
            .iter()
            .zip(&painted)
            .enumerate()
            .map(|(i, (a, b))| ((*a as i32 - *b as i32).abs(), i))
            .max()
            .unwrap();
        assert!(
            worst.0 <= 3,
            "frame {k}: {} off at pixel ({}, {}) channel {}",
            worst.0,
            worst.1 / 4 % w,
            worst.1 / 4 / w,
            worst.1 % 4,
        );
    }
    from_memory
}

#[test]
fn a_pulsing_dot_plays_from_memory() {
    let n = plays_as_painted(
        "<div class=bar><span class=dot></span><span>agent working</span></div>",
        "30",
        "2",
        Duration::from_millis(400),
    );
    assert!(n >= 20, "{n} frames from memory");
}

#[test]
fn a_pseudo_elements_pulse_plays_from_memory() {
    // The animation is the `::after`'s: the element it belongs to is the
    // one restyled, with no animation of its own.
    let n = plays_as_painted(
        "<style>.pd{display:inline-block;position:relative;width:10px;height:10px}\
         .pd::after{content:'';position:absolute;inset:0;border-radius:50%;background:#6c6;\
         animation:p 400ms ease-in-out infinite}</style>\
         <div class=bar><span class=pd></span><span>agent working</span></div>",
        "30",
        "2",
        Duration::from_millis(400),
    );
    assert!(n >= 20, "{n} frames from memory");
}

#[test]
fn a_spinner_plays_from_memory() {
    let n = plays_as_painted(
        &format!("<div class=bar>{SPIN}<span>building</span></div>"),
        "30",
        "2",
        Duration::from_millis(400),
    );
    assert!(n >= 20, "{n} frames from memory");
}

#[test]
fn typing_dots_with_delays_play_from_memory() {
    let n = plays_as_painted(
        "<div class=bar><span class=t><i class=d1></i><i class=d2></i><i class=d3></i></span><span>typing</span></div>",
        "30",
        "2",
        Duration::from_millis(400),
    );
    assert!(n >= 20, "{n} frames from memory");
}

#[test]
fn delayed_loops_play_from_memory_once_all_have_started() {
    // From the document's start: the later dots start while the first is
    // watched, which stops that watch.
    let n = plays_as_painted_from(
        "<div class=bar><span class=t><i class=d1></i><i class=s2></i><i class=s3></i></span><span>typing</span></div>",
        "30",
        "2",
        Duration::from_millis(1200),
        Duration::ZERO,
    );
    assert!(n >= 60, "{n} frames from memory");
}

#[test]
fn a_large_fade_under_text_plays_as_a_blend() {
    // Too large to keep each frame: the two ends are blended, under the
    // text painted after it.
    let minis: String = (0..3)
        .map(|i| {
            format!("<div class=mini><div class=tint></div><b>pane {i}</b><p>output line</p></div>")
        })
        .collect();
    let n = plays_as_painted(&minis, "40", "20", Duration::from_millis(800));
    assert!(n >= 40, "{n} frames from memory");
}

#[test]
fn loops_side_by_side_play_each_its_own_period() {
    // A dot beside a spinner, nearer than the damage tracker merges: kept
    // as one, their common period (2.8 s) would not fit the budget.
    let n = plays_as_painted(
        &format!(
            "<div class=bar><span class=dot></span><span class=\"spin fast\">{}</span><span>working</span></div>",
            &SPIN[SPIN.find('>').unwrap() + 1..SPIN.rfind('<').unwrap()]
        ),
        "40",
        "8",
        Duration::from_millis(2800),
    );
    assert!(n >= 300, "{n} frames from memory");
}

#[test]
fn a_loop_whose_shadow_reaches_past_its_box_plays_as_painted() {
    // Kept or painted, as the phase its first frame lands at rounds the
    // shadow's ink: either way each frame is as painted.
    plays_as_painted(
        "<div class=bar><span class=orbit></span><span>agent working</span></div>",
        "30",
        "2",
        Duration::from_millis(400),
    );
}

#[test]
fn an_animation_that_moves_layout_is_painted() {
    let n = plays_as_painted(
        "<div class=bar><div class=grow></div><span>pushed</span></div>",
        "30",
        "2",
        Duration::from_millis(400),
    );
    assert_eq!(n, 0, "a loop that moves others is not kept");
}

/// A delta: its op, target, key and value.
type Delta<'a> = (&'a str, &'a str, Option<&'a str>, &'a str);

/// Watches `body`'s loops (`period`) until they play from memory, applies
/// `delta`, and plays on for `periods` periods. Returns how many frames of
/// the first period after the delta's own frame came from memory, and of
/// the last. Each frame of the last is checked against a full paint one
/// period on.
fn after_change(
    body: &str,
    cols: &str,
    rows: &str,
    period: Duration,
    delta: Delta,
    periods: u32,
) -> (u64, u64) {
    let mut h = host();
    h.handle(&cmd(&[("a", "doc"), ("s", "x")], &format!("{STYLE}{body}")));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", cols), ("r", rows)],
        "",
    ));
    render(&mut h);
    let fi = h.frame_interval();
    let per = (period.as_secs_f64() / fi.as_secs_f64()).round() as u32;
    let mut t = Instant::now() + AHEAD;
    let mut step = |h: &mut Host| {
        t += fi;
        h.animate(t);
        render(h);
        h.frame("x").unwrap().rgba.clone()
    };
    for _ in 0..3 * per {
        step(&mut h);
    }
    assert!(
        h.loop_frames("x") > 0,
        "the loop plays from memory before the change"
    );
    let (op, target, key, value) = delta;
    h.handle(&common::delta_cmd(
        &[("s", "x")],
        op,
        Some(target),
        key,
        value,
    ));
    let before = h.loop_frames("x");
    step(&mut h);
    assert_eq!(h.loop_frames("x"), before, "the delta's frame is painted");
    let mut counts = Vec::new();
    let mut kept = Vec::new();
    for _ in 0..periods {
        let before = h.loop_frames("x");
        kept = (0..per).map(|_| step(&mut h)).collect();
        counts.push(h.loop_frames("x") - before);
    }
    let w = h.frame("x").unwrap().width as usize;
    for (k, kept) in kept.iter().enumerate() {
        h.repaint();
        let painted = step(&mut h);
        let worst = kept
            .iter()
            .zip(&painted)
            .enumerate()
            .map(|(i, (a, b))| ((*a as i32 - *b as i32).abs(), i))
            .max()
            .unwrap();
        assert!(
            worst.0 <= 3,
            "frame {k}: {} off at pixel ({}, {})",
            worst.0,
            worst.1 / 4 % w,
            worst.1 / 4 / w,
        );
    }
    (counts[0], *counts.last().unwrap())
}

#[test]
fn a_change_beside_the_loop_keeps_it() {
    // The text's damage reaches the dot's region (the tracker merges what
    // is near), but leaves its pixels and elements alone.
    let (first, _) = after_change(
        "<div class=bar><span class=dot></span><span id=s>one</span></div>",
        "30",
        "2",
        Duration::from_millis(400),
        ("text", "s", None, "two, longer"),
        1,
    );
    // All but the frame after the change, which is watched for a
    // transition the change started (it moves only from then).
    assert_eq!(first, 23, "the loop plays on from memory");
}

#[test]
fn a_spinner_keeps_its_frames_through_its_tabs_text() {
    let (first, _) = after_change(
        &format!(
            "<div class=bar id=tab>{SPIN}<span><b>shark</b><br><span id=s>Listing files</span></span></div>"
        ),
        "30",
        "3",
        Duration::from_millis(400),
        ("text", "s", None, "Reading a file"),
        1,
    );
    assert_eq!(first, 23, "the spinner plays on from memory");
}

#[test]
fn a_change_to_what_the_loop_inherits_watches_it_again() {
    let (first, last) = after_change(
        "<div class=bar id=s><span class=dot></span><span>one</span></div>",
        "30",
        "2",
        Duration::from_millis(400),
        ("attr", "s", Some("style"), "background:#334"),
        3,
    );
    assert_eq!(first, 0, "a period is watched first");
    assert!(last > 0, "then it plays from memory");
}

#[test]
fn a_change_inside_the_loop_watches_it_again() {
    let (first, last) = after_change(
        "<div class=bar><span class=spin><svg width=16 height=16 viewBox='0 0 16 16'><circle id=s cx=8 cy=8 r=6 stroke='#6af' stroke-width=2 fill=none stroke-dasharray='24 14'/></svg></span><span>building</span></div>",
        "30",
        "2",
        Duration::from_millis(400),
        ("attr", "s", Some("stroke"), "#c66"),
        3,
    );
    assert_eq!(first, 0, "a period is watched first");
    assert!(last > 0, "then it plays from memory");
}

#[test]
fn a_change_under_the_loop_watches_it_again() {
    // Not an element of the loop's, but its pixels: the loop's do change.
    let (first, last) = after_change(
        "<div class=bar style='position:relative'><i id=s style='position:absolute;left:0;top:0;width:60px;height:26px;background:#333'></i><span class=dot style='position:relative'></span><span style='position:relative'>one</span></div>",
        "30",
        "2",
        Duration::from_millis(400),
        (
            "attr",
            "s",
            Some("style"),
            "position:absolute;left:0;top:0;width:60px;height:26px;background:#933",
        ),
        3,
    );
    assert_eq!(first, 0, "a period is watched first");
    assert!(last > 0, "then it plays from memory");
}

#[test]
fn a_change_over_a_fade_watches_it_again() {
    let minis: String = (0..3)
        .map(|i| format!("<div class=mini><div class=tint></div><b id=s{i}>pane {i}</b><p>output line</p></div>"))
        .collect();
    let (first, last) = after_change(
        &minis,
        "40",
        "20",
        Duration::from_millis(800),
        ("text", "s0", None, "pane zero"),
        3,
    );
    assert!(
        first < 48,
        "{first}: the fade the text is over is watched again"
    );
    assert!(last > 0, "then it plays from memory");
}

#[test]
fn a_transition_beside_the_loop_runs_and_the_loop_plays_on() {
    // The transition is painted to its end (played from memory, it would
    // stand still), and the loop needs no pause after it.
    let (first, last) = after_change(
        "<div class=bar><span class=dot></span><span id=s style='transition:background-color 150ms linear;padding:2px'>one</span></div>",
        "30",
        "2",
        Duration::from_millis(400),
        (
            "attr",
            "s",
            Some("style"),
            "transition:background-color 150ms linear;padding:2px;background-color:#933",
        ),
        2,
    );
    assert!(
        (1..24).contains(&first),
        "{first}: painted while it runs, then from memory"
    );
    assert_eq!(last, 24, "the loop plays from memory once it has run");
}

#[test]
fn a_change_away_from_the_loop_keeps_it() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        &format!(
            "{STYLE}<div class=bar><span class=dot></span></div><div id=s style='margin-left:150px'>one</div>"
        ),
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "60"), ("r", "4")],
        "",
    ));
    render(&mut h);
    let fi = h.frame_interval();
    let per = (0.4 / fi.as_secs_f64()).round() as u32;
    let mut t = Instant::now() + AHEAD;
    let mut step = |h: &mut Host| {
        t += fi;
        h.animate(t);
        render(h);
        h.frame("x").unwrap().rgba.clone()
    };
    for _ in 0..80 {
        step(&mut h);
    }
    assert!(h.loop_frames("x") > 0);
    let before = h.loop_frames("x");
    h.handle(&common::delta_cmd(
        &[("s", "x")],
        "text",
        Some("s"),
        None,
        "two",
    ));
    step(&mut h);
    assert_eq!(h.loop_frames("x"), before, "the delta's frame is painted");
    let kept: Vec<Vec<u8>> = (0..per).map(|_| step(&mut h)).collect();
    assert_eq!(
        h.loop_frames("x") - before,
        u64::from(per - 1),
        "the loop plays on from memory, but for the frame watched for a transition"
    );
    // Each as a full paint one period on paints it, the new text included.
    for (k, kept) in kept.iter().enumerate() {
        h.repaint();
        let painted = step(&mut h);
        let worst = kept
            .iter()
            .zip(&painted)
            .map(|(a, b)| (*a as i32 - *b as i32).abs())
            .max()
            .unwrap();
        assert!(worst <= 3, "frame {k}: {worst} off");
    }
}

/// A loop as the embedder is handed it, copied.
#[derive(Clone)]
struct Played {
    rect: hotty_blitz::Rect,
    period: f64,
    now: f64,
    fade: bool,
    images: Vec<Vec<u8>>,
    at: Vec<f64>,
    index: Vec<u32>,
    weight: Vec<f32>,
}

/// What a render told the embedder, in order: a frame of the surface, or
/// its loops (empty: taken off).
enum Told {
    Frame,
    Loops(Vec<Played>),
}

fn render_told(h: &mut Host) -> Vec<Told> {
    render_taking(h, true)
}

/// As `render_told`, with the embedder taking what it is handed or not.
fn render_taking(h: &mut Host, take: bool) -> Vec<Told> {
    let told = std::cell::RefCell::new(Vec::new());
    h.render_dirty_loops(
        &mut |_, _, _| told.borrow_mut().push(Told::Frame),
        &mut |_, handed| {
            told.borrow_mut().push(Told::Loops(
                handed
                    .iter()
                    .map(|l| Played {
                        rect: l.rect,
                        period: l.period,
                        now: l.now,
                        fade: l.fade,
                        images: l.images.iter().map(|i| i.to_vec()).collect(),
                        at: l.at.clone(),
                        index: l.index.clone(),
                        weight: l.weight.clone(),
                    })
                    .collect(),
            ));
            take
        },
    );
    told.into_inner()
}

/// The surface's frame `dt` seconds after the loops were handed over, as
/// an embedder plays them over `base`, the frame it had.
fn play(base: &[u8], w: usize, loops: &[Played], dt: f64) -> Vec<u8> {
    let mut out = base.to_vec();
    for l in loops {
        let phase = (l.now + dt).rem_euclid(l.period);
        let (rw, rh) = (l.rect.w as usize, l.rect.h as usize);
        let px = |x: usize, y: usize| ((l.rect.y as usize + y) * w + l.rect.x as usize + x) * 4;
        if l.fade {
            let k =
                l.at.partition_point(|&a| a <= phase)
                    .clamp(1, l.at.len() - 1);
            let (a0, a1) = (l.at[k - 1], l.at[k]);
            let u = l.weight[k - 1]
                + (l.weight[k] - l.weight[k - 1]) * ((phase - a0) / (a1 - a0)) as f32;
            for y in 0..rh {
                for x in 0..rw {
                    for c in 0..4 {
                        let i = (y * rw + x) * 4 + c;
                        let (under, over) = (l.images[0][i] as f32, l.images[1][i] as f32);
                        out[px(x, y) + c] = (under + (over - under) * u).round() as u8;
                    }
                }
            }
        } else {
            let k = l.at.partition_point(|&a| a <= phase) - 1;
            let img = &l.images[l.index[k] as usize];
            for y in 0..rh {
                let at = px(0, y);
                out[at..at + rw * 4].copy_from_slice(&img[y * rw * 4..(y + 1) * rw * 4]);
            }
        }
    }
    out
}

/// Hands `body`'s loops over once seen whole, then checks that nothing is
/// drawn or asked for, and that what the embedder plays from them is, for
/// a period of frames, what a full paint at the same moment paints.
fn hands_over_as_painted(body: &str, cols: &str, rows: &str, period: Duration) {
    let mut h = host();
    h.set_hand_over(true);
    h.handle(&cmd(&[("a", "doc"), ("s", "x")], &format!("{STYLE}{body}")));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", cols), ("r", rows)],
        "",
    ));
    render_told(&mut h);
    let fi = h.frame_interval();
    let per = (period.as_secs_f64() / fi.as_secs_f64()).round() as u32;
    let mut t = Instant::now() + AHEAD;
    let mut handed = None;
    for _ in 0..4 * per {
        t += fi;
        h.animate(t);
        for told in render_told(&mut h) {
            match told {
                Told::Loops(l) => {
                    assert!(!l.is_empty(), "nothing was handed over to take off");
                    assert!(handed.is_none(), "handed over twice");
                    handed = Some((l, t));
                }
                Told::Frame => assert!(handed.is_none(), "a frame after the loops went"),
            }
        }
        if handed.is_some() {
            break;
        }
    }
    let (loops, at) = handed.expect("handed over within four periods");
    assert!(
        h.next_frame().is_none(),
        "frames asked for loops the embedder plays"
    );
    let base = h.frame("x").unwrap().rgba.clone();
    let w = h.frame("x").unwrap().width as usize;
    // Two periods on: still nothing drawn here.
    for _ in 0..2 * per {
        t += fi;
        h.animate(t);
        assert!(render_told(&mut h).is_empty());
    }
    // Off: taken off at the next render, with the surface's frame after.
    h.set_hand_over(false);
    t += fi;
    h.animate(t);
    let told = render_told(&mut h);
    assert!(
        matches!(told.as_slice(), [Told::Loops(l), Told::Frame] if l.is_empty()),
        "taken off, then the frame"
    );
    for k in 0..per {
        t += fi;
        h.repaint();
        h.animate(t);
        render_told(&mut h);
        let painted = &h.frame("x").unwrap().rgba;
        let played = play(&base, w, &loops, (t - at).as_secs_f64());
        let worst = played
            .iter()
            .zip(painted)
            .enumerate()
            .map(|(i, (a, b))| ((*a as i32 - *b as i32).abs(), i))
            .max()
            .unwrap();
        assert!(
            worst.0 <= 3,
            "frame {k}: {} off at pixel ({}, {}) channel {}",
            worst.0,
            worst.1 / 4 % w,
            worst.1 / 4 / w,
            worst.1 % 4,
        );
    }
}

#[test]
fn a_pulsing_dot_handed_over_plays_as_painted() {
    hands_over_as_painted(
        "<div class=bar><span class=dot></span><span>agent working</span></div>",
        "30",
        "2",
        Duration::from_millis(400),
    );
}

#[test]
fn a_spinner_handed_over_plays_as_painted() {
    hands_over_as_painted(
        &format!("<div class=bar>{SPIN}<span>building</span></div>"),
        "30",
        "2",
        Duration::from_millis(400),
    );
}

#[test]
fn typing_dots_handed_over_play_as_painted() {
    hands_over_as_painted(
        "<div class=bar><span class=t><i class=d1></i><i class=d2></i><i class=d3></i></span><span>typing</span></div>",
        "30",
        "2",
        Duration::from_millis(400),
    );
}

#[test]
fn a_large_fade_handed_over_plays_as_painted() {
    let minis: String = (0..3)
        .map(|i| {
            format!("<div class=mini><div class=tint></div><b>pane {i}</b><p>output line</p></div>")
        })
        .collect();
    hands_over_as_painted(&minis, "40", "20", Duration::from_millis(800));
}

#[test]
fn a_change_takes_handed_loops_off_before_its_frame() {
    let mut h = host();
    h.set_hand_over(true);
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        &format!("{STYLE}<div class=bar><span class=dot></span><span id=s>one</span></div>"),
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "30"), ("r", "2")],
        "",
    ));
    render_told(&mut h);
    let fi = h.frame_interval();
    let mut t = Instant::now() + AHEAD;
    let mut step = |h: &mut Host| {
        t += fi;
        h.animate(t);
        render_told(h)
    };
    let handed = (0..200).any(|_| {
        step(&mut h)
            .iter()
            .any(|e| matches!(e, Told::Loops(l) if !l.is_empty()))
    });
    assert!(handed, "handed over");
    h.handle(&common::delta_cmd(
        &[("s", "x")],
        "text",
        Some("s"),
        None,
        "two",
    ));
    let told = step(&mut h);
    assert!(
        matches!(told.as_slice(), [Told::Loops(l), Told::Frame] if l.is_empty()),
        "taken off, then the frame"
    );
    // A new document under the same name takes them off too.
    let again = (0..200).any(|_| {
        step(&mut h)
            .iter()
            .any(|e| matches!(e, Told::Loops(l) if !l.is_empty()))
    });
    assert!(again, "handed over again");
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        &format!("{STYLE}<div class=bar><span class=dot></span><span>other</span></div>"),
    ));
    let told = step(&mut h);
    assert!(
        matches!(told.first(), Some(Told::Loops(l)) if l.is_empty()),
        "a new document takes them off first"
    );
}

#[test]
fn loops_the_embedder_does_not_take_play_here() {
    let mut h = host();
    h.set_hand_over(true);
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        &format!("{STYLE}<div class=bar><span class=dot></span><span>agent working</span></div>"),
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "30"), ("r", "2")],
        "",
    ));
    render_told(&mut h);
    let fi = h.frame_interval();
    let mut t = Instant::now() + AHEAD;
    let mut offers = 0;
    for _ in 0..200 {
        t += fi;
        h.animate(t);
        offers += render_taking(&mut h, false)
            .iter()
            .filter(|e| matches!(e, Told::Loops(_)))
            .count();
    }
    assert_eq!(offers, 1, "offered once, not again while nothing changes");
    let before = h.loop_frames("x");
    t += fi;
    h.animate(t);
    let told = render_taking(&mut h, false);
    assert!(
        matches!(told.as_slice(), [Told::Frame]),
        "drawn from memory here"
    );
    assert_eq!(h.loop_frames("x"), before + 1);
    // The whole frame again (the terminal made it a layer): offered again,
    // and taken.
    h.redeliver("x");
    let mut taken = false;
    for _ in 0..200 {
        t += fi;
        h.animate(t);
        if render_told(&mut h)
            .iter()
            .any(|e| matches!(e, Told::Loops(l) if !l.is_empty()))
        {
            taken = true;
            break;
        }
    }
    assert!(taken, "offered again after the whole frame");
    // Asked for the whole frame again while handed over: it ends without
    // a call, and the frame comes whole.
    h.redeliver("x");
    t += fi;
    h.animate(t);
    let told = render_told(&mut h);
    assert!(
        matches!(told.as_slice(), [Told::Frame]),
        "the frame, no take-off"
    );
}
