use super::super::{LayerContent, LayerUpdate};
use super::{
    CAMERA, SURFACE, TILE_INSERTION, WHEEL, assert_hit, assert_moving_damage, assert_pixels,
    canvas, cmd, compose, oracle, placed,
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
}

#[derive(Default)]
struct Presenter {
    change: Option<Change>,
    decline: bool,
    attempted: bool,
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

impl Presenter {
    fn layers(&mut self, update: LayerUpdate<'_>) -> bool {
        assert!(self.change.is_none(), "one publication per render");
        let change = match update.content {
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
                assert_eq!(
                    (retained.width, retained.height),
                    (moving.width, moving.height)
                );
                assert_moving_damage(&retained.rgba, moving, damage);
                let stride = retained.width as usize * 4;
                for r in damage {
                    for y in r.y..r.y + r.h {
                        let start = y as usize * stride + r.x as usize * 4;
                        let end = start + r.w as usize * 4;
                        retained.rgba[start..end].copy_from_slice(&moving.rgba[start..end]);
                    }
                }
                Change::Tiles(damage.to_vec())
            }
        };
        if change != Change::Promote {
            assert_eq!(update.generation, self.generation);
            assert!(update.sequence >= self.sequence);
            assert_eq!(self.clip, Some(update.clip));
            assert_eq!(self.origin, update.origin);
        }
        self.clip = Some(update.clip);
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
}

fn wheel(host: &mut Host, phase: ScrollPhase, dx: f64) -> Vec<Effect> {
    // Keep an explicit test gesture live even if a slow debug paint took
    // longer than the wheel-idle interval on a loaded test machine.
    let now = Instant::now();
    for part in &mut host.surfaces.get_mut(SURFACE).unwrap().feedback.parts {
        if part.wheeled_at.is_some() {
            part.wheeled_at = Some(now);
        }
    }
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
