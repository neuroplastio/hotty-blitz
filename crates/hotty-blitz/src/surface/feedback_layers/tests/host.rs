use super::super::{LayerContent, LayerUpdate};
use super::{
    CAMERA, SURFACE, TILE_INSERTION, WHEEL, assert_hit, assert_moving_damage,
    assert_pixel_tolerance, assert_pixels, canvas, cmd, compose, oracle, placed, promote,
};
use crate::{
    Device, Effect, Frame, Host, Mods, PointerKind, Rect, ScrollInput, ScrollPhase, ScrollUnit,
};
use hotty::Message;
use hotty::host::{Output, Splitter};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const SIZE: (u32, u32) = (400, 240);

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Flat,
    Promote,
    Pose,
    Tiles(Vec<Rect>),
    PatchRuns([Option<Vec<Rect>>; 3]),
}

#[derive(Default)]
struct Presenter {
    change: Option<Change>,
    panes: Option<[super::super::Pane; 2]>,
    decline: bool,
    attempted: bool,
    views: Vec<(u64, u64, [f32; 4])>,
    flat: Vec<u8>,
    images: Option<[Frame; 3]>,
    clip: Option<Rect>,
    origin: (i32, i32),
    offset: (i32, i32),
    generation: u64,
    sequence: u64,
}

fn copy_frame(frame: &Frame) -> Frame {
    Frame {
        width: frame.width,
        height: frame.height,
        rgba: frame.rgba.clone(),
        generation: frame.generation,
        timings: frame.timings,
    }
}

fn patch_frame(retained: &mut Frame, next: &Frame, damage: &[Rect]) {
    if damage.is_empty() {
        *retained = copy_frame(next);
        return;
    }
    assert_eq!((retained.width, retained.height), (next.width, next.height));
    assert_moving_damage(&retained.rgba, next, damage);
    let stride = retained.width as usize * 4;
    for r in damage {
        for y in r.y..r.y + r.h {
            let start = y as usize * stride + r.x as usize * 4;
            let end = start + r.w as usize * 4;
            retained.rgba[start..end].copy_from_slice(&next.rgba[start..end]);
        }
    }
    retained.generation = next.generation;
}

impl Presenter {
    fn layers(&mut self, update: LayerUpdate<'_>) -> bool {
        assert!(self.change.is_none(), "one publication per render");
        let change = match update.content {
            LayerContent::Views { ground, draws, .. } => {
                assert_eq!(ground, [0; 4]);
                self.views = draws
                    .iter()
                    .map(|d| (d.key, d.frame.unwrap().generation, d.dest))
                    .collect();
                Change::Promote
            }
            LayerContent::Promote {
                below,
                moving,
                above,
            } => {
                self.images = Some([below, moving, above].map(copy_frame));
                Change::Promote
            }
            LayerContent::Pose => Change::Pose,
            LayerContent::Tiles { moving, damage } => {
                let [_, retained, _] = self.images.as_mut().unwrap();
                patch_frame(retained, moving, damage);
                Change::Tiles(damage.to_vec())
            }
            LayerContent::PatchRuns(patches) => {
                let retained = self.images.as_mut().unwrap();
                for (retained, patch) in retained.iter_mut().zip(patches) {
                    if let Some((frame, damage)) = patch {
                        patch_frame(retained, frame, damage);
                    }
                }
                Change::PatchRuns(patches.map(|patch| patch.map(|(_, damage)| damage.to_vec())))
            }
        };
        if change != Change::Promote {
            assert_eq!(update.generation, self.generation);
            assert!(update.sequence >= self.sequence);
            assert_eq!(self.clip, Some(update.clip));
            assert_eq!(self.origin, update.origin);
        }
        self.clip = Some(update.clip);
        self.panes = update.panes;
        self.origin = update.origin;
        self.offset = update.offset;
        self.generation = update.generation;
        self.sequence = update.sequence;
        self.change = Some(change);
        true
    }

    fn render(&mut self, host: &mut Host, effects: Vec<Effect>) -> Vec<Message> {
        self.change = None;
        self.attempted = false;
        let mut flat = None;
        let mut output = host.pace(effects);
        host.render_dirty_feedback(
            &mut |name, frame, _| {
                if name == SURFACE {
                    assert!(flat.is_none());
                    flat = Some(frame.rgba.clone());
                }
            },
            &mut |_, _| false,
            Some(&mut |name, update| {
                if name != SURFACE {
                    return false;
                }
                self.attempted = true;
                !self.decline && self.layers(update)
            }),
            &mut |_| {},
        );
        if let Some(flat) = flat {
            assert!(
                self.change.is_none(),
                "a flat frame replaces the split atomically"
            );
            self.change = Some(Change::Flat);
            self.images = None;
            self.flat = flat;
        }
        let owed = host.take_events();
        output.extend(host.pace(owed));
        output.extend(host.flush_held());
        let mut messages = Vec::new();
        let mut splitter = Splitter::with_max(crate::MAX_COMMAND_BYTES);
        for effect in output {
            if let Effect::Reply(bytes) = effect {
                splitter.feed(&bytes, &mut |out| {
                    if let Output::Command(message) = out
                        && message.get("s") == Some(SURFACE)
                    {
                        messages.push(message);
                    }
                });
            }
        }
        messages
    }

    fn matches(&self, full: &Host, context: &str) {
        let expected = full.frame(SURFACE).unwrap();
        if let Some(images) = &self.images {
            let actual = compose(
                images.each_ref(),
                self.clip.unwrap(),
                self.origin,
                self.offset,
                SIZE,
            );
            assert_pixels(&actual, expected, 1, context);
        } else {
            assert_pixels(&self.flat, expected, 0, context);
        }
    }

    fn matches_diagnostic(&self, mut full: Host, context: &str) {
        let fresh = promote(&mut full).expect("freshly rasterized split");
        let images = self.images.as_ref().unwrap();
        assert_pixels(&images[2].rgba, &fresh.backing.above, 0, context);
        let surface = &full.surfaces[SURFACE];
        // The texts that stand on a translucent panel.
        let labels: Vec<_> = ["count", "legend", "flagtext"]
            .into_iter()
            .filter_map(|id| surface.doc.get_element_by_id(id))
            .filter_map(|node| surface.doc.get_client_bounding_rect(node))
            .collect();
        let actual = compose(
            images.each_ref(),
            self.clip.unwrap(),
            self.origin,
            self.offset,
            SIZE,
        );
        assert_pixel_tolerance(
            &actual,
            full.frame(SURFACE).unwrap(),
            |x, y| {
                // Premultiplying the glyphs over the translucent panel first
                // can accumulate a second rounding unit at their edges. The
                // outermost pixel of an edge can keep the panel's alpha, so
                // an edge is what has ink or stands beside it.
                let (x, y) = (x as i32, y as i32);
                let in_label = labels.iter().any(|label| {
                    (label.x - 1.0..label.x + label.width + 1.0).contains(&f64::from(x))
                        && (label.y - 1.0..label.y + label.height + 1.0).contains(&f64::from(y))
                });
                let alpha = |dx: i32, dy: i32| super::pixel(&images[2], x + dx, y + dy)[3];
                let beside_ink =
                    (-1..=1).any(|dy| (-1..=1).any(|dx| (209..=255).contains(&alpha(dx, dy))));
                if in_label && alpha(0, 0) < 255 && beside_ink {
                    2
                } else {
                    1
                }
            },
            context,
        );
    }
}

fn keep_wheel_live(host: &mut Host, at: Instant) {
    // Keep an explicit test gesture live even if a slow debug paint took
    // longer than the wheel-idle interval on a loaded test machine.
    for part in &mut host.surfaces.get_mut(SURFACE).unwrap().feedback.parts {
        if part.wheeled_at.is_some() {
            part.wheeled_at = Some(at);
        }
    }
}

fn wheel(host: &mut Host, phase: ScrollPhase, dx: f64) -> Vec<Effect> {
    keep_wheel_live(host, Instant::now());
    let output = host.scroll(
        SURFACE,
        &ScrollInput {
            device: Device::Touchpad,
            x: 150.0,
            y: 145.0,
            dx,
            precise: true,
            phase,
            unit: ScrollUnit::Pixels,
            ..ScrollInput::default()
        },
    );
    assert!(output.taken);
    output.effects
}

fn answer_delta(host: &mut Host, ops: Value) -> Vec<Effect> {
    let payload = rmp_serde::to_vec_named(&json!({"ops": ops})).unwrap();
    host.handle(&cmd(
        &[("a", "delta"), ("s", SURFACE), ("ack", "99")],
        payload,
    ))
}

fn pointer(host: &mut Host, phase: PointerKind, x: f32, time: u32) -> Vec<Effect> {
    let _stamp = crate::input::stamped(crate::input::Stamp {
        at: Instant::now(),
        time: Some(time),
        pressure: None,
    });
    host.pointer(SURFACE, phase, x, 145.0, Mods::default())
}

#[test]
fn the_held_pan_publishes_pose_tiles_and_an_answer_as_complete_frames() {
    let mut host = oracle(1.0, [0.0; 2], "");
    let mut presenter = Presenter::default();
    presenter.render(&mut host, Vec::new());

    let begin = wheel(&mut host, ScrollPhase::Begin, 8.0);
    presenter.render(&mut host, begin);
    assert_eq!(presenter.change, Some(Change::Promote));
    presenter.matches(&oracle(1.0, [-8.0, 0.0], ""), "promotion");

    let before = presenter.sequence;
    let cpu_work = |host: &Host| {
        let surface = &host.surfaces[SURFACE];
        (surface.resolves, surface.painted, surface.frame.generation)
    };
    let work_before = cpu_work(&host);
    let moved = wheel(&mut host, ScrollPhase::Update, 18.0);
    let heard = presenter.render(&mut host, moved);
    assert_eq!(presenter.change, Some(Change::Pose));
    assert!(presenter.sequence > before);
    assert_eq!(
        cpu_work(&host),
        work_before,
        "covered input and presentation"
    );
    let full = oracle(1.0, [-26.0, 0.0], "");
    presenter.matches(&full, "covered motion");
    assert_hit(&host, &full, (119.0, 85.0), Some("first"));
    assert_hit(&host, &full, (118.0, 52.0), Some("toolbar"));
    let view = heard.iter().find(|m| m.get("e") == Some("view")).unwrap();
    let view: Value = rmp_serde::from_slice(&view.payload).unwrap();
    assert!(view["in"]["sentinel"].is_object());

    let before = presenter.sequence;
    let mut effects = answer_delta(
        &mut host,
        json!([
            {"op": "append", "t": "tiles", "v": TILE_INSERTION}
        ]),
    );
    effects.extend(wheel(&mut host, ScrollPhase::Update, 11.0));
    presenter.render(&mut host, effects);
    assert!(matches!(presenter.change, Some(Change::Tiles(_))));
    assert!(presenter.sequence > before);
    let full = oracle(1.0, [-37.0, 0.0], TILE_INSERTION);
    presenter.matches(&full, "inserted tiles at the latest pose");
    assert_hit(&host, &full, (108.0, 85.0), Some("overlap"));
    assert_hit(&host, &full, (264.25, 158.75), Some("exposed"));

    host.animate(Instant::now() + Duration::from_secs(1));
    let heard = presenter.render(&mut host, Vec::new());
    let end = heard
        .iter()
        .find(|m| m.get("e") == Some("wheelend"))
        .unwrap();
    let end: Value = rmp_serde::from_slice(&end.payload).unwrap();
    assert_eq!(end["translation"], json!([-37.0, 0.0]));
    presenter.matches(&full, "release awaiting the answer");

    let effects = answer_delta(
        &mut host,
        json!([
            {"op": "var", "t": SURFACE, "k": "--canvas-x", "v": "-22"},
            {"op": "attr", "t": "toolbar", "k": "style", "v": "background:#6d241e"}
        ]),
    );
    presenter.render(&mut host, effects);
    assert_eq!(presenter.change, Some(Change::Flat));
    let full = placed(
        1.0,
        &canvas(
            [-22.0, 10.0],
            WHEEL,
            TILE_INSERTION,
            "#toolbar{background:#6d241e}",
        ),
    );
    presenter.matches(&full, "answered final paint");
    assert_hit(&host, &full, (108.0, 85.0), Some("overlap"));
    assert_hit(&host, &full, (118.0, 52.0), Some("toolbar"));
}

#[test]
fn an_uncovered_pose_replaces_the_split_in_one_full_frame() {
    let mut host = placed(1.0, &canvas(CAMERA, WHEEL, "", ""));
    let mut presenter = Presenter::default();
    presenter.render(&mut host, Vec::new());
    let moved = wheel(&mut host, ScrollPhase::Begin, 8.0);
    presenter.render(&mut host, moved);
    assert_eq!(presenter.change, Some(Change::Promote));

    let jump = wheel(&mut host, ScrollPhase::Update, 1500.0);
    presenter.render(&mut host, jump);
    assert_eq!(presenter.change, Some(Change::Flat));
    presenter.matches(&oracle(1.0, [-1508.0, 0.0], ""), "margin miss");
}

#[test]
fn a_declined_pose_is_replaced_by_a_complete_full_frame() {
    let mut host = oracle(1.0, [0.0; 2], "");
    let mut presenter = Presenter::default();
    presenter.render(&mut host, Vec::new());
    let moved = wheel(&mut host, ScrollPhase::Begin, 8.0);
    presenter.render(&mut host, moved);
    assert_eq!(presenter.change, Some(Change::Promote));

    presenter.decline = true;
    let moved = wheel(&mut host, ScrollPhase::Update, 18.0);
    presenter.render(&mut host, moved);
    assert!(presenter.attempted);
    assert_eq!(presenter.change, Some(Change::Flat));
    presenter.matches(&oracle(1.0, [-26.0, 0.0], ""), "callback decline");
}

#[test]
fn the_drag_keeps_new_tiles_visible_when_the_coasts_rest_is_answered() {
    let html = canvas(CAMERA, WHEEL, "", "")
        .replace("data-on='wheel wheelend'", "data-on='drag wheel wheelend'")
        .replace("data-release=stay", "data-release='coast(fast)'");
    let mut host = placed(1.0, &html);
    let mut presenter = Presenter::default();
    presenter.render(&mut host, Vec::new());

    let down = pointer(&mut host, PointerKind::Down, 160.0, 1000);
    presenter.render(&mut host, down);
    assert_eq!(presenter.change, Some(Change::Promote));
    let moved = pointer(&mut host, PointerKind::Move, 152.0, 1020);
    presenter.render(&mut host, moved);
    assert_eq!(presenter.change, Some(Change::Pose));
    presenter.matches(&oracle(1.0, [-8.0, 0.0], ""), "before sentinel entry");

    // At release, the velocity window goes back to this sample. Its
    // position gives the coast another 20 CSS pixels before it rests.
    let rate = 0.99_f64;
    let end_x = 123.0;
    let velocity_reference_x = end_x + (20.0 * -rate.ln() * 100.0) as f32;
    let moved = pointer(&mut host, PointerKind::Move, velocity_reference_x, 1040);
    let heard = presenter.render(&mut host, moved);
    let view = heard.iter().find(|m| m.get("e") == Some("view")).unwrap();
    let view: Value = rmp_serde::from_slice(&view.payload).unwrap();
    assert!(view["in"]["sentinel"].is_object());
    let before_insert = f64::from(velocity_reference_x - 160.0).round();
    presenter.matches(&oracle(1.0, [before_insert, 0.0], ""), "sentinel entry");

    let mut effects = answer_delta(
        &mut host,
        json!([
            {"op": "append", "t": "tiles", "v": TILE_INSERTION}
        ]),
    );
    effects.extend(pointer(&mut host, PointerKind::Move, end_x, 1060));
    presenter.render(&mut host, effects);
    assert!(matches!(presenter.change, Some(Change::Tiles(_))));
    let full = oracle(1.0, [-37.0, 0.0], TILE_INSERTION);
    presenter.matches(&full, "dragged tiles at the current pose");
    assert_hit(&host, &full, (108.0, 85.0), Some("overlap"));
    assert_hit(&host, &full, (264.25, 158.75), Some("exposed"));

    let up = pointer(&mut host, PointerKind::Up, end_x, 1140);
    let start = Instant::now() + Duration::from_secs(60);
    let part = &mut host.surfaces.get_mut(SURFACE).unwrap().feedback.parts[0];
    assert!((part.rest.unwrap()[0] + 57.0).abs() < 0.001);
    // Keep the coast at its release pose until the program's answer. The
    // regular animation path below then advances it the rest of the way.
    part.coast.as_mut().unwrap().start = start;
    let heard = presenter.render(&mut host, up);
    let end = heard
        .iter()
        .find(|m| m.get("e") == Some("dragend"))
        .unwrap();
    let end: Value = rmp_serde::from_slice(&end.payload).unwrap();
    assert_eq!(end["translation"], json!([-37.0, 0.0]));
    presenter.matches(&full, "coast waiting for its answer");

    let answer = answer_delta(
        &mut host,
        json!([
            {"op": "var", "t": SURFACE, "k": "--canvas-x", "v": "-42"},
            {"op": "attr", "t": "toolbar", "k": "style", "v": "background:#6d241e"}
        ]),
    );
    presenter.render(&mut host, answer);
    assert_eq!(presenter.change, Some(Change::Flat));
    let compare = |camera_x| {
        placed(
            1.0,
            &canvas(
                [camera_x, 10.0],
                WHEEL,
                TILE_INSERTION,
                "#toolbar{background:#6d241e}",
            ),
        )
    };
    let full = compare(-22.0);
    presenter.matches(
        &full,
        "answer changes toolbar while rebasing the same coast pose",
    );
    assert_hit(&host, &full, (108.0, 85.0), Some("overlap"));
    assert_hit(&host, &full, (118.0, 52.0), Some("toolbar"));
    let parts = &host.surfaces[SURFACE].feedback.parts;
    assert_eq!(parts.len(), 1);
    assert!(parts[0].coast.is_some());
    assert_eq!(parts[0].committed, parts[0].rest.unwrap());

    host.animate(start + Duration::from_secs(1));
    presenter.render(&mut host, Vec::new());
    assert_eq!(presenter.change, Some(Change::Flat));
    assert!(host.surfaces[SURFACE].feedback.parts.is_empty());
    let full = compare(-42.0);
    presenter.matches(&full, "coast at the committed rest");
    assert_hit(&host, &full, (88.0, 85.0), Some("overlap"));
    assert_hit(&host, &full, (244.25, 158.75), Some("exposed"));
}

const DIAGNOSTIC_CSS: &str = "#traffic{position:absolute;right:9px;bottom:15px;z-index:8;\
    width:88px;height:53px;color:#234;background:#cbe9ded0;pointer-events:none;\
    font:12px sans-serif;padding:4px} #traffic svg{display:block}";

type Diagnostic<'a> = (&'a str, &'a str, &'a str);
const FIRST: Diagnostic<'_> = ("20 fps", "0,12 16,10 25,8 42,6", "collecting");
const SECOND: Diagnostic<'_> = ("85 fps", "0,12 16,3 25,12 42,1", "working");
const THIRD: Diagnostic<'_> = ("144 fps", "0,8 16,4 25,8 42,12", "held");

fn diagnostic(travel: f64, tiles: &str, (text, points, legend): Diagnostic<'_>) -> Host {
    let mut html = canvas(
        [CAMERA[0] + travel, CAMERA[1]],
        WHEEL,
        tiles,
        DIAGNOSTIC_CSS,
    );
    html.push_str(&format!(
        "<aside id=traffic><span id=count>{text}</span>\
            <svg width=45 height=15><polyline id=plot points='{points}' fill='none' stroke='green' stroke-width='2' /></svg>\
            <div id=legend><span>{legend}</span></div></aside>"
    ));
    placed(1.0, &html)
}

fn diagnostic_ops((text, points, legend): Diagnostic<'_>) -> Value {
    json!([
        {"op":"text", "t":"count", "v":text},
        {"op":"attr", "t":"plot", "k":"points", "v":points},
        {"op":"inner", "t":"legend", "v":format!("<span>{legend}</span>")}
    ])
}

fn hold_raster(
    host: &mut Host,
) -> (
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<()>,
    std::sync::mpsc::Receiver<()>,
) {
    let (start_tx, started) = std::sync::mpsc::channel();
    let (resume, resume_rx) = std::sync::mpsc::channel();
    let (done_tx, finished) = std::sync::mpsc::channel();
    host.surfaces
        .get_mut(SURFACE)
        .unwrap()
        .layers
        .scene
        .as_mut()
        .unwrap()
        .raster_gate = Some(super::super::paint::RasterGate {
        started: start_tx,
        resume: resume_rx,
        finished: done_tx,
    });
    (started, resume, finished)
}

fn wait_for_raster(host: &Host) {
    let until = Instant::now() + Duration::from_secs(3);
    while !host.surfaces[SURFACE].feedback_done() {
        assert!(Instant::now() < until, "stationary raster should return");
        std::thread::yield_now();
    }
    assert!(host.has_dirty());
    assert!(host.next_frame().is_some_and(|t| t <= Instant::now()));
}

#[test]
fn diagnostic_raster_leaves_pose_live_and_cannot_outlive_the_answer() {
    let mut host = diagnostic(0.0, "", FIRST);
    let mut presenter = Presenter::default();
    // The test controls worker completion and the camera answer. Do not let
    // the real-time wheel idle interval release the fixture while they wait.
    let keep_held =
        |host: &mut Host| keep_wheel_live(host, Instant::now() + Duration::from_secs(30));
    presenter.render(&mut host, Vec::new());
    let begin = wheel(&mut host, ScrollPhase::Begin, 8.0);
    keep_held(&mut host);
    presenter.render(&mut host, begin);
    assert_eq!(presenter.change, Some(Change::Promote));
    let generation = presenter.generation;
    let above = presenter.images.as_ref().unwrap()[2].rgba.clone();

    let (started, resume, finished) = hold_raster(&mut host);
    let effects = answer_delta(&mut host, diagnostic_ops(SECOND));
    presenter.render(&mut host, effects);
    assert_eq!(presenter.change, None);
    started
        .recv_timeout(Duration::from_secs(3))
        .expect("stationary raster should run away");
    let moved = wheel(&mut host, ScrollPhase::Update, 18.0);
    keep_held(&mut host);
    presenter.render(&mut host, moved);
    assert_eq!(presenter.change, Some(Change::Pose));
    assert_eq!(presenter.generation, generation);
    assert_eq!(presenter.images.as_ref().unwrap()[2].rgba, above);
    presenter.matches(
        &diagnostic(-26.0, "", FIRST),
        "pose while the old overlay remains visible",
    );
    let pose = presenter.offset;
    let effects = answer_delta(&mut host, diagnostic_ops(THIRD));
    presenter.render(&mut host, effects);
    assert_eq!(presenter.change, None);

    resume.send(()).unwrap();
    finished.recv_timeout(Duration::from_secs(3)).unwrap();
    wait_for_raster(&host);
    presenter.render(&mut host, Vec::new());
    assert!(
        matches!(
            presenter.change,
            Some(Change::PatchRuns([None, None, Some(_)]))
        ),
        "the older raster is shown though a newer delta waits"
    );
    assert_eq!(presenter.offset, pose);
    presenter.matches_diagnostic(
        diagnostic(-26.0, "", SECOND),
        "the superseded raster at the latest pose",
    );
    wait_for_raster(&host);
    presenter.render(&mut host, Vec::new());
    assert!(matches!(
        presenter.change,
        Some(Change::PatchRuns([None, None, Some(_)]))
    ));
    assert_eq!(presenter.offset, pose);
    assert_eq!(presenter.generation, generation);
    let updated_above = &presenter.images.as_ref().unwrap()[2].rgba;
    assert!(
        updated_above
            .chunks_exact(4)
            .zip(above.chunks_exact(4))
            .any(|(after, before)| after == [0, 128, 0, 255] && after != before),
        "the updated polyline paints pixels the old one did not"
    );
    presenter.matches_diagnostic(
        diagnostic(-26.0, "", THIRD),
        "stationary damage at latest pose",
    );

    let (started, resume, finished) = hold_raster(&mut host);
    let effects = answer_delta(&mut host, diagnostic_ops(FIRST));
    presenter.render(&mut host, effects);
    started.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(host.surfaces[SURFACE].has_feedback_scene());
    let answer = answer_delta(
        &mut host,
        json!([
            {"op":"var", "t":SURFACE, "k":"--canvas-x", "v":"10"}
        ]),
    );
    presenter.render(&mut host, answer);
    assert_eq!(presenter.change, Some(Change::Flat));
    presenter.matches(
        &diagnostic(-31.0, "", FIRST),
        "flat answer includes the pending diagnostic update",
    );
    resume.send(()).unwrap();
    finished.recv_timeout(Duration::from_secs(3)).unwrap();
    presenter.render(&mut host, Vec::new());
    assert_eq!(
        presenter.change, None,
        "no late work belongs to the answered generation"
    );
    assert!(!host.surfaces[SURFACE].has_feedback_scene());
}

#[test]
fn moving_and_stationary_damage_share_one_publication() {
    let mut host = diagnostic(0.0, "", FIRST);
    let mut presenter = Presenter::default();
    presenter.render(&mut host, Vec::new());
    let begin = wheel(&mut host, ScrollPhase::Begin, 8.0);
    presenter.render(&mut host, begin);
    assert_eq!(presenter.change, Some(Change::Promote));
    let generation = presenter.generation;
    let mut ops = diagnostic_ops(SECOND);
    ops.as_array_mut()
        .unwrap()
        .push(json!({"op":"append", "t":"tiles", "v":TILE_INSERTION}));
    let mut effects = answer_delta(&mut host, ops);
    effects.extend(wheel(&mut host, ScrollPhase::Update, 18.0));
    presenter.render(&mut host, effects);
    assert!(matches!(
        presenter.change,
        Some(Change::PatchRuns([None, Some(_), Some(_)]))
    ));
    assert_eq!(presenter.generation, generation);
    presenter.matches_diagnostic(
        diagnostic(-26.0, TILE_INSERTION, SECOND),
        "mixed damage at latest pose",
    );
}

#[test]
fn a_reflected_ancestor_retires_device_axis_motion() {
    let mut host = diagnostic(0.0, "", FIRST);
    let mut presenter = Presenter::default();
    presenter.render(&mut host, Vec::new());
    let begin = wheel(&mut host, ScrollPhase::Begin, 8.0);
    presenter.render(&mut host, begin);
    assert_eq!(presenter.change, Some(Change::Promote));
    let change = answer_delta(
        &mut host,
        json!([
            {"op":"attr", "t":"shell", "k":"style", "v":"transform:scaleX(-1)"}
        ]),
    );
    presenter.render(&mut host, change);
    assert_eq!(presenter.change, Some(Change::Flat));
    assert!(!host.surfaces[SURFACE].has_feedback_scene());
}

#[test]
fn pane_pair_reuses_pixels_and_falls_back_atomically() {
    let doc = "<style>body{margin:0;background:white}div{position:absolute;inset:0;overflow:hidden}#a{background:red}#b{background:blue}</style><div id=a></div><div id=b></div>";
    let mut host = placed(2., doc);
    host.pane_layers = true;
    let mut screen = Presenter::default();
    screen.render(&mut host, vec![]);
    let mut step = |screen: &mut Presenter, dy: f32, extra: &str| {
        let effects = answer_delta(
            &mut host,
            json!([
                {"op":"attr","t":"a","k":"style","v":format!("transform:translateY({dy}px);{extra}")},
                {"op":"attr","t":"b","k":"style","v":format!("transform:translateY({}px)",dy-240.)}
            ]),
        );
        screen.render(&mut host, effects);
        screen.change.take()
    };
    assert_eq!(step(&mut screen, 20., ""), Some(Change::Promote));
    assert_eq!(step(&mut screen, 100.25, ""), Some(Change::Pose));
    assert_eq!(screen.panes.unwrap().map(|p| p.y), [200.5, -279.5]);
    assert_eq!(step(&mut screen, 10., ""), Some(Change::Pose));
    assert_eq!(
        step(&mut screen, 30., "background:green"),
        Some(Change::Flat)
    );
    assert_eq!(step(&mut screen, 35., ""), Some(Change::Promote));
    screen.decline = true;
    assert_eq!(step(&mut screen, 40., ""), Some(Change::Flat));
    assert!(screen.attempted);
    assert_eq!(&screen.flat[0..4], &[0, 0, 255, 255]);
    assert_eq!(&screen.flat[800 * 4 * 81..][..4], &[255, 0, 0, 255]);
}

#[test]
fn panes_restore_hit_geometry_and_flat_pixels() {
    let doc = "<style>body{margin:0}div{position:absolute;inset:0;overflow:hidden}#a{background:red}#b{background:blue}</style><div id=a></div><div id=b></div>";
    let changes = json!([
        {"op":"attr","t":"a","k":"style","v":"transform:translateX(-150px)"},
        {"op":"attr","t":"b","k":"style","v":"transform:translateX(250px)"}
    ]);
    let mut full = placed(1., doc);
    let mut flat = Presenter::default();
    let effects = answer_delta(&mut full, changes.clone());
    flat.render(&mut full, effects);
    assert!(!flat.attempted);
    let mut layered = placed(1., doc);
    layered.pane_layers = true;
    let mut presenter = Presenter::default();
    let effects = answer_delta(&mut layered, changes.clone());
    presenter.render(&mut layered, effects);
    assert_eq!(presenter.change, Some(Change::Promote));
    assert_hit(&layered, &full, (249., 100.), Some("a"));
    assert_hit(&layered, &full, (251., 100.), Some("b"));
    layered.redeliver(SURFACE);
    presenter.render(&mut layered, vec![]);
    assert_eq!(presenter.change, Some(Change::Flat));
    assert_eq!(presenter.flat, flat.flat);

    for extra in [
        "#a{overflow:visible}",
        "#b{width:50%}",
        "body{opacity:0.5}",
        "aside{position:absolute;inset:0;z-index:2;background:yellow}",
    ] {
        let mut host = placed(1., &format!("{doc}<aside></aside><style>{extra}</style>"));
        host.pane_layers = true;
        let effects = answer_delta(&mut host, changes.clone());
        presenter.render(&mut host, effects);
        assert_eq!(presenter.change, Some(Change::Flat), "{extra}");
        assert!(!presenter.attempted, "{extra}");
    }
}

const ATLAS: &str = r#"<style>body{margin:0}#port,#grid{position:absolute;inset:0;overflow:hidden}#grid{background:radial-gradient(circle,#777 1px,transparent 1.5px) 0 0/24px 24px}#scene{position:absolute;left:0;top:0;width:800px;height:300px;transform-origin:0 0}#card{width:80px;height:60px;background:red}#bar{position:absolute;bottom:0;background:#ccc}</style><div id=port><div id=grid></div><div id=scene><div id=card></div></div></div><div id=bar>text</div>"#;

fn camera_ops(x: f32, zoom: f32) -> Value {
    json!([
        {"op":"attr","t":"scene","k":"style","v":format!("transform:translate({x}px,10px) scale({zoom})")},
        {"op":"attr","t":"grid","k":"style","v":format!("background-position:{x}px 0")},
        {"op":"inner","t":"bar","v":format!("{zoom}")}
    ])
}

#[test]
fn camera_reuses_tiles_reverses_then_settles_at_exact_scale() {
    let mut host = placed(2., ATLAS);
    let mut full = placed(2., ATLAS);
    host.scene_layers = true;
    host.pane_layers = true;
    let mut screen = Presenter::default();
    let mut oracle = Presenter::default();
    let mut generation = None;
    for (x, k) in [(12., 1.), (60.25, 1.25), (18., 0.875)] {
        let ops = camera_ops(x, k);
        let effects = answer_delta(&mut host, ops.clone());
        screen.render(&mut host, effects);
        let effects = answer_delta(&mut full, ops);
        oracle.render(&mut full, effects);
        assert_eq!(screen.change, Some(Change::Promote));
        assert_eq!(
            *generation.get_or_insert(screen.generation),
            screen.generation
        );
        assert!(screen.views.iter().filter(|(key, _, _)| *key == 1).count() > 1);
        assert!(
            screen
                .views
                .iter()
                .any(|(key, rev, _)| *key >= 5 && *rev == 1)
        );
        assert_hit(&host, &full, (x + 15., 20.), Some("card"));
    }
    let due = host.surfaces[SURFACE].camera_due().unwrap();
    host.animate(due);
    screen.render(&mut host, vec![]);
    assert_eq!(screen.change, Some(Change::Flat));
    assert_eq!(screen.flat, oracle.flat);
    assert!(host.surfaces[SURFACE].camera_due().is_none());
}

#[test]
fn camera_content_change_and_rejection_are_atomic() {
    let mut host = placed(1., ATLAS);
    host.scene_layers = true;
    host.pane_layers = true;
    let mut screen = Presenter::default();
    for (i, color) in ["red", "blue", "green"].into_iter().enumerate() {
        let mut ops = camera_ops(10. + i as f32, 1.);
        ops.as_array_mut()
            .unwrap()
            .push(json!({"op":"attr","t":"card","k":"style","v":format!("background:{color}")}));
        let effects = answer_delta(&mut host, ops);
        screen.decline = i == 2;
        screen.render(&mut host, effects);
        assert!(screen.attempted);
        if i < 2 {
            assert_eq!(screen.change, Some(Change::Promote));
            assert!(
                screen
                    .views
                    .iter()
                    .any(|(key, rev, _)| *key >= 5 && *rev == i as u64 + 1)
            );
        }
    }
    assert_eq!(screen.change, Some(Change::Flat));
    assert_eq!(
        screen.flat.as_chunks::<4>().0[400 * 20 + 20],
        [0, 128, 0, 255]
    );
    assert!(host.surfaces[SURFACE].camera_due().is_none());
}

/// A delta inside a synchronized update that changes a layout too, as the
/// stream hands it over: the update's number at its end.
fn update_delta(host: &mut Host, ops: Value) -> (u64, Vec<Effect>) {
    let payload = rmp_serde::to_vec_named(&json!({"ops": ops})).unwrap();
    let control: hotty::Control = [("a", "delta"), ("s", SURFACE), ("ack", "99")]
        .into_iter()
        .collect();
    host.inlet.lock().set_updating(true);
    host.inlet.lock().moved();
    let mut effects = Vec::new();
    for body in hotty::encode(&control, &payload)
        .split("\x1b\\")
        .filter(|b| !b.is_empty())
    {
        let body = body.strip_prefix("\x1b]7279;").unwrap().as_bytes();
        let m = host.inlet.lock().feed(body);
        if let Some(m) = m {
            effects.extend(host.handle(&m));
        }
    }
    (host.inlet.lock().set_updating(false), effects)
}

/// A surface that the embedder composes from layers (a pair of panes, a
/// camera) gives its picture without a frame. The update that it shows is
/// over then, though the surface changes again before the terminal asks.
#[test]
fn an_update_shown_through_panes_or_a_camera_is_not_owed_when_the_surface_changes_again() {
    let panes = "<style>body{margin:0;background:white}div{position:absolute;inset:0;overflow:hidden}#a{background:red}#b{background:blue}</style><div id=a></div><div id=b></div>";
    let pane_ops = |dy: f32| {
        json!([
            {"op":"attr","t":"a","k":"style","v":format!("transform:translateY({dy}px)")},
            {"op":"attr","t":"b","k":"style","v":format!("transform:translateY({}px)",dy-240.)}
        ])
    };
    let camera = |x: f32| camera_ops(x, 1.);
    let cases: [(&str, &str, bool, &dyn Fn(f32) -> Value, Change); 2] = [
        ("panes", panes, false, &pane_ops, Change::Pose),
        ("camera", ATLAS, true, &camera, Change::Promote),
    ];
    for (what, doc, scene_layers, ops, shown) in cases {
        let mut host = placed(2., doc);
        host.pane_layers = true;
        host.scene_layers = scene_layers;
        let mut screen = Presenter::default();
        screen.render(&mut host, vec![]);
        let effects = answer_delta(&mut host, ops(20.));
        screen.render(&mut host, effects);
        assert_eq!(screen.change.take(), Some(Change::Promote), "{what}");
        let (number, effects) = update_delta(&mut host, ops(30.));
        assert_eq!(host.update_owed(0).map(|(n, _)| n), Some(number), "{what}");
        screen.render(&mut host, effects);
        assert_eq!(screen.change.take(), Some(shown), "{what}");
        // The next change comes before the terminal asks.
        answer_delta(&mut host, ops(40.));
        assert!(host.surfaces[SURFACE].dirty, "{what}");
        assert_eq!(host.update_owed(0), None, "{what}");
    }
}

/// What stands still in a scene is painted on a worker while the pose
/// stays live. The update that changed it is owed until those pixels are
/// published: not when the render that sent them away returns, and not
/// when a pose goes out meanwhile. A raster that a later update
/// supersedes is published all the same: its update is let go then, and
/// the later one is owed until its own pixels are there.
#[test]
fn an_update_is_owed_until_the_scenes_raster_is_published() {
    let mut host = diagnostic(0.0, "", FIRST);
    let mut presenter = Presenter::default();
    let keep_held =
        |host: &mut Host| keep_wheel_live(host, Instant::now() + Duration::from_secs(30));
    let owed = |host: &mut Host| host.update_owed(0).map(|(n, _)| n);
    presenter.render(&mut host, Vec::new());
    let begin = wheel(&mut host, ScrollPhase::Begin, 8.0);
    keep_held(&mut host);
    presenter.render(&mut host, begin);
    assert_eq!(presenter.change, Some(Change::Promote));
    assert_eq!(owed(&mut host), None);

    let (started, resume, finished) = hold_raster(&mut host);
    let (first, effects) = update_delta(&mut host, diagnostic_ops(SECOND));
    assert_eq!(owed(&mut host), Some(first));
    presenter.render(&mut host, effects);
    assert_eq!(presenter.change, None);
    started
        .recv_timeout(Duration::from_secs(3))
        .expect("stationary raster should run away");
    assert!(!host.surfaces[SURFACE].dirty);
    assert_eq!(owed(&mut host), Some(first), "its pixels are away");
    let moved = wheel(&mut host, ScrollPhase::Update, 18.0);
    keep_held(&mut host);
    presenter.render(&mut host, moved);
    assert_eq!(presenter.change, Some(Change::Pose));
    assert_eq!(owed(&mut host), Some(first), "a pose is not its pixels");
    resume.send(()).unwrap();
    finished.recv_timeout(Duration::from_secs(3)).unwrap();
    wait_for_raster(&host);
    assert_eq!(owed(&mut host), Some(first), "painted, not published");
    presenter.render(&mut host, Vec::new());
    assert!(matches!(presenter.change, Some(Change::PatchRuns(_))));
    assert_eq!(owed(&mut host), None);

    // The next update comes before the last one's raster is in.
    let (started, resume, finished) = hold_raster(&mut host);
    let (second, effects) = update_delta(&mut host, diagnostic_ops(THIRD));
    presenter.render(&mut host, effects);
    started.recv_timeout(Duration::from_secs(3)).unwrap();
    let (third, effects) = update_delta(&mut host, diagnostic_ops(FIRST));
    assert!(third > second);
    presenter.render(&mut host, effects);
    assert_eq!(presenter.change, None);
    resume.send(()).unwrap();
    finished.recv_timeout(Duration::from_secs(3)).unwrap();
    wait_for_raster(&host);
    assert_eq!(owed(&mut host), Some(second), "painted, not published");
    presenter.render(&mut host, Vec::new());
    assert!(matches!(presenter.change, Some(Change::PatchRuns(_))));
    assert_eq!(owed(&mut host), Some(third), "the second's are out, alone");
    wait_for_raster(&host);
    presenter.render(&mut host, Vec::new());
    assert!(matches!(presenter.change, Some(Change::PatchRuns(_))));
    // Those pixels count for both, whatever changes the surface next.
    let (fourth, effects) = update_delta(&mut host, diagnostic_ops(SECOND));
    assert_eq!(owed(&mut host), Some(fourth), "the third's are published");
    presenter.render(&mut host, effects);
    wait_for_raster(&host);
    presenter.render(&mut host, Vec::new());
    assert_eq!(owed(&mut host), None);
}

/// Its count takes two lines, so the plot and the legend stand lower than
/// in the other states: a change that moves layout.
const WIDE: Diagnostic<'_> = ("1234 frames a second", "0,1 16,12 25,2 42,9", "more");

fn legend_top(host: &Host) -> f64 {
    let doc = &host.surfaces[SURFACE].doc;
    let legend = doc.get_element_by_id("legend").unwrap();
    doc.get_client_bounding_rect(legend).unwrap().y
}

/// A raster's gate: it has started, let it end, it has ended.
type Gate = (
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<()>,
    std::sync::mpsc::Receiver<()>,
);

/// A scene promoted under a held wheel, with the raster of `first` under
/// way on the worker.
fn raster_under_way(first: Diagnostic<'_>) -> (Host, Presenter, Gate) {
    let mut host = diagnostic(0.0, "", FIRST);
    let mut presenter = Presenter::default();
    presenter.render(&mut host, Vec::new());
    let begin = wheel(&mut host, ScrollPhase::Begin, 8.0);
    keep_wheel_live(&mut host, Instant::now() + Duration::from_secs(30));
    presenter.render(&mut host, begin);
    assert_eq!(presenter.change, Some(Change::Promote));
    let gate = hold_raster(&mut host);
    let effects = answer_delta(&mut host, diagnostic_ops(first));
    presenter.render(&mut host, effects);
    assert_eq!(presenter.change, None);
    gate.0
        .recv_timeout(Duration::from_secs(3))
        .expect("stationary raster should run away");
    (host, presenter, gate)
}

fn end_raster(host: &Host, (_, resume, finished): &Gate) {
    resume.send(()).unwrap();
    finished.recv_timeout(Duration::from_secs(3)).unwrap();
    wait_for_raster(host);
}

/// Deltas that come faster than the worker paints: each raster that ends
/// is shown, though a newer delta has superseded it, and the next raster
/// starts from it. When the stream stops while a raster is under way, the
/// last picture is that of a full paint.
#[test]
fn deltas_faster_than_the_worker_show_each_raster_that_ends() {
    let states = [SECOND, THIRD, FIRST, SECOND, WIDE, THIRD];
    assert!(
        legend_top(&diagnostic(0.0, "", WIDE)) > legend_top(&diagnostic(0.0, "", THIRD)) + 4.0,
        "one of the states moves layout"
    );
    let (mut host, mut presenter, mut gate) = raster_under_way(states[0]);
    let generation = presenter.generation;
    for (i, state) in states.iter().enumerate().skip(1) {
        let effects = answer_delta(&mut host, diagnostic_ops(*state));
        presenter.render(&mut host, effects);
        assert_eq!(presenter.change, None, "delta {i} waits for the worker");
        let next = hold_raster(&mut host);
        end_raster(&host, &gate);
        let said = presenter.render(&mut host, Vec::new());
        assert!(
            matches!(
                presenter.change,
                Some(Change::PatchRuns([None, None, Some(_)]))
            ),
            "raster {} is shown while delta {i} waits",
            i - 1
        );
        // The publication between two deltas says nothing to the program.
        assert!(
            said.iter()
                .all(|m| !matches!(m.get("e"), Some("view" | "fit" | "landed"))),
            "raster {} came with an event",
            i - 1
        );
        assert_eq!(presenter.generation, generation);
        presenter.matches_diagnostic(
            diagnostic(-8.0, "", states[i - 1]),
            "a superseded raster is the picture of its own state",
        );
        assert!(host.surfaces[SURFACE].feedback_owed(), "delta {i} is owed");
        next.0
            .recv_timeout(Duration::from_secs(3))
            .expect("the next raster starts from the one that was shown");
        gate = next;
    }
    end_raster(&host, &gate);
    presenter.render(&mut host, Vec::new());
    assert!(matches!(
        presenter.change,
        Some(Change::PatchRuns([None, None, Some(_)]))
    ));
    assert!(!host.surfaces[SURFACE].feedback_owed());
    presenter.matches_diagnostic(
        diagnostic(-8.0, "", *states.last().unwrap()),
        "the last picture is a full paint's",
    );
    presenter.render(&mut host, Vec::new());
    assert_eq!(presenter.change, None, "nothing more is to come");
}

const FLAG_CSS: &str = "#flag{position:absolute;left:300px;top:4px;z-index:8;width:70px;\
    height:20px;color:#234;background:#e9cbded0;pointer-events:none;font:12px sans-serif}";

/// The diagnostic scene with a second thing that stands still, in other
/// tiles than the first.
fn flagged(travel: f64, (text, points, legend): Diagnostic<'_>, flag: &str) -> Host {
    let mut html = canvas(
        [CAMERA[0] + travel, CAMERA[1]],
        WHEEL,
        "",
        &format!("{DIAGNOSTIC_CSS} {FLAG_CSS}"),
    );
    html.push_str(&format!(
        "<aside id=traffic><span id=count>{text}</span>\
            <svg width=45 height=15><polyline id=plot points='{points}' fill='none' stroke='green' stroke-width='2' /></svg>\
            <div id=legend><span>{legend}</span></div></aside>\
            <aside id=flag><span id=flagtext>{flag}</span></aside>"
    ));
    placed(1.0, &html)
}

fn flagged_ops(state: Diagnostic<'_>, flag: &str) -> Value {
    let mut ops = diagnostic_ops(state);
    ops.as_array_mut()
        .unwrap()
        .push(json!({"op":"text", "t":"flagtext", "v":flag}));
    ops
}

/// The plan that waits for the worker is a difference from the backing as
/// it was before the raster under way. Once that raster is shown, the plan
/// is made again: a tile that the raster changed, and that the newest
/// state has as it was before, would keep the state in between.
#[test]
fn a_tile_that_changes_and_changes_back_ends_as_a_full_paint() {
    let mut host = flagged(0.0, FIRST, "one");
    let mut presenter = Presenter::default();
    presenter.render(&mut host, Vec::new());
    let begin = wheel(&mut host, ScrollPhase::Begin, 8.0);
    keep_wheel_live(&mut host, Instant::now() + Duration::from_secs(30));
    presenter.render(&mut host, begin);
    assert_eq!(presenter.change, Some(Change::Promote));

    let gate = hold_raster(&mut host);
    let effects = answer_delta(&mut host, flagged_ops(SECOND, "two"));
    presenter.render(&mut host, effects);
    assert_eq!(presenter.change, None);
    gate.0
        .recv_timeout(Duration::from_secs(3))
        .expect("stationary raster should run away");
    // The flag is as it was at first: this plan has nothing to paint there.
    let effects = answer_delta(&mut host, flagged_ops(THIRD, "one"));
    presenter.render(&mut host, effects);
    assert_eq!(presenter.change, None, "it waits for the worker");
    end_raster(&host, &gate);
    presenter.render(&mut host, Vec::new());
    assert!(matches!(
        presenter.change,
        Some(Change::PatchRuns([None, None, Some(_)]))
    ));
    presenter.matches_diagnostic(flagged(-8.0, SECOND, "two"), "the state in between");
    wait_for_raster(&host);
    presenter.render(&mut host, Vec::new());
    assert!(matches!(
        presenter.change,
        Some(Change::PatchRuns([None, None, Some(_)]))
    ));
    presenter.matches_diagnostic(flagged(-8.0, THIRD, "one"), "the flag is back as it was");
}

/// A raster that ends is shown only on the scene it was made for. A new
/// placement or a new document draws the surface whole, and the raster
/// that comes late changes nothing.
#[test]
fn a_raster_does_not_outlive_its_placement_or_its_document() {
    for again in ["place", "doc"] {
        let (mut host, mut presenter, gate) = raster_under_way(SECOND);
        let generation = presenter.generation;
        let effects = answer_delta(&mut host, diagnostic_ops(THIRD));
        presenter.render(&mut host, effects);
        assert_eq!(presenter.change, None);
        if again == "place" {
            host.handle(&cmd(&[("a", "hide"), ("s", SURFACE)], ""));
            host.handle(&cmd(
                &[
                    ("a", "place"),
                    ("s", SURFACE),
                    ("c", "50"),
                    ("r", "30"),
                    ("pace", "1"),
                ],
                "",
            ));
        } else {
            host.handle(&cmd(
                &[("a", "doc"), ("s", SURFACE)],
                "<p>another document</p>",
            ));
        }
        gate.1.send(()).unwrap();
        gate.2.recv_timeout(Duration::from_secs(3)).unwrap();
        for _ in 0..3 {
            presenter.render(&mut host, Vec::new());
            assert!(
                match &presenter.change {
                    None | Some(Change::Flat) => true,
                    Some(Change::Promote) => presenter.generation != generation,
                    _ => false,
                },
                "after a new {again}: {:?}",
                presenter.change
            );
        }
    }
}

/// The OSC bodies of a delta for the surface, as the stream thread feeds
/// them to the inlet while a paint has the host.
fn delta_bodies(ops: Value) -> Vec<Vec<u8>> {
    let payload = rmp_serde::to_vec_named(&json!({"ops": ops})).unwrap();
    let control: hotty::Control = [("a", "delta"), ("s", SURFACE), ("ack", "99")]
        .into_iter()
        .collect();
    hotty::encode(&control, &payload)
        .split("\x1b\\")
        .filter(|b| !b.is_empty())
        .map(|b| b.strip_prefix("\x1b]7279;").unwrap().as_bytes().to_vec())
        .collect()
}

/// An update may begin after the embedder said that none was open, while
/// the paint has the host: the render then applies the deltas that came so
/// far, and its raster is of half of the update. Once the rest supersedes
/// it, that raster is not shown, whenever it ends.
#[test]
fn a_raster_of_half_an_update_is_not_shown_once_superseded() {
    let mut host = diagnostic(0.0, "", FIRST);
    let mut presenter = Presenter::default();
    presenter.render(&mut host, Vec::new());
    let begin = wheel(&mut host, ScrollPhase::Begin, 8.0);
    keep_wheel_live(&mut host, Instant::now() + Duration::from_secs(30));
    presenter.render(&mut host, begin);
    assert_eq!(presenter.change, Some(Change::Promote));

    let gate = hold_raster(&mut host);
    let first = delta_bodies(diagnostic_ops(WIDE));
    host.meanwhile = Some(Box::new(move |inlet| {
        inlet.set_updating(true);
        for body in &first {
            assert!(inlet.take(body));
        }
    }));
    presenter.render(&mut host, Vec::new());
    assert_eq!(presenter.change, None);
    gate.0
        .recv_timeout(Duration::from_secs(3))
        .expect("the raster of the first half runs away");
    {
        let mut inlet = host.inlet.lock();
        for body in &delta_bodies(diagnostic_ops(THIRD)) {
            assert!(inlet.take(body));
        }
        assert_ne!(inlet.set_updating(false), 0);
    }
    presenter.render(&mut host, Vec::new());
    assert_eq!(presenter.change, None, "the rest waits for the worker");
    end_raster(&host, &gate);
    presenter.render(&mut host, Vec::new());
    assert_eq!(presenter.change, None, "half of the update is not shown");
    wait_for_raster(&host);
    presenter.render(&mut host, Vec::new());
    assert!(matches!(
        presenter.change,
        Some(Change::PatchRuns([None, None, Some(_)]))
    ));
    presenter.matches_diagnostic(diagnostic(-8.0, "", THIRD), "the whole update");
}

/// At the bound of workers a scene gets none, and what stands still is
/// painted by the render itself: each delta's picture goes out with its
/// own render, and nothing is owed after it.
#[test]
fn a_scene_without_a_worker_publishes_with_the_render() {
    let _bound = super::super::paint::NoWorker::new();
    let mut host = diagnostic(0.0, "", FIRST);
    let mut presenter = Presenter::default();
    presenter.render(&mut host, Vec::new());
    let begin = wheel(&mut host, ScrollPhase::Begin, 8.0);
    keep_wheel_live(&mut host, Instant::now() + Duration::from_secs(30));
    presenter.render(&mut host, begin);
    assert_eq!(presenter.change, Some(Change::Promote));
    for state in [SECOND, THIRD, FIRST] {
        let effects = answer_delta(&mut host, diagnostic_ops(state));
        presenter.render(&mut host, effects);
        assert!(matches!(
            presenter.change,
            Some(Change::PatchRuns([None, None, Some(_)]))
        ));
        let surface = &host.surfaces[SURFACE];
        assert!(surface.layers.scene.as_ref().unwrap().worker.is_none());
        assert!(!surface.feedback_owed());
        presenter.matches_diagnostic(diagnostic(-8.0, "", state), "painted by the render");
    }
}

/// Two panes as a program slides them, and in the first a box that
/// scrolls. The document scrolls (`scroll=3`), so its boxes bounce.
fn panes_with_a_box(layers: bool) -> Host {
    let rows: String = (0..20).map(|i| format!("<p>{i}</p>")).collect();
    let doc = format!(
        "<style>body{{margin:0;background:white}}\
         #a,#b{{position:absolute;inset:0;overflow:hidden}}#a{{background:red}}\
         #b{{background:blue}}\
         #list{{width:100px;height:100px;overflow-y:auto;scrollbar-width:none;\
         background:#123}}\
         #list p{{margin:0;height:20px;background:#4a6}}</style>\
         <div id=a><div id=list>{rows}</div></div>\
         <div id=b style=\"transform:translateY(-240px)\"></div>"
    );
    let mut host = Host::new(crate::Config {
        metrics: crate::Metrics {
            cell_w: 8,
            cell_h: 8,
            scale: 1.,
        },
        ..crate::Config::default()
    });
    let effects = host.handle(&cmd(&[("a", "q"), ("n", "1"), ("v", "0.12")], ""));
    host.pace(effects);
    host.handle(&cmd(&[("a", "doc"), ("s", SURFACE), ("scroll", "3")], doc));
    host.handle(&cmd(
        &[
            ("a", "place"),
            ("s", SURFACE),
            ("c", "50"),
            ("r", "30"),
            ("pace", "1"),
        ],
        "",
    ));
    host.render_dirty(&mut |_, _, _| {});
    host.pane_layers = layers;
    host
}

fn slide_panes(host: &mut Host, dy: f32) -> Vec<Effect> {
    answer_delta(
        host,
        json!([
            {"op":"attr","t":"a","k":"style","v":format!("transform:translateY({dy}px)")},
            {"op":"attr","t":"b","k":"style","v":format!("transform:translateY({}px)",dy-240.)}
        ]),
    )
}

#[test]
fn a_surface_that_shows_a_band_is_painted_the_ordinary_way() {
    // A finger's pan: what it shows past an edge is held until it lifts.
    let pad = |phase, dy| ScrollInput {
        device: Device::Touch,
        x: 50.0,
        y: 50.0,
        dy,
        precise: true,
        phase,
        unit: ScrollUnit::Pixels,
        ..ScrollInput::default()
    };
    // Without a band the panes are the embedder's to move.
    let mut plain = panes_with_a_box(true);
    let mut screen = Presenter::default();
    screen.render(&mut plain, vec![]);
    let effects = slide_panes(&mut plain, 20.);
    screen.render(&mut plain, effects);
    assert_eq!(screen.change, Some(Change::Promote));

    // The hand holds the box past its start, and the program slides the
    // panes: the frame shows the band, as one painted whole does.
    let mut frames = Vec::new();
    for layers in [true, false] {
        let mut host = panes_with_a_box(layers);
        let mut screen = Presenter::default();
        screen.render(&mut host, vec![]);
        assert!(host.scroll(SURFACE, &pad(ScrollPhase::Begin, 10.0)).taken);
        let effects = host
            .scroll(SURFACE, &pad(ScrollPhase::Update, -70.0))
            .effects;
        screen.render(&mut host, effects);
        assert_eq!(screen.change, Some(Change::Flat));
        let px = |flat: &[u8], x: usize, y: usize| flat[(y * 400 + x) * 4..][..3].to_vec();
        assert_eq!(
            px(&screen.flat, 50, 3),
            [0x11, 0x22, 0x33],
            "past the start"
        );
        for dy in [20., 60.] {
            let effects = slide_panes(&mut host, dy);
            screen.render(&mut host, effects);
            assert_eq!(screen.change, Some(Change::Flat), "layers {layers}, {dy}");
            assert!(!screen.attempted, "layers {layers}, {dy}");
            let y = dy as usize + 3;
            assert_eq!(
                px(&screen.flat, 50, y),
                [0x11, 0x22, 0x33],
                "the band, {dy}"
            );
        }
        frames.push(screen.flat.clone());
        if layers {
            // Let go and back at its edge, the panes are layers again.
            host.scroll("", &pad(ScrollPhase::End, 0.0));
            host.animate(Instant::now() + Duration::from_secs(5));
            screen.render(&mut host, vec![]);
            let effects = slide_panes(&mut host, 80.);
            screen.render(&mut host, effects);
            assert_eq!(screen.change, Some(Change::Promote));
        }
    }
    assert!(frames[0] == frames[1], "as a host without layers paints it");
}
