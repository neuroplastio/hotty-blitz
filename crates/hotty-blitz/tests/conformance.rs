//! The shared conformance vectors (conformance/README.md), run against
//! hotty-blitz. The xterm.js addon runs the same file.

mod common;

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use common::read_body;
use hotty::host::{Output, Splitter};
use hotty::{Control, Message};
use hotty_blitz::{
    CellsInput, Config, CopyKey, Device, Effect, Host, Key, KeyName, KeySettings, Mods,
    MouseReport, Phase, PinchInput, PinchPhase, PointerInput, PointerKind, ScrollInput,
    ScrollPhase, ScrollUnit, Touch,
};
use serde_json::Value;
use std::time::{Duration, Instant};

/// Where the vectors' mouse is (pointer steps): on a surface, at a pixel
/// from its top left. The runner is the terminal: while the button is down
/// the pointer is the pressed surface's wherever it goes (SPEC §9.1), and a
/// surface that is not placed takes nothing.
///
/// Where the surface takes no pointer (SPEC §9.3), the runner passes it
/// through, as hottyterm does: the surface hears nothing. The press decides
/// for its whole gesture.
#[derive(Default)]
struct Mouse {
    surface: String,
    x: f32,
    y: f32,
    /// While the button is down: whether its press passed through.
    down: Option<bool>,
    buttons: std::collections::BTreeSet<u32>,
    primary: String,
    middle_paste: bool,
    control_click: bool,
    context_primary: bool,
    alt_screen: bool,
    alt_taken: Vec<String>,
    /// The fingers of touch steps, by the vectors' labels.
    fingers: std::collections::BTreeMap<u64, Finger>,
    /// The terminal's cursor, column and row from 0, as `CSI r;c H` moved
    /// it, and the cell each surface was last placed at: a finger on a
    /// surface is there on the screen (SPEC §9.13).
    cursor: (u16, u16),
    origins: std::collections::BTreeMap<String, (u16, u16)>,
    /// A touchpad's pinch under way (pinch steps): the surface, where its
    /// centre has moved to, in device pixels, and its last transform.
    pinch: Option<(String, (f32, f32), f64, f64)>,
    /// The edit commands the program took (`a=edit`, SPEC §10.6), which
    /// the runner keeps as a terminal does.
    taken: Vec<String>,
    /// A wheel step left its gesture going (`"rest": false`).
    wheeling: bool,
    /// The element each finger drags, by its `finger` (null for a mouse).
    dragged: std::collections::BTreeMap<String, String>,
    /// Each element's last `dragend`'s `translation` and `velocity`, which
    /// a Look's `{"rest": r}` is measured from.
    thrown: std::collections::BTreeMap<String, ([f64; 2], [f64; 2])>,
    /// The vector requires `"feedback"`.
    feedback: bool,
    /// The runner offers keys as pressed, then as bytes (`"pressed"`).
    pressed: bool,
    /// The program has the terminal report the mouse's buttons (`CSI ?
    /// 1002 h`, a write step), as a terminal keeps it.
    reports: bool,
}

/// Where the vectors' finger is (touch steps): the surface its touch began
/// on (empty over the cells, or where the surface lets it through), whether
/// it began on the screen's cells (a step without `s`), where it is, and
/// where the terminal last scrolled with it from.
#[derive(Default)]
struct Finger {
    surface: String,
    cells: bool,
    at: (f32, f32),
    from: (f32, f32),
}

fn vectors() -> Value {
    // The vectors live in the hotty repository: HOTTY_DIR, or a checkout next
    // to this one (../hotty, or ../../hotty/main in the worktree layout).
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::var_os("HOTTY_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            [root.join("../hotty"), root.join("../../hotty/main")]
                .into_iter()
                .find(|c| c.join("SPEC.md").exists())
        })
        .expect(
            "no hotty checkout: set HOTTY_DIR, or clone neuroplastio/hotty next to this repository",
        );
    let path = dir.join("conformance/vectors.json");
    let bytes = std::fs::read(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
    serde_json::from_slice(&bytes).unwrap_or_else(|err| panic!("parse {}: {err}", path.display()))
}

fn decode(bytes: &[u8]) -> (Vec<Message>, usize) {
    let mut commands = Vec::new();
    let mut invalid = 0;
    let mut s = Splitter::with_max(hotty_blitz::MAX_COMMAND_BYTES);
    s.feed(bytes, &mut |ev| match ev {
        Output::Command(c) => commands.push(c),
        Output::Invalid(_) => invalid += 1,
        _ => {}
    });
    (commands, invalid)
}

/// What the host sent, decoded. A host sends nothing malformed, never
/// compresses, and each body it sends is one msgpack map (SPEC §3.3): no
/// sequence it sends carries `o`.
fn from_host(bytes: &[u8]) -> Result<Vec<Message>, String> {
    let head = b"\x1b]7279;";
    let mut rest = bytes;
    while let Some(i) = rest.windows(head.len()).position(|w| w == head) {
        rest = &rest[i + head.len()..];
        let end = rest
            .iter()
            .position(|&b| b == b';' || b == 0x1b)
            .unwrap_or(rest.len());
        let control = &rest[..end];
        if control
            .split(|&b| b == b':')
            .any(|kv| kv.starts_with(b"o="))
        {
            return Err(format!(
                "the host compressed: {}",
                String::from_utf8_lossy(control)
            ));
        }
    }
    match decode(bytes) {
        (msgs, 0) => {
            for m in &msgs {
                read_body(&m.payload).map_err(|e| format!("{}: {e}", m.control.to_string()))?;
            }
            Ok(msgs)
        }
        (_, n) => Err(format!("the host sent {n} malformed message(s)")),
    }
}

/// The events among decoded messages.
fn events(msgs: &[Message]) -> Vec<&Message> {
    msgs.iter().filter(|c| c.get("a") == Some("ev")).collect()
}

/// What a step's events are compared as (conformance/README, Per frame): a
/// run of `gesture` events of one surface and `t` as its last, and a run of
/// `wheel` events of one surface, `t`, `mods` and `precise` as one, its
/// `dx` and `dy` summed.
fn per_frame(got: &[&Message]) -> Result<Vec<(Control, Value)>, String> {
    let mut out: Vec<(Control, Value)> = Vec::new();
    for g in got {
        let body = read_body(&g.payload).unwrap_or(Value::Null);
        let e = g.get("e").unwrap_or("");
        if let Some((last, lb)) = out.last_mut()
            && last.get("e") == Some(e)
            && last.get("s") == g.get("s")
            && last.get("t") == g.get("t")
        {
            if e == "gesture" {
                *lb = body;
                continue;
            }
            if e == "wheel" && lb["mods"] == body["mods"] && lb["precise"] == body["precise"] {
                let sum = |k: &str| {
                    Value::from(lb[k].as_f64().unwrap_or(0.0) + body[k].as_f64().unwrap_or(0.0))
                };
                let (dx, dy) = (sum("dx"), sum("dy"));
                *lb = body;
                lb["dx"] = dx;
                lb["dy"] = dy;
                continue;
            }
        }
        out.push((g.control.clone(), body));
    }
    Ok(out)
}

/// A precise drag's `pts` against the vector's (conformance/README,
/// Points): arrays of three ints, the vector's `[x, y]` among them in
/// order, the last the vector's last, and each `ms` 0 or more and none
/// less than the one before it.
fn same_points(got: &Value, want: &Value) -> bool {
    let (Some(g), Some(w)) = (got.as_array(), want.as_array()) else {
        return false;
    };
    let mut pts = Vec::new();
    for p in g {
        let Some(p) = p.as_array().filter(|p| p.len() == 3) else {
            return false;
        };
        let ints: Option<Vec<i64>> = p
            .iter()
            .map(|v| v.as_i64().filter(|_| !v.is_f64()))
            .collect();
        let Some(ints) = ints else {
            return false;
        };
        pts.push(ints);
    }
    if pts.iter().any(|p| p[2] < 0) || pts.windows(2).any(|w| w[1][2] < w[0][2]) {
        return false;
    }
    let want: Vec<(i64, i64)> = w
        .iter()
        .filter_map(|p| Some((p[0].as_i64()?, p[1].as_i64()?)))
        .collect();
    if want.last() != pts.last().map(|p| (p[0], p[1])).as_ref() {
        return false;
    }
    let mut it = pts.iter().map(|p| (p[0], p[1]));
    want.iter().all(|w| it.any(|g| g == *w))
}

/// A detail's value against the vector's (conformance/README): equal as
/// values, each of its type; a float within 1% of the vector's, or 0.01
/// under 1; a wheel's `dx` and `dy` written in cells.
fn two_floats(v: &Value) -> bool {
    v.as_array()
        .is_some_and(|v| v.len() == 2 && v.iter().all(Value::is_f64))
}

fn same_detail(e: &str, got: &Value, want: &Value) -> bool {
    let (Some(g), Some(w)) = (got.as_object(), want.as_object()) else {
        return got == want;
    };
    // `null` is a field the event must not have.
    let mut w = w.clone();
    for key in ["translation", "velocity", "origin", "offset", "to"] {
        if w.get(key).is_some_and(Value::is_null) {
            if g.contains_key(key) {
                return false;
            }
            w.remove(key);
        }
    }
    // A swipe that was cut has no speed.
    if e == "swipeend" && g.contains_key("cut") && g.contains_key("velocity") {
        return false;
    }
    // What a vector leaves out of where and how fast is the runner's own:
    // two floats, and not compared.
    let own: &[&str] = match e {
        "dragend" => &["translation", "velocity"],
        "swipeend" => &["velocity"],
        "gestureend" => &["translation", "origin"],
        "wheelend" | "coastcancel" => &["translation"],
        "wheel" => &["offset"],
        _ => &[],
    };
    let mut g = g.clone();
    for &key in own {
        if !w.contains_key(key)
            && let Some(t) = g.remove(key)
            && !two_floats(&t)
        {
            return false;
        }
    }
    if g.len() != w.len() {
        return false;
    }
    let m = Config::default().metrics;
    let cellcss = (
        f64::from(m.cell_w) / f64::from(m.scale),
        f64::from(m.cell_h) / f64::from(m.scale),
    );
    w.iter().all(|(k, wv)| {
        let Some(gv) = g.get(k) else {
            return false;
        };
        if k == "pts" {
            return same_points(gv, wv);
        }
        // Written in cells, as a wheel's `by` is.
        if matches!(k.as_str(), "translation" | "origin" | "offset") {
            let (Some(a), Some(b)) = (gv.as_array(), wv.as_array()) else {
                return false;
            };
            return a.len() == 2
                && b.len() == 2
                && a.iter()
                    .zip(b)
                    .zip([cellcss.0, cellcss.1])
                    .all(|((a, b), cell)| {
                        a.is_f64()
                            && (a.as_f64().unwrap() - b.as_f64().unwrap() * cell).abs() <= 1.0
                    });
        }
        match (gv.as_f64(), wv.as_f64()) {
            (Some(a), Some(b)) if wv.is_f64() && gv.is_f64() => {
                let b = match (e, k.as_str()) {
                    ("wheel", "dx") => b * cellcss.0,
                    ("wheel", "dy") => b * cellcss.1,
                    _ => b,
                };
                let room = if b.abs() < 1.0 { 0.01 } else { b.abs() * 0.01 };
                (a - b).abs() <= room
            }
            _ => gv == wv,
        }
    })
}

/// Every event a step sent, against its `events`, in order (absent: not
/// checked).
fn check_events(step: &Value, got: &[&Message]) -> Result<(), String> {
    let Some(want) = step.get("events") else {
        return Ok(());
    };
    let want = want.as_array().unwrap();
    let got = per_frame(got)?;
    let show = |(c, b): &(Control, Value)| format!("{c} {b}");
    if got.len() != want.len() {
        return Err(format!(
            "want {} event(s), got {}: [{}]",
            want.len(),
            got.len(),
            got.iter().map(show).collect::<Vec<_>>().join(", ")
        ));
    }
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        let e = g.0.get("e").unwrap_or("");
        for (k, v) in w.as_object().unwrap() {
            if k == "detail" {
                // Equal as values, each of its type (conformance/README):
                // an int is not a float, whole or not.
                if !same_detail(e, &g.1, v) {
                    return Err(format!("event {}: detail want {v}, got {}", i + 1, show(g)));
                }
            } else if g.0.get(k) != v.as_str() {
                // `null` is a key the event must not have (README).
                return Err(format!("event {}: {k} want {v}, got {}", i + 1, show(g)));
            }
        }
    }
    Ok(())
}

fn mods(step: &Value) -> Mods {
    let held = |k: &str| {
        step.get("keys")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| x == k))
    };
    Mods {
        shift: held("shift"),
        ctrl: held("ctrl"),
        alt: held("alt"),
        super_: held("super"),
    }
}

fn pointer_step(host: &mut Host, mouse: &mut Mouse, step: &Value) -> Result<(), String> {
    // The layout a terminal would have painted by now.
    host.render_dirty(&mut |_, _, _| {});
    let mut sent = Vec::new();
    // The platform's count of a press and its release (SPEC §9).
    let count = step["count"].as_u64().unwrap_or(1) as u32;
    let append = |effects: Vec<Effect>, sent: &mut Vec<u8>| {
        for e in effects {
            if let Effect::Reply(b) = e {
                sent.extend(b);
            }
        }
    };
    let kind = match step["pointer"].as_str().unwrap() {
        "move" => {
            // No `s`: over the cells (SPEC §9.13).
            let s = step["s"].as_str().unwrap_or_default().to_string();
            let at = &step["at"];
            let (x, y) = if let Some(id) = at.as_str() {
                let (x, y) = host
                    .element_centre(&s, id)
                    .ok_or(format!("no element #{id} to point at"))?;
                // Between two device pixels, take the one above or left
                // of the centre.
                (x.next_down(), y.next_down())
            } else {
                let m = Config::default().metrics;
                let (c, r) = (at[0].as_f64().unwrap(), at[1].as_f64().unwrap());
                (
                    ((c + 0.5) * m.cell_w as f64) as f32,
                    ((r + 0.5) * m.cell_h as f64) as f32,
                )
            };
            // Onto another surface with no button down: the one it was on
            // is left first, as a terminal leaves it (SPEC §9.4).
            if mouse.down.is_none() && !mouse.surface.is_empty() && mouse.surface != s {
                let old = std::mem::take(&mut mouse.surface);
                let o = mouse_input(
                    host,
                    &old,
                    Phase::Leave,
                    (0.0, 0.0),
                    0,
                    mods(step),
                    0,
                    false,
                );
                append(host.pace(o.effects), &mut sent);
            }
            mouse.surface = s;
            (mouse.x, mouse.y) = (x, y);
            PointerKind::Move
        }
        "down" => PointerKind::Down,
        "up" => {
            match step.get("moving").and_then(Value::as_bool) {
                Some(true) => std::thread::sleep(Duration::from_millis(8)),
                Some(false) => std::thread::sleep(Duration::from_millis(130)),
                None => {}
            }
            PointerKind::Up
        }
        "wheel" => return wheel_step(host, mouse, step),
        // Out of the terminal's window: the host loses the pointer.
        "leave" => {
            let old = std::mem::take(&mut mouse.surface);
            mouse.down = None;
            mouse.buttons.clear();
            mouse.context_primary = false;
            let o = mouse_input(
                host,
                &old,
                Phase::Leave,
                (0.0, 0.0),
                0,
                mods(step),
                0,
                false,
            );
            append(host.pace(o.effects), &mut sent);
            return check_events(step, &events(&from_host(&sent)?));
        }
        other => return Err(format!("unknown pointer {other}")),
    };
    let modifiers = mods(step);
    let over =
        host.is_placed(&mouse.surface) && host.takes_pointer(&mouse.surface, mouse.x, mouse.y);
    let through = mouse.down.unwrap_or(!over);
    if let Some(want) = step.get("through").and_then(Value::as_bool)
        && want != through
    {
        return Err(format!("through: want {want}, got {through}"));
    }
    let button = step["button"].as_u64().unwrap_or(0) as u32;
    let context_click = if button == 0 {
        match kind {
            PointerKind::Down => {
                mouse.context_primary = mouse.control_click && modifiers.ctrl;
                mouse.context_primary
            }
            PointerKind::Up => std::mem::take(&mut mouse.context_primary),
            _ => false,
        }
    } else {
        false
    };
    let button_mods = Mods {
        ctrl: modifiers.ctrl && !context_click,
        ..modifiers
    };
    let surface = if through { "" } else { &mouse.surface };
    let at = (mouse.x, mouse.y);
    let phase = match kind {
        PointerKind::Down => Phase::Down,
        PointerKind::Up => Phase::Up,
        _ => Phase::Move,
    };
    let out = match kind {
        PointerKind::Move if through && mouse.buttons.is_empty() => {
            let s = mouse.surface.clone();
            mouse_input(host, &s, Phase::Leave, at, 0, modifiers, count, false)
        }
        PointerKind::Down | PointerKind::Up if button != 0 || context_click => {
            let b = if context_click { 2 } else { button };
            mouse_input(
                host,
                surface,
                phase,
                at,
                b,
                button_mods,
                count,
                context_click,
            )
        }
        _ => mouse_input(host, surface, phase, at, 0, modifiers, count, false),
    };
    let first = mouse.buttons.is_empty();
    match kind {
        PointerKind::Down => {
            if first {
                mouse.down = Some(through);
            }
            mouse.buttons.insert(button);
        }
        PointerKind::Up => {
            mouse.buttons.remove(&button);
            if mouse.buttons.is_empty() {
                mouse.down = None;
            }
        }
        _ => {}
    }
    let paste = out.effects.contains(&Effect::Paste)
        || !out.taken
            && first
            && kind == PointerKind::Down
            && button == 1
            && mouse.middle_paste
            && !modifiers.alt
            && (!mouse.reports || modifiers.shift);
    append(host.pace(out.effects), &mut sent);
    if paste {
        let pasted = host.paste(&mouse.primary).unwrap_or_default();
        append(host.pace(pasted), &mut sent);
    }
    if let Some(want) = step.get("mouse") {
        let got = if !out.taken
            && mouse.reports
            && (!modifiers.shift || modifiers.alt)
            && matches!(kind, PointerKind::Down | PointerKind::Up)
        {
            let phase = if kind == PointerKind::Down {
                "down"
            } else {
                "up"
            };
            serde_json::json!([[phase, button]])
        } else {
            serde_json::json!([])
        };
        if got != *want {
            return Err(format!("mouse: want {want}, got {got}"));
        }
    }
    let got = from_host(&sent)?;
    record(mouse, &got);
    check_events(step, &events(&got))
}

/// Keeps where and how fast each `dragend` says its element was let go.
fn record(mouse: &mut Mouse, got: &[Message]) {
    for m in got {
        let e = m.get("e").unwrap_or("");
        if e != "dragstart" && e != "dragend" {
            continue;
        }
        let Ok(body) = rmp_serde::from_slice::<Value>(&m.payload) else {
            continue;
        };
        let finger = body["finger"].to_string();
        if e == "dragstart" {
            let element = m.get("t").unwrap_or("").to_string();
            mouse.dragged.insert(finger, element);
            continue;
        }
        let pair = |key: &str| Some([body[key][0].as_f64()?, body[key][1].as_f64()?]);
        if let (Some(t), Some(v)) = (pair("translation"), pair("velocity"))
            && let Some(element) = mouse.dragged.remove(&finger)
        {
            mouse.thrown.insert(element, (t, v));
        }
    }
}

/// A wheel where the mouse is, by `by` cells (positive: right and down),
/// as one gesture that ends before the next step (conformance/README).
/// Where the pointer passes through the surface, or there is none, the
/// wheel is over the cells: the terminal's. Its events are read once what
/// it scrolled has come to rest: the frame drawn then, and what that frame
/// tells the program (`view`, SPEC §9.5).
fn wheel_step(host: &mut Host, mouse: &mut Mouse, step: &Value) -> Result<(), String> {
    host.render_dirty(&mut |_, _, _| {});
    let m = Config::default().metrics;
    let by = &step["by"];
    let moves = if by[0].is_array() {
        by.as_array().unwrap().iter().collect::<Vec<_>>()
    } else {
        vec![by]
    };
    let over = host.is_placed(&mouse.surface)
        && (mouse.down.is_some() || host.takes_pointer(&mouse.surface, mouse.x, mouse.y));
    let surface = if over {
        mouse.surface.clone()
    } else {
        String::new()
    };
    let mut terminal = false;
    let mut sent = Vec::new();
    // A touchpad's pixels, or a notched wheel's lines (SPEC §9.9).
    let precise = step.get("precise").and_then(Value::as_bool);
    // The platform's phase, where the step gives it (conformance/README).
    let given = match step.get("phase").and_then(Value::as_str) {
        None => None,
        Some("begin") => Some(ScrollPhase::Begin),
        Some("update") => Some(ScrollPhase::Update),
        Some("end") => Some(ScrollPhase::End),
        Some("cancel") => Some(ScrollPhase::End),
        Some(other) => return Err(format!("unknown phase {other}")),
    };
    let (cw, ch) = (
        f64::from(m.cell_w) / f64::from(m.scale),
        f64::from(m.cell_h) / f64::from(m.scale),
    );
    let wheel = |dx: f64, dy: f64, phase: ScrollPhase| ScrollInput {
        device: if precise == Some(true) {
            Device::Touchpad
        } else {
            Device::Mouse
        },
        x: mouse.x,
        y: mouse.y,
        dx,
        dy,
        unit: if precise == Some(false) {
            ScrollUnit::Lines
        } else {
            ScrollUnit::Pixels
        },
        precise: precise == Some(true),
        phase,
        mods: mods(step),
        ..ScrollInput::default()
    };
    for (i, by) in moves.into_iter().enumerate() {
        let (c, r) = (by[0].as_f64().unwrap(), by[1].as_f64().unwrap());
        let (dx, dy) = if precise == Some(false) {
            (c, r)
        } else {
            (c * cw, r * ch)
        };
        let phase = match (given, precise) {
            (Some(phase), _) => phase,
            (None, Some(true)) if i == 0 && !mouse.wheeling => ScrollPhase::Begin,
            (None, Some(true)) => ScrollPhase::Update,
            _ => ScrollPhase::None,
        };
        // A phased step is a direct touchpad scroll (SPEC §9.13).
        let cells = CellsInput {
            direct: given.is_some(),
            cancel: step["phase"] == "cancel",
            ..CellsInput::default()
        };
        let out = host.scroll_cells(&surface, &wheel(dx, dy, phase), &cells);
        terminal |= !out.taken;
        for e in host.pace(out.effects) {
            if let Effect::Reply(b) = e {
                sent.extend(b);
            }
        }
    }
    // The gesture ends before the next step, and a wheel the host shows
    // comes to rest; a phased step ends only at its own end or cancel.
    let rests = given.is_none() && step.get("rest").and_then(Value::as_bool) != Some(false);
    if rests {
        let end = host.scroll(&surface, &wheel(0.0, 0.0, ScrollPhase::End));
        for e in host.pace(end.effects) {
            if let Effect::Reply(b) = e {
                sent.extend(b);
            }
        }
        if mouse.feedback {
            std::thread::sleep(Duration::from_millis(170));
        }
    }
    mouse.wheeling = match given {
        Some(phase) => phase != ScrollPhase::End,
        None => !rests,
    };
    host.render_dirty(&mut |_, _, _| {});
    let fx = host.take_events();
    for e in host.pace(fx) {
        if let Effect::Reply(b) = e {
            sent.extend(b);
        }
    }
    check_terminal(step, terminal)?;
    let got = from_host(&sent)?;
    record(mouse, &got);
    check_events(step, &events(&got))
}

/// The centre of a step's cell `at`, in device pixels of its surface.
fn cell_centre(step: &Value) -> (f32, f32) {
    let m = Config::default().metrics;
    let at = &step["at"];
    let (c, r) = (at[0].as_f64().unwrap(), at[1].as_f64().unwrap());
    (
        ((c + 0.5) * m.cell_w as f64) as f32,
        ((r + 0.5) * m.cell_h as f64) as f32,
    )
}

/// A mouse's input, as hottyterm passes it: over `surface`, or the cells
/// where it is empty.
#[allow(clippy::too_many_arguments)]
fn mouse_input(
    host: &mut Host,
    surface: &str,
    phase: Phase,
    at: (f32, f32),
    button: u32,
    mods: Mods,
    count: u32,
    context: bool,
) -> hotty_blitz::InputOutcome {
    host.input(
        (!surface.is_empty()).then_some(surface),
        &PointerInput {
            device: Device::Mouse,
            phase,
            x: at.0,
            y: at.1,
            button,
            mods,
            count,
            context,
            ..PointerInput::default()
        },
    )
}

/// Where a touch step's `at` is, in device pixels of its surface: an
/// element's centre, as it is, so that a move as far across as down stays
/// exactly so (conformance/README), or a cell's.
fn touch_at(host: &Host, s: Option<&str>, step: &Value) -> Result<(f32, f32), String> {
    match (step["at"].as_str(), s) {
        (Some(id), Some(s)) => host
            .element_centre(s, id)
            .ok_or(format!("no element #{id} to touch")),
        _ => Ok(cell_centre(step)),
    }
}

/// A finger, as hottyterm passes a touch (conformance/README): each by its
/// label, which is its id. A touch that begins over a surface, where it
/// takes the pointer, goes to `Host::input` with the surface, and one on
/// the screen's cells (a step without `s`) with none, told whether the
/// program reads the mouse; one the terminal is given back scrolls as a
/// finger's pan does (`Host::scroll`), the content following the finger
/// from where the terminal last scrolled with it (the moves it held while
/// the touch was undecided included). A move is one jump. A touch with `s`
/// that the surface lets through is the terminal's: the runner does not
/// know which of the screen's cells it is on. What the step owes the next
/// frame (a gesture's transform) is read after it.
fn touch_step(host: &mut Host, mouse: &mut Mouse, step: &Value) -> Result<(), String> {
    host.render_dirty(&mut |_, _, _| {});
    let mut sent = Vec::new();
    let mut reported: Vec<MouseReport> = Vec::new();
    let keep = |effects: Vec<Effect>, sent: &mut Vec<u8>| {
        for e in effects {
            if let Effect::Reply(b) = e {
                sent.extend(b);
            }
        }
    };
    let mut terminal = false;
    let reports = mouse.reports;
    let label = step["finger"].as_u64().unwrap_or(0);
    let m = Config::default().metrics;
    let origins = mouse.origins.clone();
    // A phase of the finger: what the program hears of it, and whose the
    // touch is then, the program's mouse counting as a surface's.
    let mut phase_of = |host: &mut Host, f: &Finger, phase: Phase, sent: &mut Vec<u8>| {
        if !f.cells && f.surface.is_empty() {
            return Touch::Terminal;
        }
        // A finger's point on a surface is its point on the screen less
        // the cell the surface was placed at (§9.13).
        let (oc, or) = origins.get(&f.surface).copied().unwrap_or_default();
        let origin = (
            f32::from(oc) * m.cell_w as f32,
            f32::from(or) * m.cell_h as f32,
        );
        let out = host.input_cells(
            (!f.cells).then_some(f.surface.as_str()),
            &PointerInput {
                device: Device::Touch,
                id: label,
                phase,
                x: f.at.0,
                y: f.at.1,
                mods: mods(step),
                reports,
                at_screen: true,
                ..PointerInput::default()
            },
            &CellsInput {
                screen: (!f.cells).then_some((f.at.0 + origin.0, f.at.1 + origin.1)),
                ..CellsInput::default()
            },
        );
        keep(host.pace(out.effects), sent);
        reported.extend(out.mouse);
        out.touch
    };
    match step["touch"].as_str().unwrap() {
        "down" => {
            let s = step.get("s").and_then(Value::as_str);
            let at = touch_at(host, s, step)?;
            let f = match s {
                Some(s) => {
                    let over = host.is_placed(s) && host.takes_pointer(s, at.0, at.1);
                    Finger {
                        surface: if over { s.to_string() } else { String::new() },
                        cells: false,
                        at,
                        from: at,
                    }
                }
                None => Finger {
                    surface: String::new(),
                    cells: true,
                    at,
                    from: at,
                },
            };
            phase_of(host, &f, Phase::Down, &mut sent);
            mouse.fingers.insert(label, f);
        }
        "move" => {
            let Some(mut f) = mouse.fingers.remove(&label) else {
                return Err(format!("finger {label} is not down"));
            };
            let s = (!f.surface.is_empty()).then(|| f.surface.clone());
            f.at = touch_at(host, s.as_deref().or(step["s"].as_str()), step)?;
            let touch = phase_of(host, &f, Phase::Move, &mut sent);
            match touch {
                Touch::Terminal => {
                    let (dx, dy) = (f.at.0 - f.from.0, f.at.1 - f.from.1);
                    let moves = (dx.abs() / m.cell_w as f32)
                        .max(dy.abs() / m.cell_h as f32)
                        .ceil()
                        .max(1.0) as u32;
                    let n = moves as f32;
                    for i in 1..=moves {
                        let t = i as f32 / n;
                        let (x, y) = (f.from.0 + dx * t, f.from.1 + dy * t);
                        let out = host.scroll(
                            &f.surface,
                            &ScrollInput {
                                device: Device::Touch,
                                x,
                                y,
                                dx: f64::from(-dx / n / m.scale),
                                dy: f64::from(-dy / n / m.scale),
                                precise: true,
                                ..ScrollInput::default()
                            },
                        );
                        keep(host.pace(out.effects), &mut sent);
                        terminal |= !out.taken;
                    }
                    f.from = f.at;
                }
                Touch::Surface => f.from = f.at,
                Touch::Undecided => {}
            }
            mouse.fingers.insert(label, f);
        }
        "up" => {
            if let Some(f) = mouse.fingers.remove(&label) {
                phase_of(host, &f, Phase::Up, &mut sent);
                let out = host.scroll(
                    &f.surface,
                    &ScrollInput {
                        device: Device::Touch,
                        phase: ScrollPhase::End,
                        ..ScrollInput::default()
                    },
                );
                keep(host.pace(out.effects), &mut sent);
            }
        }
        // The finger stays down until the host takes the touch as a long
        // press: the runner tells the host the gesture directly, where the
        // finger is. On the cells it is the terminal's own.
        "hold" => {
            if let Some(f) = mouse.fingers.remove(&label) {
                phase_of(host, &f, Phase::Hold, &mut sent);
                mouse.fingers.insert(label, f);
            }
        }
        other => return Err(format!("unknown touch {other}")),
    }
    host.render_dirty(&mut |_, _, _| {});
    let fx = host.take_events();
    keep(host.pace(fx), &mut sent);
    check_terminal(step, terminal)?;
    check_mouse(step, &reported)?;
    check_events(step, &events(&from_host(&sent)?))
}

/// A touchpad's pinch where the mouse is (conformance/README), as GTK's
/// touchpad pinch reports it: the scale and the angle since the begin, and
/// how far the fingers' centre moved since the last update.
fn pinch_step(host: &mut Host, mouse: &mut Mouse, step: &Value) -> Result<(), String> {
    host.render_dirty(&mut |_, _, _| {});
    let m = Config::default().metrics;
    let mut sent = Vec::new();
    let phase = match step["pinch"].as_str().unwrap() {
        "begin" => PinchPhase::Begin,
        "update" => PinchPhase::Update,
        "end" => PinchPhase::End,
        "cancel" => PinchPhase::Cancel,
        other => return Err(format!("unknown pinch {other}")),
    };
    if phase == PinchPhase::Begin {
        let over =
            host.is_placed(&mouse.surface) && host.takes_pointer(&mouse.surface, mouse.x, mouse.y);
        let s = if over {
            mouse.surface.clone()
        } else {
            String::new()
        };
        mouse.pinch = Some((s, (0.0, 0.0), 1.0, 0.0));
    }
    let Some((surface, moved, scale, angle)) = mouse.pinch.clone() else {
        return Err("no pinch under way".into());
    };
    let (scale, angle, now) = match phase {
        PinchPhase::Update => {
            let by = &step["by"];
            let (c, r) = (by[0].as_f64().unwrap_or(0.0), by[1].as_f64().unwrap_or(0.0));
            (
                step["scale"].as_f64().unwrap_or(scale),
                step["angle"].as_f64().unwrap_or(angle),
                (
                    (c * f64::from(m.cell_w)) as f32,
                    (r * f64::from(m.cell_h)) as f32,
                ),
            )
        }
        _ => (scale, angle, moved),
    };
    // Over the cells too, where a gesture zone may take it (SPEC §9.13).
    let out = host.pinch_cells(
        &surface,
        &PinchInput {
            phase,
            x: mouse.x,
            y: mouse.y,
            scale,
            angle,
            dx: now.0 - moved.0,
            dy: now.1 - moved.1,
            mods: mods(step),
        },
        &CellsInput::default(),
    );
    for e in host.pace(out.effects) {
        if let Effect::Reply(b) = e {
            sent.extend(b);
        }
    }
    mouse.pinch = (!matches!(phase, PinchPhase::End | PinchPhase::Cancel))
        .then_some((surface, now, scale, angle));
    host.render_dirty(&mut |_, _, _| {});
    let fx = host.take_events();
    for e in host.pace(fx) {
        if let Effect::Reply(b) = e {
            sent.extend(b);
        }
    }
    check_events(step, &events(&from_host(&sent)?))
}

/// What the terminal reported of the mouse's primary button for a touch
/// step, against its `mouse` (absent: not checked), each `[kind, c, r]`.
/// How many moves a terminal reports depends on how the finger moved, so
/// each list keeps only the last move of each run of moves
/// (conformance/README).
fn check_mouse(step: &Value, got: &[MouseReport]) -> Result<(), String> {
    let Some(want) = step.get("mouse") else {
        return Ok(());
    };
    let collapse = |list: Vec<Value>| -> Vec<Value> {
        let mut out: Vec<Value> = Vec::new();
        for r in list {
            if r[0] == "move" && out.last().is_some_and(|l| l[0] == "move") {
                out.pop();
            }
            out.push(r);
        }
        out
    };
    let got = collapse(
        got.iter()
            .map(|m| {
                let kind = match m.kind {
                    PointerKind::Down => "down",
                    PointerKind::Up => "up",
                    PointerKind::Move | PointerKind::Leave => "move",
                };
                serde_json::json!([kind, m.c, m.r])
            })
            .collect(),
    );
    let want = collapse(want.as_array().ok_or("mouse is not a list")?.clone());
    if got == want {
        Ok(())
    } else {
        Err(format!(
            "mouse: want {}, got {}",
            Value::Array(want),
            Value::Array(got)
        ))
    }
}

/// The program writes text to the terminal (conformance/README, Write): the
/// modes the vectors set, which the runner keeps as a terminal does. `CSI ?
/// 9, 1000, 1002 or 1003 h` reports the mouse's buttons and `l` no longer;
/// `CSI ? 1049 h` (or 1047, 47) is the alternate screen and `l` the main
/// one, which the runner tells the host. Other modes (the encoding, `1006`)
/// change nothing here.
fn write_step(host: &mut Host, mouse: &mut Mouse, step: &Value) -> Result<(), String> {
    let text = step["write"].as_str().ok_or("write is not text")?;
    // RIS ends the session, including its resources, as a real terminal
    // calls hotty_host_reset. The vectors also use writes for mouse modes.
    if text.contains("\x1bc") {
        host.reset();
        host.set_cursor(0, 0);
        *mouse = Mouse {
            pressed: mouse.pressed,
            middle_paste: mouse.middle_paste,
            control_click: mouse.control_click,
            ..Mouse::default()
        };
    }
    // The cursor's moves (`CSI r;c H`), where the next placement goes.
    let mut csi = text;
    while let Some(i) = csi.find("\x1b[") {
        csi = &csi[i + 2..];
        let end = csi
            .find(|c: char| !(c.is_ascii_digit() || c == ';'))
            .unwrap_or(csi.len());
        if csi[end..].starts_with('H') {
            let mut n = csi[..end]
                .split(';')
                .map(|v| v.parse::<u16>().unwrap_or(1).max(1) - 1);
            let row = n.next().unwrap_or(0);
            let col = n.next().unwrap_or(0);
            mouse.cursor = (col, row);
            host.set_cursor(col, row);
        }
    }
    let mut rest = text;
    while let Some(i) = rest.find("\x1b[?") {
        rest = &rest[i + 3..];
        let end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == ';'))
            .ok_or("a mode sequence without its end")?;
        let on = match &rest[end..end + 1] {
            "h" => true,
            "l" => false,
            other => return Err(format!("CSI ? … {other} is no mode the runner sets")),
        };
        for mode in rest[..end].split(';') {
            match mode {
                "9" | "1000" | "1002" | "1003" => mouse.reports = on,
                "47" | "1047" | "1049" => {
                    if !on {
                        mouse.alt_taken.clear();
                    }
                    mouse.alt_screen = on;
                }
                _ => {}
            }
        }
        rest = &rest[end + 1..];
    }
    host.set_scroll_modes(mouse.alt_screen, mouse.reports);
    Ok(())
}

/// The program's menu (SPEC §10.7): the level the host shows, or a pick of
/// an item by its name, as a list of commands the terminal has would.
fn menu_step(host: &mut Host, step: &Value) -> Result<(), String> {
    host.render_dirty(&mut |_, _, _| {});
    match step["menu"].as_str().unwrap() {
        "shown" => {
            let got = host.menu_shown().map(|items| {
                Value::Array(
                    items
                        .iter()
                        .map(|i| {
                            serde_json::json!({
                                "key": i.key,
                                "label": i.label,
                                "group": i.group,
                                "enabled": i.enabled,
                            })
                        })
                        .collect(),
                )
            });
            let got = got.unwrap_or(Value::Null);
            if got == step["expect"] {
                Ok(())
            } else {
                Err(format!("menu shown: want {}, got {got}", step["expect"]))
            }
        }
        "pick" => {
            let picked = host
                .menu_pick(step["name"].as_str().unwrap())
                .map(|b| vec![Effect::Reply(b)])
                .unwrap_or_default();
            let mut sent = Vec::new();
            for e in host.pace(picked) {
                if let Effect::Reply(b) = e {
                    sent.extend(b);
                }
            }
            check_events(step, &events(&from_host(&sent)?))
        }
        other => Err(format!("unknown menu step {other}")),
    }
}

fn check_terminal(step: &Value, terminal: bool) -> Result<(), String> {
    match step.get("terminal").and_then(Value::as_bool) {
        Some(want) if want != terminal => Err(format!("terminal: want {want}, got {terminal}")),
        _ => Ok(()),
    }
}

/// A key as the DOM's `KeyboardEvent.key` names it.
fn key_name(name: &str) -> KeyName {
    match name {
        "Enter" => KeyName::Enter,
        "Tab" => KeyName::Tab,
        "Backspace" => KeyName::Backspace,
        "Delete" => KeyName::Delete,
        "Escape" => KeyName::Escape,
        "ArrowLeft" => KeyName::Left,
        "ArrowRight" => KeyName::Right,
        "ArrowUp" => KeyName::Up,
        "ArrowDown" => KeyName::Down,
        "Home" => KeyName::Home,
        "End" => KeyName::End,
        "PageUp" => KeyName::PageUp,
        "PageDown" => KeyName::PageDown,
        " " => KeyName::Space,
        "ContextMenu" => KeyName::Other,
        s if s.chars().count() == 1 => KeyName::Char(s.to_string()),
        _ => KeyName::Other,
    }
}

/// The physical key a US keyboard has a character on.
fn us_physical(c: &str) -> Option<String> {
    let c = c.chars().next()?;
    Some(match c {
        'a'..='z' => format!("key_{c}"),
        'A'..='Z' => format!("key_{}", c.to_ascii_lowercase()),
        '0'..='9' => format!("digit_{c}"),
        ' ' => "space".into(),
        '-' => "minus".into(),
        '=' => "equal".into(),
        _ => return None,
    })
}

/// The bytes a legacy terminal sends for a key, none for a key with
/// `super`.
fn legacy_bytes(key: &Key) -> Option<Vec<u8>> {
    let m = key.mods;
    if m.super_ {
        return None;
    }
    let bits = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.ctrl);
    let csi = |fin: &str, tilde: Option<u8>| -> Vec<u8> {
        match (tilde, bits) {
            (None, 1) => format!("\x1b[{fin}"),
            (None, b) => format!("\x1b[1;{b}{fin}"),
            (Some(n), 1) => format!("\x1b[{n}~"),
            (Some(n), b) => format!("\x1b[{n};{b}~"),
        }
        .into_bytes()
    };
    let plain: Vec<u8> = match &key.name {
        KeyName::Up => return Some(csi("A", None)),
        KeyName::Down => return Some(csi("B", None)),
        KeyName::Right => return Some(csi("C", None)),
        KeyName::Left => return Some(csi("D", None)),
        KeyName::Home => return Some(csi("H", None)),
        KeyName::End => return Some(csi("F", None)),
        KeyName::Delete => return Some(csi("", Some(3))),
        KeyName::PageUp => return Some(csi("", Some(5))),
        KeyName::PageDown => return Some(csi("", Some(6))),
        KeyName::Tab if m.shift => return Some(b"\x1b[Z".to_vec()),
        KeyName::Tab => vec![9],
        KeyName::Enter => vec![13],
        KeyName::Escape => vec![27],
        KeyName::Backspace => vec![0x7f],
        KeyName::Space if m.ctrl => vec![0],
        KeyName::Space => vec![b' '],
        KeyName::Char(c) if m.ctrl => {
            let b = c.to_ascii_lowercase().bytes().next()?;
            vec![match b {
                b'a'..=b'z' => b - 0x60,
                _ => return None,
            }]
        }
        KeyName::Char(c) => c.as_bytes().to_vec(),
        KeyName::Other => {
            return match key.names().as_slice() {
                [name] if name == "context_menu" => Some(csi("", Some(29))),
                [name] if name == "shift+f10" => Some(csi("", Some(21))),
                _ => None,
            };
        }
    };
    Some(if m.alt {
        [&[0x1b][..], &plain].concat()
    } else {
        plain
    })
}

/// Offer the physical and character names where the terminal sees a press.
fn offered_press(host: &mut Host, surface: &str, key: &Key) -> hotty_blitz::KeyOutcome {
    let m = key.mods;
    let types_text = matches!(key.name, KeyName::Char(_)) && !m.ctrl && !m.super_;
    if types_text {
        return hotty_blitz::KeyOutcome::default();
    }
    let bits = hotty::keys::KeyParts::new(m.super_, m.ctrl, m.alt, m.shift, "").mods;
    let (physical, other) = match &key.name {
        KeyName::Char(c) => (
            us_physical(c).map(|value| hotty::keys::KeyParts { mods: bits, value }.name()),
            key.spec_name(),
        ),
        _ => (key.names().into_iter().next(), None),
    };
    host.key_pressed(
        surface,
        physical.as_deref().unwrap_or(""),
        other.as_deref().unwrap_or(""),
    )
}

/// A key pressed where the keyboard is: the surface that has it, or else
/// the terminal (conformance/README). A key that reaches the program as a
/// command it took is not the terminal's (SPEC §10.6).
fn key_step(host: &mut Host, mouse: &Mouse, step: &Value) -> Result<(), String> {
    host.render_dirty(&mut |_, _, _| {});
    let key = Key {
        name: key_name(step["key"].as_str().unwrap()),
        names: Vec::new(),
        mods: mods(step),
    };
    let raw = step["key"].as_str().unwrap();
    let context = raw == "ContextMenu" && key.mods == Mods::default();
    let shift_f10 = raw == "F10"
        && key.mods
            == (Mods {
                shift: true,
                ..Mods::default()
            });
    let key = if context || shift_f10 {
        Key::from_spec_name(if context { "context_menu" } else { "shift+f10" }).unwrap_or(key)
    } else {
        key
    };
    let name = key.names().into_iter().next().unwrap_or_default();
    let mut sent = Vec::new();
    let append = |effects: Vec<Effect>, sent: &mut Vec<u8>| {
        for e in effects {
            if let Effect::Reply(b) = e {
                sent.extend(b);
            }
        }
    };
    let surface = host.focused_surface().map(str::to_string);
    let mut terminal = !matches!(host.copy_key(&name, ""), CopyKey::Copy(_));
    if terminal && let Some(s) = &surface {
        let out = if mouse.pressed {
            offered_press(host, s, &key)
        } else {
            host.key(s, &key)
        };
        terminal = !out.consumed;
        append(host.pace(out.effects), &mut sent);
    }
    let taken = if mouse.alt_screen {
        &mouse.alt_taken
    } else {
        &mouse.taken
    };
    if terminal
        && let Some(c) = host.edit_command(&name, "")
        && taken.contains(&c)
    {
        append(host.send_command(&c, Some(&name), None, false), &mut sent);
        host.command_key_sent(&name);
        terminal = false;
    }
    if terminal
        && mouse.pressed
        && let Some(s) = &surface
        && let Some(bytes) = legacy_bytes(&key)
    {
        let out = host.key_bytes(s, &bytes);
        terminal = !out.consumed;
        append(host.pace(out.effects), &mut sent);
    }
    if terminal
        && (context || shift_f10)
        && let Some(s) = &surface
    {
        let effects = host.menu_key(s, shift_f10);
        terminal = effects.is_empty();
        append(host.pace(effects), &mut sent);
    }
    // A key that reaches the cells may hide the level shown (SPEC §10.7).
    if terminal {
        host.cells_key(&name, "");
        // The key's bytes go to the program after what is held (SPEC §9.10).
        append(host.flush_held(), &mut sent);
    }
    // A key's scroll comes to rest at once: the frame drawn then, and what
    // that frame tells the program (`view`, SPEC §9.5), as for a wheel.
    host.render_dirty(&mut |_, _, _| {});
    let fx = host.take_events();
    for e in host.pace(fx) {
        if let Effect::Reply(b) = e {
            sent.extend(b);
        }
    }
    check_terminal(step, terminal)?;
    check_events(step, &events(&from_host(&sent)?))
}

/// Whether a body's value `v`, at `at`, is of the type `t` gives
/// (conformance/README, Send): `"int"`, `"float"`, `"str"` or `"bool"`;
/// `[T]`, an array of T; `{"name": T, …}`, a map with those fields, and
/// `{"*": T}`, a map of any names to T. A field the map lacks, or one `t`
/// does not name, is not checked. An int is not a float, whole or not.
fn check_type(v: &Value, t: &Value, at: &str) -> Result<(), String> {
    let is = match t {
        Value::String(name) => match name.as_str() {
            "int" => v.is_i64() || v.is_u64(),
            "float" => v.is_f64(),
            "str" => v.is_string(),
            "bool" => v.is_boolean(),
            _ => return Err(format!("{at}: no type {t}")),
        },
        Value::Array(of) => {
            let [of] = of.as_slice() else {
                return Err(format!("{at}: an array's type names one type, not {t}"));
            };
            if let Some(a) = v.as_array() {
                for (i, x) in a.iter().enumerate() {
                    check_type(x, of, &format!("{at}[{i}]"))?;
                }
            }
            v.is_array()
        }
        Value::Object(fields) => {
            if let Some(m) = v.as_object() {
                for (k, x) in m {
                    if let Some(of) = fields.get(k).or_else(|| fields.get("*")) {
                        check_type(x, of, &format!("{at}.{k}"))?;
                    }
                }
            }
            v.is_object()
        }
        _ => return Err(format!("{at}: no type {t}")),
    };
    if is {
        Ok(())
    } else {
        Err(format!("{at} is not {t}: {v}"))
    }
}

/// What the host shows for an element, which `inspect` never does
/// (conformance/README, Look).
fn look_step(host: &mut Host, mouse: &mut Mouse, step: &Value) -> Result<(), String> {
    let at = &step["look"];
    let (s, id) = (at[0].as_str().unwrap(), at[1].as_str().unwrap());
    host.render_dirty(&mut |_, _, _| {});
    if step["rest"].as_bool() == Some(true) {
        // The wheel's rest, then past any coast's and ease's.
        std::thread::sleep(Duration::from_millis(170));
        host.render_dirty(&mut |_, _, _| {});
        host.animate(Instant::now() + Duration::from_secs(10));
        host.render_dirty(&mut |_, _, _| {});
        mouse.wheeling = false;
    }
    let mut sent = Vec::new();
    let fx = host.take_events();
    for e in host.pace(fx) {
        if let Effect::Reply(b) = e {
            sent.extend(b);
        }
    }
    let got = from_host(&sent)?;
    record(mouse, &got);
    check_events(step, &events(&got))?;
    let want = step["expect"].as_object().ok_or("look without expect")?;
    let names: Vec<String> = want
        .get("props")
        .and_then(Value::as_object)
        .map(|p| p.keys().cloned().collect())
        .unwrap_or_default();
    let got = host
        .look(s, id, &names)
        .ok_or_else(|| format!("#{id}: no such element"))?;
    let m = Config::default().metrics;
    for (key, want) in want {
        match key.as_str() {
            "props" => {
                for (name, got) in names.iter().zip(&got.properties) {
                    let want = &want[name];
                    let cell = match name.as_str() {
                        "--hotty-translate-x" | "--hotty-origin-x" => {
                            Some(f64::from(m.cell_w) / f64::from(m.scale))
                        }
                        "--hotty-translate-y" | "--hotty-origin-y" => {
                            Some(f64::from(m.cell_h) / f64::from(m.scale))
                        }
                        _ => None,
                    };
                    let number = got.as_deref().and_then(|v| v.trim().parse::<f64>().ok());
                    let same = if let Some(rate) = want["rest"].as_f64() {
                        let axis = usize::from(name.ends_with("-y"));
                        mouse.thrown.get(id).zip(number).is_some_and(|((t, v), g)| {
                            (g - (t[axis] - v[axis] / rate.ln())).abs() <= 1.0
                        })
                    } else {
                        match (want.as_f64(), number) {
                            _ if want.as_bool() == Some(true) => got.is_some(),
                            (None, _) => want.is_null() && got.is_none(),
                            (Some(w), Some(g)) => match cell {
                                Some(cell) => (g - w * cell).abs() <= 1.0,
                                None if w.abs() < 1.0 => (g - w).abs() <= 0.01,
                                None => (g - w).abs() <= w.abs() * 0.01,
                            },
                            (Some(_), None) => false,
                        }
                    };
                    if !same {
                        return Err(format!("#{id} {name}: want {want}, got {got:?}"));
                    }
                }
            }
            "attrs" => {
                for (name, want) in want.as_object().ok_or("attrs")? {
                    let got = match name.as_str() {
                        "aria-busy" => &got.busy,
                        "data-hotty-moving" => &got.moving,
                        _ => return Err(format!("#{id} attrs: {name} is not the host's")),
                    };
                    if want.as_str() != got.as_deref() {
                        return Err(format!("#{id} {name}: want {want}, got {got:?}"));
                    }
                }
            }
            "ink" if want.as_bool() == Some(got.ink) => {}
            _ => return Err(format!("#{id} {key}: want {want}, got {got:?}")),
        }
    }
    Ok(())
}

fn run_step(host: &mut Host, mouse: &mut Mouse, step: &Value) -> Result<(), String> {
    if step.get("pointer").is_some() {
        pointer_step(host, mouse, step)
    } else if step.get("touch").is_some() {
        touch_step(host, mouse, step)
    } else if step.get("pinch").is_some() {
        pinch_step(host, mouse, step)
    } else if step.get("key").is_some() {
        key_step(host, mouse, step)
    } else if let Some(text) = step["primary"].as_str() {
        mouse.primary = text.to_string();
        Ok(())
    } else if step.get("write").is_some() {
        write_step(host, mouse, step)
    } else if step.get("menu").is_some() {
        menu_step(host, step)
    } else if let Some(ctl) = step.get("send") {
        let mut control = Control::default();
        for (k, v) in ctl.as_object().unwrap() {
            control.set(k, v.as_str().unwrap());
        }
        // Text, bytes that are not UTF-8, or a msgpack body written from
        // its JSON, its floats floats.
        let payload = match (step.get("body"), step.get("payload_b64")) {
            (Some(body), _) => rmp_serde::to_vec_named(body).unwrap(),
            (None, Some(b64)) => BASE64_STANDARD.decode(b64.as_str().unwrap()).unwrap(),
            (None, None) => step
                .get("payload")
                .and_then(Value::as_str)
                .unwrap_or("")
                .as_bytes()
                .to_vec(),
        };
        // A placement is at the cursor.
        if let (Some("place"), Some(s)) = (control.get("a"), control.get("s")) {
            mouse.origins.insert(s.to_string(), mouse.cursor);
        }
        // Through the wire, as a program sends it.
        let (cmds, _) = decode(hotty::encode(&control, &payload).as_bytes());
        let mut sent = Vec::new();
        for cmd in &cmds {
            let fx = host.handle(cmd);
            for e in host.pace(fx) {
                match e {
                    Effect::Reply(b) => sent.extend(b),
                    Effect::Edit(names) if mouse.alt_screen => mouse.alt_taken = names,
                    Effect::Edit(names) => mouse.taken = names,
                    _ => {}
                }
            }
        }
        // The frame a terminal draws after the command, and what drawing it
        // tells the program (`fit`, SPEC §5.2); then two more, drawn in
        // full, to see one event too many (conformance/README).
        for frame in 0..3 {
            if frame > 0 {
                host.repaint();
            }
            host.render_dirty(&mut |_, _, _| {});
            let fx = host.take_events();
            for e in host.pace(fx) {
                if let Effect::Reply(b) = e {
                    sent.extend(b);
                }
            }
        }
        let msgs = from_host(&sent)?;
        check_events(step, &events(&msgs))?;
        let replies: Vec<&Message> = msgs.iter().filter(|c| c.get("a") != Some("ev")).collect();
        match step.get("reply") {
            None => Ok(()),
            Some(Value::Null) if replies.is_empty() => Ok(()),
            Some(Value::Null) => Err(format!(
                "expected no reply, got {:?}",
                replies[0].control.to_string()
            )),
            Some(want) => {
                let got = replies.first().ok_or("expected a reply, got none")?;
                let body = read_body(&got.payload)?;
                for (k, v) in want.as_object().unwrap() {
                    if k == "types" {
                        check_type(&body, v, "body").map_err(|e| {
                            format!("reply types: {e} ({})", got.control.to_string())
                        })?;
                        continue;
                    }
                    if k == "body" {
                        // Fields the body of an `a=ok` must have, equal as
                        // values, each of its type (conformance/README):
                        // an int is not a float, whole or not. Fields it
                        // does not name are not checked.
                        if got.get("a") != Some("ok") {
                            return Err(format!(
                                "reply body: want the body of an a=ok, got {}",
                                got.control.to_string()
                            ));
                        }
                        for (f, want) in v.as_object().unwrap() {
                            let have = body.get(f).unwrap_or(&Value::Null);
                            if have != want {
                                return Err(format!(
                                    "reply body {f}: want {want}, got {have} ({})",
                                    got.control.to_string()
                                ));
                            }
                        }
                        continue;
                    }
                    // `null`: the key must be absent (README), as `have` is None.
                    let have = match k.as_str() {
                        "code" | "detail" => {
                            body.get(k).and_then(Value::as_str).map(str::to_string)
                        }
                        _ => got.get(k).map(str::to_string),
                    };
                    if have.as_deref() != v.as_str() {
                        return Err(format!(
                            "reply {k}: want {v}, got {have:?} ({})",
                            got.control.to_string()
                        ));
                    }
                }
                Ok(())
            }
        }
    } else if step.get("look").is_some() {
        look_step(host, mouse, step)
    } else if let Some(at) = step.get("inspect") {
        let (s, id) = (at[0].as_str().unwrap(), at[1].as_str().unwrap());
        let got = host.inspect(s, id);
        match (step.get("expect"), got) {
            (Some(Value::Null), None) => Ok(()),
            (Some(Value::Null), Some(g)) => Err(format!("#{id}: want no element, got {g}")),
            (Some(_), None) => Err(format!("#{id}: no such element")),
            (Some(want), Some(g)) => {
                for (k, v) in want.as_object().unwrap() {
                    if g.get(k) != Some(v) {
                        return Err(format!(
                            "#{id} {k}: want {v}, got {}",
                            g.get(k).unwrap_or(&Value::Null)
                        ));
                    }
                }
                Ok(())
            }
            (None, _) => Err("inspect without expect".into()),
        }
    } else {
        Err(format!("unknown step {step}"))
    }
}

/// The version is the spec's (gov P-5 rule 6): the package's MAJOR.MINOR,
/// which the capabilities send in `version`, is the highest hotty version the
/// host speaks and the one the vectors are for. hotty 0.13 is hotty-blitz
/// 0.13.x, which speaks 0.11 and 0.12 as well (HOST.md §5).
#[test]
fn the_version_is_the_specs() {
    let pkg = env!("CARGO_PKG_VERSION");
    let minor = pkg.split('.').take(2).collect::<Vec<_>>().join(".");
    assert_eq!(
        minor,
        hotty_blitz::VERSION,
        "hotty-blitz {pkg} is not a version of hotty {}",
        hotty_blitz::VERSION
    );
    assert_eq!(
        vectors()["version"],
        hotty_blitz::VERSION,
        "the vectors are for another hotty version"
    );
}

#[test]
fn protocol_vectors() {
    let v = vectors();
    let mut failures = Vec::new();
    let mut skipped = 0;
    let mut ran = 0;
    for vector in v["vectors"].as_array().unwrap() {
        // This runner passes the pointer through, counts clicks, takes edit
        // commands, shows menus, draws backdrops and reports the mouse as
        // hottyterm does, and hotty-blitz sends hover, scrolls, takes touch,
        // drags in steps, takes drop targets, tells `view`, keeps a history
        // for its text fields, takes a touchpad's pinch and how its fingers move,
        // shows local feedback, moves a stage's views, cuts holes for native
        // cells, and speaks 0.11 as well.
        let has = |r: &Value| {
            matches!(
                r.as_str(),
                Some(
                    "passthrough"
                        | "hover"
                        | "count"
                        | "menu"
                        | "backdrop"
                        | "touch"
                        | "commands"
                        | "mouse"
                        | "undo"
                        | "scroll"
                        | "steps"
                        | "drop"
                        | "view"
                        | "pressed"
                        | "speaks-0.11"
                        | "pinch"
                        | "pinch-pan"
                        | "middle-paste"
                        | "paste-field"
                        | "menu-key"
                        | "control-click"
                        | "layout"
                        | "feedback"
                        | "motion"
                        | "cells"
                        | "zones"
                        | "padswipe"
                )
            )
        };
        let runs = match vector.get("requires") {
            None => true,
            Some(Value::Array(all)) => all.iter().all(has),
            Some(r) => has(r),
        };
        if !runs {
            skipped += 1;
            continue;
        }
        ran += 1;
        let requires = |name: &str| match vector.get("requires") {
            Some(Value::Array(all)) => all.iter().any(|r| r == name),
            Some(r) => r == name,
            None => false,
        };
        let mut host = Host::new(Config::default());
        host.set_passthrough(true);
        host.set_counts(true);
        host.set_backdrops(true);
        // The vectors write nothing that moves the cursor.
        host.set_native_cells(true);
        host.set_cursor(0, 0);
        // What a paced surface holds is the same on every host (SPEC §16).
        host.set_pace_window_one(true);
        // Its terminal takes edit commands and shows menus.
        host.set_keys(KeySettings {
            commands: true,
            menus: true,
            ..KeySettings::default()
        });
        let mut mouse = Mouse {
            pressed: requires("pressed") || requires("commands"),
            middle_paste: requires("middle-paste"),
            control_click: requires("control-click"),
            feedback: requires("feedback"),
            ..Mouse::default()
        };
        host.set_middle_paste(mouse.middle_paste);
        // Input over cells, where the vector requires it (SPEC §9.13).
        host.set_zones(
            requires("zones") || requires("padswipe"),
            requires("padswipe"),
        );
        host.set_context_menu_on_release(false);
        for (i, step) in vector["steps"].as_array().unwrap().iter().enumerate() {
            if let Err(e) = run_step(&mut host, &mut mouse, step) {
                failures.push(format!(
                    "{} (step {}): {e}",
                    vector["name"].as_str().unwrap(),
                    i + 1
                ));
                break;
            }
        }
    }
    eprintln!(
        "host vectors: {ran} run, {skipped} skipped, {} failed",
        failures.len()
    );
    // It has every feature and platform capability a vector may require.
    assert!(
        skipped == 0 && failures.is_empty(),
        "{skipped} vector(s) skipped; {} vector(s) failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The decode vector whose name starts with `name`: each body's bytes,
/// and the message it is in.
fn decode_vector(v: &Value, name: &str) -> Vec<(Vec<u8>, Value)> {
    let d = v["decode"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"].as_str().unwrap().starts_with(name))
        .unwrap_or_else(|| panic!("no decode vector \"{name}…\""));
    let unhex = |s: &str| -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    };
    let bodies = d["bodies"].as_array().unwrap();
    let messages = d["messages"].as_array().unwrap();
    bodies
        .iter()
        .zip(messages)
        .map(|(b, m)| (unhex(b["hex"].as_str().unwrap()), m.clone()))
        .collect()
}

/// The reader the tests check the host's bodies with fails every body the
/// decode vectors have an SDK fail for what no host sends (SDK.md §3.9),
/// and reads the ints at the edge of what a body carries, and one name in
/// two maps: so a body the host sends that holds what it must not fails a
/// test.
#[test]
fn the_reader_fails_what_no_host_sends() {
    let v = vectors();
    let mut failed = 0;
    for (b, m) in decode_vector(&v, "a body that holds, anywhere") {
        // Each is a reply whose capabilities decode or not, or the event
        // whose detail does not.
        let decodes = m.get("caps").is_some_and(|c| !c.is_null());
        match (decodes, read_body(&b)) {
            (false, Err(_)) => failed += 1,
            (false, Ok(v)) => panic!("{b:02x?} reads as {v}"),
            // A timestamp msgpack defines, which an SDK skips in a field it
            // does not know, but no field has a host send.
            (true, Err(e)) if e.contains("no field of hotty 0.2") => {}
            (true, Err(e)) => panic!("{e}"),
            (true, Ok(_)) => {}
        }
    }
    assert_eq!(failed, 18);
}

/// What the tests check a host's body with, the reader and then a reply's
/// `types`, fails every body of the decode vector of a field holding
/// another kind of value than its type (SDK.md §3.9): the reader fails bin
/// and extensions, as no field has a host send one, and the types of "the
/// capabilities are each of their type" an array where a capability is a
/// map, or a map where it is an array. An event's body has no `types`: the
/// reader must fail it.
#[test]
fn the_reader_and_the_types_fail_another_kind() {
    let v = vectors();
    let types = v["vectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| {
            t["name"]
                .as_str()
                .unwrap()
                .starts_with("the capabilities are each of their type")
        })
        .and_then(|t| t["steps"][0]["reply"].get("types"))
        .expect("the capabilities' types");
    let mut failed = 0;
    for (b, m) in decode_vector(&v, "a field a reader knows holding another kind") {
        match (read_body(&b), m.get("caps")) {
            (Err(_), _) => {}
            (Ok(body), Some(_)) => assert!(
                check_type(&body, types, "body").is_err(),
                "{body} is of its types"
            ),
            (Ok(body), None) => panic!("{body} reads, and has no types"),
        }
        failed += 1;
    }
    assert_eq!(failed, 8);
}

#[test]
fn wire_vectors() {
    let v = vectors();
    let mut failures = Vec::new();
    for w in v["wire"].as_array().unwrap() {
        let name = w["name"].as_str().unwrap();
        let (cmds, invalid) = decode(w["stream"].as_str().unwrap().as_bytes());
        let want = w["commands"].as_array().unwrap();
        if cmds.len() != want.len() || invalid != w["invalid"].as_u64().unwrap() as usize {
            failures.push(format!(
                "{name}: {} commands and {invalid} invalid",
                cmds.len()
            ));
            continue;
        }
        for (c, want) in cmds.iter().zip(want) {
            for (k, v) in want["control"].as_object().unwrap() {
                if c.get(k) != v.as_str() {
                    failures.push(format!("{name}: {k} is {:?}", c.get(k)));
                }
            }
            if c.get("m").is_some() || c.get("o").is_some() {
                failures.push(format!("{name}: m or o survived decoding"));
            }
            if std::str::from_utf8(&c.payload).ok() != want["payload"].as_str() {
                failures.push(format!(
                    "{name}: payload {:?}",
                    String::from_utf8_lossy(&c.payload)
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The keys section (SPEC §10.4): what hotty::keys reads from the terminal,
/// and the names it reads from documents.
#[test]
fn keys_vectors() {
    let v = vectors();
    let mut failures = Vec::new();
    for k in v["keys"].as_array().unwrap() {
        let name = k["name"].as_str().unwrap();
        if let Some(input) = k.get("input") {
            let got = hotty::keys::decode_keys(input.as_str().unwrap().as_bytes());
            let want: Vec<Option<String>> = k["keys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|w| w.as_str().map(str::to_string))
                .collect();
            if got != want {
                failures.push(format!("{name}: {got:?}, want {want:?}"));
            }
        } else if k.get("text").is_some() {
            let got = hotty::keys::key_text(k["key"].as_str().unwrap());
            let want = k["text"].as_str().map(str::to_string);
            if got != want {
                failures.push(format!("{name}: {got:?}, want {want:?}"));
            }
        } else {
            // `read` vectors are the default reading; `mod` ones are read on
            // a platform whose `mod` is the one named.
            let got = match k.get("mod").and_then(Value::as_str) {
                Some(m) => {
                    let p = hotty::keys::Platform::new(if m == "super" {
                        hotty::keys::Mod::Super
                    } else {
                        hotty::keys::Mod::Ctrl
                    });
                    hotty::keys::read_key(&p, k["key"].as_str().unwrap())
                }
                None => hotty::keys::parse_key(k["key"].as_str().unwrap()),
            };
            let want = k["canon"].as_str().map(str::to_string);
            if got != want {
                failures.push(format!("{name}: {got:?}, want {want:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The keymap section (SPEC §10.2).
#[test]
fn keymap_vectors() {
    use hotty::keys;
    let v = vectors();
    let mut failures = Vec::new();
    for k in v["keymap"].as_array().unwrap() {
        let name = k["name"].as_str().unwrap();
        let terminal = k.get("terminal_keys").and_then(Value::as_bool) == Some(true);
        // The platform (conformance/README): `ctrl`, with the default
        // edit shortcuts, where absent.
        let p = k.get("platform");
        let platform = keys::Platform {
            modifier: if p.and_then(|p| p.get("mod")).and_then(Value::as_str) == Some("super") {
                keys::Mod::Super
            } else {
                keys::Mod::Ctrl
            },
            edit: p
                .and_then(|p| p.get("edit"))
                .and_then(Value::as_object)
                .map(|e| {
                    keys::EDIT_ACTIONS
                        .iter()
                        .map(|a| {
                            let ks = e.get(*a).and_then(Value::as_array).into_iter().flatten();
                            (
                                a.to_string(),
                                ks.map(|k| k.as_str().unwrap().to_string()).collect(),
                            )
                        })
                        .collect()
                }),
        };
        if let Some(want) = k["format"].as_str() {
            let value = k["parse"].as_str().unwrap_or(keys::TERMINAL_KEYS);
            let got = keys::parse_keymap(&platform, value).format();
            if got != want {
                failures.push(format!("{name}: got {got:?}, want {want:?}"));
            }
            continue;
        }
        let mut values: Vec<&str> = if terminal {
            vec![keys::TERMINAL_KEYS]
        } else {
            vec![]
        };
        values.extend(
            k["inner"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| v.as_str().unwrap()),
        );
        let reader = match k["reader"].as_str() {
            Some("input") => keys::Reader::Input,
            Some("multiline") => keys::Reader::Multiline,
            Some("button") => keys::Reader::Button,
            Some("select") => keys::Reader::Select,
            Some("date") => keys::Reader::Date,
            Some("selection") => keys::Reader::Selection,
            Some("element") => keys::Reader::Element,
            other => panic!("unknown reader {other:?} in {name}"),
        };
        let m = keys::resolve(&platform, reader, k["own"].as_str().unwrap_or(""), values);
        let expects = |field| {
            k.get(field)
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
        };
        for (field, check) in [
            (
                "lookup",
                keys::Keymap::lookup
                    as for<'a, 'b> fn(&'a keys::Keymap, &'b str) -> Option<&'a str>,
            ),
            ("scroll", keys::Keymap::scroll),
        ] {
            for (key, want) in expects(field) {
                let got = check(&m, key);
                if got != want.as_str() {
                    failures.push(format!("{name}: {key}: {field} got {got:?}, want {want:?}"));
                }
            }
        }
        for (field, check) in [
            (
                "program",
                keys::Keymap::program as fn(&keys::Keymap, &str) -> bool,
            ),
            ("prefix", keys::Keymap::prefix),
            ("binds", keys::Keymap::binds),
            ("selects", keys::Keymap::selects),
        ] {
            for (key, want) in expects(field) {
                let got = check(&m, key);
                if Some(got) != want.as_bool() {
                    failures.push(format!("{name}: {key}: {field} got {got}, want {want}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The edit section, in a field of a surface: an input, a password input or
/// a textarea showing `rows` rows, in a monospace font and wide enough not
/// to wrap, so that its rows are its lines and a place along them is a
/// count of characters, as the vectors have them.
#[test]
fn edit_vectors() {
    let v = vectors();
    let mut failures = Vec::new();
    for e in v["edit"].as_array().unwrap() {
        let name = e["name"].as_str().unwrap();
        let f = &e["field"];
        let flag = |k: &str| f.get(k).and_then(Value::as_bool) == Some(true);
        let rows = f.get("rows").and_then(Value::as_u64).unwrap_or(1);
        let field = if flag("multiline") {
            format!("<textarea id=f cols=60 rows={rows}></textarea>")
        } else if flag("password") {
            "<input id=f type=password size=60>".to_string()
        } else {
            "<input id=f size=60>".to_string()
        };
        let html = format!(
            "<style>body{{margin:0}}input,textarea{{font:16px monospace;white-space:pre;padding:0;border:0}}</style>{field}"
        );
        let mut host = Host::new(Config::default());
        let send = |host: &mut Host, pairs: &[(&str, &str)], payload: &str| {
            let mut c = Control::default();
            for &(k, v) in pairs {
                c.set(k, v);
            }
            let (cmds, _) = decode(hotty::encode(&c, payload.as_bytes()).as_bytes());
            for cmd in &cmds {
                host.handle(cmd);
            }
            host.render_dirty(&mut |_, _, _| {});
        };
        send(&mut host, &[("a", "doc"), ("s", "x"), ("q", "2")], &html);
        send(
            &mut host,
            &[
                ("a", "place"),
                ("s", "x"),
                ("c", "80"),
                ("r", "10"),
                ("q", "2"),
            ],
            "",
        );
        send(
            &mut host,
            &[("a", "focus"), ("s", "x"), ("t", "f"), ("q", "2")],
            "",
        );
        let caret = f["caret"].as_u64().unwrap() as usize;
        let anchor = f
            .get("anchor")
            .and_then(Value::as_u64)
            .map_or(caret, |a| a as usize);
        host.set_text_field("x", "f", f["value"].as_str().unwrap(), anchor, caret);
        host.render_dirty(&mut |_, _, _| {});
        let (mut value, _) = host.text_field("x", "f").unwrap();
        for (i, st) in e["steps"].as_array().unwrap().iter().enumerate() {
            let what = match st.get("select").and_then(Value::as_array) {
                Some(s) => format!("select {s:?}"),
                None => st
                    .get("do")
                    .or(st.get("extend"))
                    .or(st.get("type"))
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string(),
            };
            if let Some(a) = st.get("do").and_then(Value::as_str) {
                host.text_action("x", a, false);
            } else if let Some(a) = st.get("extend").and_then(Value::as_str) {
                host.text_action("x", a, true);
            } else if let Some(s) = st.get("select").and_then(Value::as_array) {
                let at = |i: usize| s[i].as_u64().unwrap() as usize;
                host.set_text_field("x", "f", &value, at(0), at(1));
            } else {
                for ch in unicode_chars(&what) {
                    host.key(
                        "x",
                        &Key {
                            name: KeyName::Char(ch),
                            names: Vec::new(),
                            mods: Mods::default(),
                        },
                    );
                }
            }
            host.render_dirty(&mut |_, _, _| {});
            let (got, caret) = host.text_field("x", "f").unwrap();
            let changed = got != value;
            value = got.clone();
            let mut bad = Vec::new();
            if let Some(w) = st.get("value").and_then(Value::as_str)
                && got != w
            {
                bad.push(format!("value {got:?}, want {w:?}"));
            }
            if let Some(w) = st.get("caret").and_then(Value::as_u64)
                && caret != w as usize
            {
                bad.push(format!("caret {caret}, want {w}"));
            }
            let anchor = host.text_anchor("x", "f").unwrap();
            if let Some(w) = st.get("anchor").and_then(Value::as_u64)
                && anchor != w as usize
            {
                bad.push(format!("anchor {anchor}, want {w}"));
            }
            if let Some(w) = st.get("changed").and_then(Value::as_bool)
                && changed != w
            {
                bad.push(format!("changed {changed}, want {w}"));
            }
            if !bad.is_empty() {
                failures.push(format!(
                    "{name} (step {}, {what}): {}",
                    i + 1,
                    bad.join(", ")
                ));
                break;
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Text as the keys that type it: a grapheme cluster each.
fn unicode_chars(s: &str) -> Vec<String> {
    use unicode_segmentation::UnicodeSegmentation;
    s.graphemes(true).map(str::to_string).collect()
}

#[test]
fn a_taken_edit_shortcut_wins_over_the_optional_menu_key() {
    use serde_json::json;

    let mut host = Host::new(Config::default());
    host.set_keys(KeySettings {
        commands: true,
        platform: hotty::keys::Platform {
            edit: Some(vec![("copy".into(), vec!["context_menu".into()])]),
            ..Default::default()
        },
        ..Default::default()
    });
    for (pairs, data) in [
        (
            vec![("a", "doc"), ("s", "x")],
            "<button id=b data-on=contextmenu>menu</button>",
        ),
        (
            vec![("a", "place"), ("s", "x"), ("c", "12"), ("r", "3")],
            "",
        ),
        (vec![("a", "focus"), ("s", "x"), ("t", "b")], ""),
    ] {
        host.handle(&Message::new(
            pairs.into_iter().collect(),
            data.as_bytes().to_vec(),
        ));
    }
    let mut mouse = Mouse {
        pressed: true,
        alt_screen: true,
        alt_taken: vec!["copy".into()],
        ..Default::default()
    };
    key_step(
        &mut host,
        &mouse,
        &json!({"key":"ContextMenu","terminal":false,"events":[
            {"e":"command","detail":{"name":"copy","key":"context_menu"}}
        ]}),
    )
    .unwrap();
    mouse.alt_screen = false;
    key_step(
        &mut host,
        &mouse,
        &json!({"key":"ContextMenu","terminal":false,"events":[
            {"e":"contextmenu","s":"x","t":"b"}
        ]}),
    )
    .unwrap();
}

#[test]
fn a_control_click_remains_mapped_after_control_is_released() {
    use serde_json::json;

    let mut host = Host::new(Config::default());
    host.set_context_menu_on_release(true);
    let mut mouse = Mouse {
        control_click: true,
        ..Default::default()
    };
    for step in [
        json!({
            "send":{"a":"doc","s":"x","q":"2"},
            "payload":"<button id=b data-on=contextmenu>menu</button>"
        }),
        json!({"send":{"a":"place","s":"x","c":"12","r":"3","q":"2"}}),
        json!({"pointer":"move","s":"x","at":"b","events":[]}),
        json!({"pointer":"down","button":0,"keys":["ctrl"],"events":[]}),
        json!({"pointer":"up","button":0,"events":[{"e":"contextmenu","s":"x","t":"b"}]}),
    ] {
        run_step(&mut host, &mut mouse, &step).unwrap();
    }
}
