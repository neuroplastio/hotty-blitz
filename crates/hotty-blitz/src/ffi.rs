//! C ABI for hosts that are not Rust (the Ghostty fork, PoC-2; see
//! `include/hotty_blitz.h`). A host owns one `hotty_host` per terminal, calls it
//! from one thread at a time, and hands it OSC 7279 bodies as its parser
//! finishes them. Everything the host must do comes back through callbacks.

use crate::motion::cells::CellPose;
use crate::trace::{self, Arg};
use crate::{
    CellsInput, Config, CopyKey, Damage, Device, Effect, Host, Metrics, Mods, Phase, PinchInput,
    PinchPhase, PointerInput, PointerKind, Pointers, Rgb, ScrollInput, ScrollPhase, ScrollUnit,
    Theme, Touch,
};
use hotty::Message;
use std::ffi::{CStr, CString, c_char, c_int, c_void};

mod feedback;

#[repr(C)]
pub struct HottyConfig {
    pub cell_w: u32,
    pub cell_h: u32,
    pub scale: f32,
    /// 0xRRGGBB
    pub fg: u32,
    pub bg: u32,
    pub palette: [u32; 16],
    pub dark: bool,
    /// UTF-8, may be null.
    pub font_family: *const c_char,
    /// The terminal's font size in CSS px; 0 derives it from `cell_h`.
    pub font_size: f32,
}

/// `HottyEffects::place`: (ctx, surface, cols, rows, the window's x, y, w,
/// h, z, created, move_cursor, backdrop).
pub type PlaceFn = extern "C" fn(
    ctx: *mut c_void,
    surface: *const c_char,
    cols: u16,
    rows: u16,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    z: i32,
    created: u32,
    move_cursor: bool,
    backdrop: bool,
);

#[repr(C)]
pub struct HottyEffects {
    pub ctx: *mut c_void,
    /// Bytes for the program's input.
    pub reply: Option<extern "C" fn(ctx: *mut c_void, data: *const u8, len: usize)>,
    /// Place `surface` at the cursor: it is `cols`×`rows` cells, and the
    /// placement shows the window `x`, `y`, `w`×`h` of it, over `w`×`h`
    /// cells, above or below overlapping placements by `z` (SPEC §5.2:
    /// greater above; among equals, the one whose surface was `created`
    /// later above). An adapter without the surface's pixels asks for them
    /// with `hotty_host_redeliver`. A `backdrop` (hotty 0.6, V6-06), given
    /// only to a terminal that set `hotty_host_set_backdrops`, is drawn
    /// under the cells, below every other placement, and takes no pointer.
    pub place: Option<PlaceFn>,
    /// Remove `surface`'s placement: the surface is gone.
    pub remove: Option<extern "C" fn(ctx: *mut c_void, surface: *const c_char)>,
    /// Remove `surface`'s placement and keep what shows it again cheaply: the
    /// surface is hidden (SPEC §5.4) and its document stays.
    pub hide: Option<extern "C" fn(ctx: *mut c_void, surface: *const c_char)>,
    /// Put the UTF-8 text on the clipboard: a text field's `cut` (SPEC
    /// §10.2).
    pub clipboard: Option<extern "C" fn(ctx: *mut c_void, text: *const u8, len: usize)>,
    /// A text field's `paste` (SPEC §10.2): read the clipboard and give its
    /// text to `hotty_host_paste`. Null: the terminal does not read it, and
    /// the key reaches the program.
    pub paste: Option<extern "C" fn(ctx: *mut c_void)>,
    /// `a=edit` (SPEC §10.6): the edit commands the program takes on the
    /// screen it is on, in place of the last ones, comma-separated (empty:
    /// none). Keep them per screen; a key of one goes to the program as
    /// `hotty_host_command`.
    pub edit: Option<extern "C" fn(ctx: *mut c_void, names: *const u8, len: usize)>,
    /// Show the level of the program's menu that its keys reach, the
    /// surface `surface`, `cols`×`rows` cells, at the bottom right of the
    /// viewport, above everything (SPEC §10.7). Its pixels come from
    /// `hotty_host_render`; `remove` hides it.
    pub menu: Option<extern "C" fn(ctx: *mut c_void, surface: *const c_char, cols: u16, rows: u16)>,
    /// The cells surface `surface` was placed at the cursor (SPEC §5.6),
    /// given only to a terminal that set `hotty_host_set_native_cells`. It
    /// has no pixels; with `move_cursor`, the cursor moves as `place` has it
    /// move for `rows` rows.
    pub cells: Option<
        extern "C" fn(
            ctx: *mut c_void,
            surface: *const c_char,
            cols: u16,
            rows: u16,
            move_cursor: bool,
        ),
    >,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct HottyRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Called per rendered surface. `rgba` is the whole frame (`w`×`h`,
/// **premultiplied** RGBA8, `stride` bytes per row), owned by hotty-blitz and valid
/// only during the call; only the `nrects` rectangles changed. `full` is set
/// when every pixel changed (then there is one rectangle, the frame). A host
/// copies (and converts, if it wants straight alpha) just those rectangles.
pub type HottyFrameFn = extern "C" fn(
    ctx: *mut c_void,
    surface: *const c_char,
    w: u32,
    h: u32,
    rgba: *const u8,
    stride: usize,
    rects: *const HottyRect,
    nrects: usize,
    full: bool,
);

/// A region of a surface's frame that repeats, handed to the terminal to
/// play (`Host::set_hand_over`); the header says what each field means.
/// Its pointers are valid only during the call.
#[repr(C)]
pub struct HottyLoop {
    pub rect: HottyRect,
    pub period: f64,
    pub now: f64,
    pub fade: bool,
    pub nimages: usize,
    pub images: *const *const u8,
    pub nkeys: usize,
    pub at: *const f64,
    pub index: *const u32,
    pub weight: *const f32,
}

/// Called during `hotty_host_render`, with its ctx: a surface's loops
/// handed over (`n` > 0), or taken off (`n` == 0) before its next frame.
pub type HottyLoopsFn = extern "C" fn(
    ctx: *mut c_void,
    surface: *const c_char,
    loops: *const HottyLoop,
    n: usize,
) -> bool;

/// A borrowed hit result. An absent step is -1; `t` is empty for no target.
#[repr(C)]
pub struct HottyHit {
    pub t: *const c_char,
    pub tx: i64,
    pub ty: i64,
}

/// Called during `hotty_host_render`, with its ctx, just before the frame
/// of a stage that has a hole for native cells.
pub type CellsFn = extern "C" fn(*mut c_void, *const CellPose);

pub struct HottyHost {
    host: Host,
    /// Where native cells are drawn (`hotty_host_set_native_cells`).
    cells: Option<CellsFn>,
    /// Set after a panic the host could not recover from (see `guard`):
    /// it stops doing anything rather than risk running on broken state
    /// inside the terminal.
    dead: bool,
    /// The name returned by `hotty_host_focused`, kept alive here.
    focused: Option<CString>,
    /// The name returned by `hotty_host_cursor`.
    cursor: Option<CString>,
    /// The url returned by `hotty_host_hyperlink`.
    hyperlink: Option<CString>,
    /// The text returned by `hotty_host_selected_text`.
    selected: Option<CString>,
    /// The target returned by `hotty_host_hit`.
    hit: Option<CString>,
    /// Where loops go (`hotty_host_set_loops`).
    loops: Option<HottyLoopsFn>,
    /// The one before, turned off: it hears what it played taken off at
    /// the next render.
    loops_off: Option<HottyLoopsFn>,
    feedback: Option<(u32, feedback::Callback)>,
}

/// Runs `f` on a live host, catching panics at the C boundary. A panic
/// costs the surface whose document the host was working in (`Host::recover`;
/// all of them when it was in none), not the host: the other surfaces keep
/// drawing and taking commands. Only a panic while recovering disables it.
/// What a call waits for of the surfaces rendering away (away.rs).
enum Home<'a> {
    /// All of them: the call may look at any surface.
    All,
    /// The one it names.
    Named(&'a str),
    /// The one that has the keyboard.
    Focused,
    /// None: the call looks at no surface away.
    None,
}

fn guard<R>(h: *mut HottyHost, default: R, f: impl FnOnce(&mut HottyHost) -> R) -> R {
    guard_at(h, default, Home::All, f)
}

fn guard_at<R>(
    h: *mut HottyHost,
    default: R,
    home: Home,
    f: impl FnOnce(&mut HottyHost) -> R,
) -> R {
    let Some(host) = (unsafe { h.as_mut() }) else {
        return default;
    };
    if host.dead {
        return default;
    }
    host.host.leave();
    match home {
        Home::All => host.host.home_all(),
        Home::Named(name) => host.host.home(name),
        Home::Focused => host.host.home_focused(),
        Home::None => {}
    }
    // The stamps a call made go out after it, whole (gov R-22).
    struct Flush;
    impl Drop for Flush {
        fn drop(&mut self) {
            crate::trace::flush();
        }
    }
    let _flush = Flush;
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(unsafe { &mut *h }))) {
        Ok(r) => r,
        Err(_) => {
            let host = unsafe { &mut *h };
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| host.host.recover())) {
                Ok(Some(name)) => {
                    eprintln!("hotty-blitz: surface {name} panicked and is deleted")
                }
                Ok(None) => eprintln!("hotty-blitz: host panicked; every surface is deleted"),
                Err(_) => {
                    eprintln!("hotty-blitz: host panicked; hotty is disabled for this terminal");
                    host.dead = true;
                }
            }
            default
        }
    }
}

fn rgb(v: u32) -> Rgb {
    Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

unsafe fn config(c: &HottyConfig) -> Config {
    let font = if c.font_family.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(c.font_family) }
            .to_string_lossy()
            .into_owned()
    };
    Config {
        metrics: Metrics {
            cell_w: c.cell_w.max(1),
            cell_h: c.cell_h.max(1),
            scale: if c.scale > 0.0 { c.scale } else { 1.0 },
        },
        theme: Theme {
            fg: rgb(c.fg),
            bg: rgb(c.bg),
            palette: c.palette.map(rgb),
            dark: c.dark,
        },
        font_family: font,
        font_size: (c.font_size > 0.0).then_some(c.font_size),
        away: crate::away::budget(),
        ..Config::default()
    }
}

/// [`run_effects`] for a host's effects, paced (`Host::pace`).
fn run_paced(h: &mut HottyHost, effects: Vec<Effect>, fx: Option<&HottyEffects>) {
    let effects = h.host.pace(effects);
    trace_send(&effects);
    run_effects(effects, fx);
}

/// What the program hears, for its rate and bytes.
fn trace_send(effects: &[Effect]) {
    if trace::on() {
        let (mut n, mut bytes) = (0u64, 0u64);
        for e in effects {
            if let Effect::Reply(b) = e {
                n += 1;
                bytes += b.len() as u64;
            }
        }
        if n > 0 {
            trace::instant("blitz.send", &[("n", Arg::U(n)), ("bytes", Arg::U(bytes))]);
        }
    }
}

fn run_effects(effects: Vec<Effect>, fx: Option<&HottyEffects>) {
    let Some(fx) = fx else { return };
    for e in effects {
        match e {
            Effect::Reply(b) => {
                if let Some(f) = fx.reply {
                    f(fx.ctx, b.as_ptr(), b.len());
                }
            }
            Effect::Place {
                surface,
                cols,
                rows,
                window: w,
                z,
                created,
                move_cursor,
                backdrop,
            } => {
                if let (Some(f), Ok(name)) = (fx.place, CString::new(surface)) {
                    f(
                        fx.ctx,
                        name.as_ptr(),
                        cols,
                        rows,
                        w.x,
                        w.y,
                        w.w,
                        w.h,
                        z as i32,
                        created,
                        move_cursor,
                        backdrop,
                    );
                }
            }
            Effect::Cells {
                surface,
                cols,
                rows,
                move_cursor,
            } => {
                if let (Some(f), Ok(name)) = (fx.cells, CString::new(surface)) {
                    f(fx.ctx, name.as_ptr(), cols, rows, move_cursor);
                }
            }
            Effect::Delete { surface } => {
                if let (Some(f), Ok(name)) = (fx.remove, CString::new(surface)) {
                    f(fx.ctx, name.as_ptr());
                }
            }
            Effect::Hide { surface } => {
                if let (Some(f), Ok(name)) = (fx.hide, CString::new(surface)) {
                    f(fx.ctx, name.as_ptr());
                }
            }
            Effect::Clipboard(text) => {
                if let Some(f) = fx.clipboard {
                    f(fx.ctx, text.as_ptr(), text.len());
                }
            }
            Effect::Paste => {
                if let Some(f) = fx.paste {
                    f(fx.ctx);
                }
            }
            Effect::Edit(names) => {
                if let Some(f) = fx.edit {
                    let names = names.join(",");
                    f(fx.ctx, names.as_ptr(), names.len());
                }
            }
            Effect::Menu {
                surface,
                cols,
                rows,
            } => {
                if let (Some(f), Ok(name)) = (fx.menu, CString::new(surface)) {
                    f(fx.ctx, name.as_ptr(), cols, rows);
                }
            }
        }
    }
}

/// What a drag would name in surface cell (`c`, `r`) (SPEC §9.7), using
/// the surface's own document, even beneath other surfaces or the cells.
/// Returns false for a missing or detached surface, a null output, or an
/// unavailable host; `out` is then unchanged. The target is borrowed until
/// the next hit call or host destruction. Emits nothing and changes no input.
/// Wire queries are also handled by `hotty_host_osc`, with their n and q.
///
/// # Safety
/// `h` must be live, `surface` a NUL-terminated UTF-8 string, and `out`
/// writable for one `HottyHit`; `surface` and `out` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_hit(
    h: *mut HottyHost,
    surface: *const c_char,
    c: i64,
    r: i64,
    out: *mut HottyHit,
) -> bool {
    guard(h, false, |h| {
        h.hit = None;
        let Some(out) = (unsafe { out.as_mut() }) else {
            return false;
        };
        if surface.is_null() {
            return false;
        }
        let Ok(surface) = (unsafe { CStr::from_ptr(surface) }).to_str() else {
            return false;
        };
        let Ok(hit) = h.host.hit(surface, c, r) else {
            return false;
        };
        let Ok(t) = CString::new(hit.t) else {
            return false;
        };
        h.hit = Some(t);
        *out = HottyHit {
            t: h.hit.as_ref().unwrap().as_ptr(),
            tx: hit.tx.unwrap_or(-1),
            ty: hit.ty.unwrap_or(-1),
        };
        true
    })
}

/// # Safety
/// `cfg` must point to a valid `HottyConfig`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_new(cfg: *const HottyConfig) -> *mut HottyHost {
    let Some(cfg) = (unsafe { cfg.as_ref() }) else {
        return std::ptr::null_mut();
    };
    let mut host = Host::new(unsafe { config(cfg) });
    host.contained = true;
    Box::into_raw(Box::new(HottyHost {
        host,
        dead: false,
        focused: None,
        cursor: None,
        hyperlink: None,
        selected: None,
        hit: None,
        loops: None,
        loops_off: None,
        cells: None,
        feedback: None,
    }))
}

/// # Safety
/// `h` must come from `hotty_host_new` and not be used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_free(h: *mut HottyHost) {
    if !h.is_null() {
        let mut host = unsafe { Box::from_raw(h) };
        // No render away calls the waker after this returns.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| host.host.home_all()));
        drop(host);
    }
}

/// New cell size, theme or font: every surface re-renders at the new size.
/// A new font changes a cell in CSS pixels (SPEC §5.3), as can a zoom or
/// another display by rounding the cell's device pixels, and a program that
/// asked for the capabilities hears it, as it hears a new theme, as `caps`
/// (SPEC §4, §9): with `hotty_host_events`, after the render. A zoom that
/// keeps the cell's size in CSS pixels tells it nothing.
///
/// # Safety
/// `h` and `cfg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_configure(h: *mut HottyHost, cfg: *const HottyConfig) {
    let Some(cfg) = (unsafe { cfg.as_ref() }) else {
        return;
    };
    let mut c = unsafe { config(cfg) };
    guard(h, (), |h| {
        c.resource_quota = h.host.config().resource_quota;
        h.host.set_config(c);
    })
}

/// One OSC 7279 body: everything after `7279;` (control, then `;` and the
/// payload). Chunked commands are reassembled across calls. Commands an
/// inlet held (`hotty_inlet_osc`) are handled first; a null `body` handles
/// only those.
///
/// # Safety
/// `h` must be valid; `body` must be null or point to `len` readable bytes;
/// `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_osc(
    h: *mut HottyHost,
    body: *const u8,
    len: usize,
    fx: *const HottyEffects,
) {
    let body = (!body.is_null()).then(|| unsafe { std::slice::from_raw_parts(body, len) });
    let fx = unsafe { fx.as_ref() };
    guard_at(h, (), Home::None, |h| {
        let t0 = trace::now();
        let held: Vec<Message> = h.host.inlet.lock().held.drain(..).collect();
        if !held.is_empty() {
            let effects = h.host.commands(held);
            run_paced(h, effects, fx);
        }
        if let Some(body) = body {
            let c = h.host.inlet.lock().feed(body);
            if let Some(c) = c {
                command(h, &c, fx);
            }
        }
        trace::span("blitz.osc", t0, &[("n", Arg::U(len as u64))]);
    })
}

fn command(h: &mut HottyHost, c: &Message, fx: Option<&HottyEffects>) {
    let effects = h.host.command(c);
    run_paced(h, effects, fx);
}

/// A host's inlet: takes OSC bodies on the embedder's stream thread while
/// another thread has the host.
pub struct HottyInlet(crate::inlet::Shared);

/// The inlet of `h`, for any thread, till `hotty_inlet_free`; it outlives
/// the host harmlessly. Null if `h` is null.
///
/// # Safety
/// `h` must be valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_inlet(h: *const HottyHost) -> *mut HottyInlet {
    match unsafe { h.as_ref() } {
        Some(h) => Box::into_raw(Box::new(HottyInlet(h.host.inlet.clone()))),
        None => std::ptr::null_mut(),
    }
}

/// # Safety
/// `i` must come from `hotty_host_inlet`, freed once, or be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_inlet_free(i: *mut HottyInlet) {
    if !i.is_null() {
        drop(unsafe { Box::from_raw(i) });
    }
}

/// One OSC 7279 body, as `hotty_host_osc` takes it, without the host:
/// true if the host need not see it now (a chunk, a malformed command, or
/// a delta, queued for a surface rendering away or held for the host's
/// next `hotty_host_osc` or render, which `hotty_host_has_dirty` then
/// reports). False if a command waits for the host: call
/// `hotty_host_osc(h, NULL, 0, fx)` before anything else of the host's.
///
/// # Safety
/// `i` must be valid; `body` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_inlet_osc(
    i: *const HottyInlet,
    body: *const u8,
    len: usize,
) -> bool {
    let Some(i) = (unsafe { i.as_ref() }) else {
        return true;
    };
    let body = if body.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(body, len) }
    };
    let t0 = trace::now();
    let taken = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| i.0.lock().take(body)))
        .unwrap_or(true);
    trace::span(
        "blitz.inlet",
        t0,
        &[("n", Arg::U(len as u64)), ("taken", Arg::U(taken as u64))],
    );
    taken
}

/// Whether a synchronized update (DEC mode 2026) is open, said as the
/// stream reads its begin and its end, and before a command if it wasn't
/// said yet. At an end: the update's number, from 1; otherwise 0. The host
/// then knows which surfaces the update's commands named, and whether one
/// of them changed a layout (`hotty_host_update_owed`).
///
/// # Safety
/// `i` must be valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_inlet_set_updating(i: *const HottyInlet, open: bool) -> u64 {
    let Some(i) = (unsafe { i.as_ref() }) else {
        return 0;
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        i.0.lock().set_updating(open)
    }))
    .unwrap_or(0)
}

/// What the program's answers to paced surfaces released (SPEC §9.10), sent
/// through `fx`'s reply without the host: call it after
/// `hotty_inlet_osc`, so that a paint under way holds no event back.
///
/// # Safety
/// `i` must be valid or null; `fx` must be valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_inlet_replies(i: *const HottyInlet, fx: *const HottyEffects) {
    let (Some(i), Some(fx)) = (unsafe { i.as_ref() }, unsafe { fx.as_ref() }) else {
        return;
    };
    let effects = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| i.0.lock().replies()))
        .unwrap_or_default();
    trace_send(&effects);
    run_effects(effects, Some(fx));
}

/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_has_dirty(h: *const HottyHost) -> bool {
    unsafe { h.as_ref() }.is_some_and(|h| h.host.has_dirty())
}

/// Milliseconds until an animated image (GIF, APNG, WebP) on a placed
/// surface shows its next frame, scrollbars that fade are drawn again, a
/// CSS animation or transition on one is mid-flight, or a scroll that held
/// a `view` back comes to rest (SPEC §9.5): render then
/// (`hotty_host_has_dirty` is true by that time). 0 when one is due now;
/// -1 when nothing plays, or nothing that plays is in a placement's
/// window, no scrollbar fades and no `view` waits. Ask again after every
/// call that renders, handles commands or hands the host input, and keep
/// one timer: each has one deadline at a time.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_next_frame(h: *mut HottyHost) -> i64 {
    guard_at(h, -1, Home::None, |h| match h.host.next_frame() {
        None => -1,
        Some(t) => {
            let left = t.saturating_duration_since(std::time::Instant::now());
            // Rounded up: a timer that fires early finds nothing due.
            left.as_micros().div_ceil(1000).min(i64::MAX as u128) as i64
        }
    })
}

/// The next render delivers `surface`'s whole frame, changed or not: for an
/// adapter that must show it anew and no longer has its pixels.
///
/// # Safety
/// `h` must be valid; `surface` a NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_redeliver(h: *mut HottyHost, surface: *const c_char) {
    let Some(surface) = (unsafe { name(surface) }) else {
        return;
    };
    guard_at(h, (), Home::Named(surface), |h| h.host.redeliver(surface))
}

/// Register the optional intra-surface presenter. Version 2 additionally
/// accepts damage for any of the runs. Version 3 adds two translated panes.
/// Version 4 adds ordered views. Version 5 adds the mark of the cells that
/// a group of views belongs to (`hotty_host_cells_mark`): the terminal keeps
/// what it showed until it shows those, and changes both in one frame. A NULL callback returns to flat frames.
///
/// # Safety
/// `h` must be valid. The callback has the lifetime and borrowing rules
/// documented in hotty_blitz.h.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_feedback_layers(
    h: *mut HottyHost,
    version: u32,
    callback: Option<feedback::Callback>,
) -> bool {
    if !matches!(version, 1..=5) {
        return false;
    }
    guard(h, false, |h| {
        let changed = match (h.feedback, callback) {
            (Some((old_version, old)), Some(new)) => {
                old_version != version || !std::ptr::fn_addr_eq(old, new)
            }
            (Some(_), None) => true,
            _ => false,
        };
        if changed {
            for surface in h.host.surfaces.values_mut() {
                if surface.motion.is_some() {
                    surface.redeliver = true;
                    surface.set_dirty();
                }
                surface.drop_panes();
                surface.materialize_layer();
            }
        }
        h.host.scene_layers = version >= 4 && callback.is_some();
        h.host.scene_swaps = version >= 5 && callback.is_some();
        h.host.pane_layers = version >= 3 && callback.is_some();
        h.feedback = callback.map(|f| (version, f));
        trace::instant(
            "blitz.feedback.capability",
            &[("on", trace::Arg::U(callback.is_some() as u64))],
        );
        true
    })
}

/// The terminal draws native cells in a motion stage (SPEC §5.6), through
/// `cb`; without one, as a new host starts, the capabilities say nothing
/// of `cells`. Such a terminal says where its cursor is before each command
/// (`hotty_host_set_cursor`).
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_native_cells(h: *mut HottyHost, cb: Option<CellsFn>) {
    guard_at(h, (), Home::None, |h| {
        h.cells = cb;
        let owed = h.host.set_native_cells(cb.is_some());
        h.host.owe(owed);
    })
}

/// The terminal's cursor, its column and row from 0, before a command is
/// handled.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_cursor(h: *mut HottyHost, col: u16, row: u16) {
    guard_at(h, (), Home::None, |h| h.host.set_cursor(col, row))
}

/// The terminal draws several parts of its cells in a stage at once, each
/// as it is or from a picture of an earlier frame (`parts`): a view with key
/// 0 then has 0 as its revision for the frame as it is, and any other number
/// for the one that was presented last when the number first came. It keeps
/// that picture while a view of the newest group names it, one with alpha 0
/// too. `cols` and `rows` are the screen's, said again when they change, and
/// 0 where the terminal draws no parts.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_parts(h: *mut HottyHost, cols: u16, rows: u16) {
    guard_at(h, (), Home::None, |h| {
        let owed = h
            .host
            .set_parts((cols > 0 && rows > 0).then_some((cols, rows)));
        h.host.owe(owed);
    })
}

/// Whether a synchronized update is open, for a terminal with `parts`: said
/// before each `hotty_host_render`.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_updating(h: *mut HottyHost, open: bool) {
    guard_at(h, (), Home::None, |h| h.host.set_updating(open))
}

/// The oldest synchronized update with a number above `after` that ended
/// (`hotty_inlet_set_updating`) and isn't all drawn: its number, and in
/// `*waited_us` how long ago it ended. 0 when none is left. Only an update
/// that changed a layout counts: one in which a surface was placed anew,
/// moved, resized, hidden or deleted. An update of content alone is never
/// owed. An update is drawn when each placed surface on the screen
/// that a command inside it named has given a frame of its state at the
/// update's end. Until then the
/// terminal holds its picture (SPEC §6.3); when it stops waiting, it passes
/// the number of the last update that ended as `after` from then on.
///
/// # Safety
/// `h` must be valid; `waited_us` must be writable or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_update_owed(
    h: *mut HottyHost,
    after: u64,
    waited_us: *mut u64,
) -> u64 {
    guard_at(h, 0, Home::None, |h| {
        let Some((number, waited)) = h.host.update_owed(after) else {
            return 0;
        };
        if let Some(out) = unsafe { waited_us.as_mut() } {
            *out = waited.as_micros() as u64;
        }
        number
    })
}

/// Whether the terminal says when a stage's scene is on the screen, with
/// `hotty_host_scene_shown`, and which cells are, with
/// `hotty_host_cells_shown`: a move then begins with the first scene shown,
/// and a view shows live cells once they are drawn.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_tells_shown(h: *mut HottyHost, on: bool) {
    guard_at(h, (), Home::None, |h| h.host.set_tells_shown(on))
}

/// The views of `surface` that came with this generation and sequence, or
/// later ones, are on the screen.
///
/// # Safety
/// `h` must be valid and `surface` a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_scene_shown(
    h: *mut HottyHost,
    surface: *const c_char,
    generation: u64,
    sequence: u64,
) {
    let Some(surface) = (unsafe { name(surface) }) else {
        return;
    };
    guard_at(h, (), Home::Named(surface), |h| {
        h.host.scene_shown(surface, generation, sequence)
    })
}

/// Whether the terminal says when a stage's scene is on the screen, with
/// `hotty_host_scene_shown_in`: a move then stands in its first pose until
/// it does.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_tells_shown_time(h: *mut HottyHost, on: bool) {
    guard_at(h, (), Home::None, |h| h.host.set_tells_shown_time(on))
}

/// `hotty_host_scene_shown` with the time: the views of `surface` that came
/// with this generation and sequence, or later ones, are on the screen
/// `us` microseconds from now, or were that long ago (negative).
///
/// # Safety
/// `h` must be valid and `surface` a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_scene_shown_in(
    h: *mut HottyHost,
    surface: *const c_char,
    generation: u64,
    sequence: u64,
    us: i64,
) {
    let Some(surface) = (unsafe { name(surface) }) else {
        return;
    };
    guard_at(h, (), Home::Named(surface), |h| {
        h.host.scene_shown_in(surface, generation, sequence, us)
    })
}

/// A frame of the display begins, and what the next `hotty_host_render`
/// makes is shown `us` microseconds from now. A stage that a clock moves
/// (`hotty_host_stage_moves`) is due at once, and its pose in that render
/// is the one of that time. Whether such a stage moves.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_frame_shown_in(h: *mut HottyHost, us: u64) -> bool {
    guard_at(h, false, Home::None, |h| {
        h.host.frame_shown_in(std::time::Duration::from_micros(us))
    })
}

/// Whether a clock moves a stage that is placed and seen.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_stage_moves(h: *const HottyHost) -> bool {
    unsafe { h.as_ref() }.is_some_and(|h| h.host.stage_moves())
}

/// A count that a terminal with `hotty_host_set_tells_shown` reads each
/// time it takes the cells to draw them, after all that the program wrote
/// up to there went to `hotty_host_osc`, and again after each render, whose
/// frames may be what it waited for.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_cells_mark(h: *mut HottyHost) -> u64 {
    guard_at(h, 0, Home::None, |h| h.host.cells_mark())
}

/// The cells on the screen are those that were taken at `mark`, or later
/// ones: said before each `hotty_host_render`.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_cells_shown(h: *mut HottyHost, mark: u64) {
    guard_at(h, (), Home::None, |h| h.host.cells_shown(mark))
}

/// Renders every placed surface whose document changed.
///
/// # Safety
/// `h` must be valid; `cb` is called synchronously with pointers valid only
/// for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_render(h: *mut HottyHost, ctx: *mut c_void, cb: HottyFrameFn) {
    guard_at(h, (), Home::None, |h| {
        let t0 = trace::now();
        let to = h.loops.or(h.loops_off.take());
        let mut loops = |name: &str, handed: &[crate::Handed]| {
            let Some(f) = to else { return false };
            let Ok(name) = CString::new(name) else {
                return false;
            };
            let images: Vec<Vec<*const u8>> = handed
                .iter()
                .map(|l| l.images.iter().map(|i| i.as_ptr()).collect())
                .collect();
            let out: Vec<HottyLoop> = handed
                .iter()
                .zip(&images)
                .map(|(l, images)| HottyLoop {
                    rect: rect(l.rect),
                    period: l.period,
                    now: l.now,
                    fade: l.fade,
                    nimages: images.len(),
                    images: images.as_ptr(),
                    nkeys: l.at.len(),
                    at: l.at.as_ptr(),
                    index: if l.fade {
                        std::ptr::null()
                    } else {
                        l.index.as_ptr()
                    },
                    weight: if l.fade {
                        l.weight.as_ptr()
                    } else {
                        std::ptr::null()
                    },
                })
                .collect();
            f(ctx, name.as_ptr(), out.as_ptr(), out.len())
        };
        let callback = h.feedback;
        let mut present = |name: &str, update: crate::surface::feedback_layers::LayerUpdate<'_>| {
            callback.is_some_and(|(version, f)| feedback::send(version, f, ctx, name, update))
        };
        h.host.render_dirty_feedback(
            &mut |name, frame, damage| {
                let Ok(name) = CString::new(name) else { return };
                let (rects, full): (Vec<HottyRect>, bool) = match damage {
                    Damage::Full => (vec![rect(frame.full())], true),
                    Damage::Rects(rs) => (rs.iter().map(|r| rect(*r)).collect(), false),
                };
                cb(
                    ctx,
                    name.as_ptr(),
                    frame.width,
                    frame.height,
                    frame.rgba.as_ptr(),
                    frame.width as usize * 4,
                    rects.as_ptr(),
                    rects.len(),
                    full,
                );
            },
            &mut loops,
            callback.map(|_| &mut present as &mut crate::surface::feedback_layers::Presenter<'_>),
            &mut |pose| {
                if let Some(send) = h.cells {
                    send(ctx, &pose);
                }
            },
        );
        trace::span("blitz.render", t0, &[]);
    })
}

/// Sends what rendering and the terminal's settings found for the program
/// through `fx`: `caps` events (SPEC §4, §9) after `hotty_host_configure`,
/// `hotty_host_set_network`, `hotty_host_set_passthrough`,
/// `hotty_host_set_counts` or `hotty_host_set_backdrops` changed what the
/// capabilities say, `fit` events
/// (SPEC §5.2), with the rows of the last frame drawn, and `view` events
/// (§9.5), with what it shows, at most one of each per surface, and a
/// `caret` event (§9) held back to this frame. Call after
/// `hotty_host_render`.
///
/// # Safety
/// `h` must be valid; `fx` may be null (the events are dropped).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_events(h: *mut HottyHost, fx: *const HottyEffects) {
    let fx = unsafe { fx.as_ref() };
    guard_at(h, (), Home::None, |h| {
        let fx_ = h.host.take_events();
        run_paced(h, fx_, fx)
    })
}

fn rect(r: crate::Rect) -> HottyRect {
    HottyRect {
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
    }
}

/// Drops every surface (full reset), the program's menus, and the touch
/// areas of both screens (SPEC §9.6). Deletions arrive through `fx`.
///
/// # Safety
/// `h` must be valid; `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_reset(h: *mut HottyHost, fx: *const HottyEffects) {
    let fx = unsafe { fx.as_ref() };
    guard(h, (), |h| {
        let fx_ = h.host.reset();
        run_paced(h, fx_, fx)
    })
}

/// The terminal removed the surface's placement on its own and keeps the
/// surface (SPEC §5.4): the line it was placed on left the scrollback, or
/// the terminal left the alternate screen it was placed on. As `a=hide`,
/// but for the placement, which is gone already: the keyboard goes back to
/// the terminal (`blur`, through `fx`), a drag ends, `view` stops, and the
/// surface is no backdrop until a placement makes it one again. A terminal
/// that deletes the surface instead (`a=del`) need not call it.
///
/// # Safety
/// `h` and `surface` must be valid; `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_unplaced(
    h: *mut HottyHost,
    surface: *const c_char,
    fx: *const HottyEffects,
) {
    let Some(surface) = (unsafe { name(surface) }) else {
        return;
    };
    let fx = unsafe { fx.as_ref() };
    guard_at(h, (), Home::Named(surface), |h| {
        let fx_ = h.host.unplaced(surface);
        run_paced(h, fx_, fx)
    })
}

unsafe fn name<'a>(s: *const c_char) -> Option<&'a str> {
    if s.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(s) }.to_str().ok()
}

fn mods(bits: u32) -> Mods {
    Mods {
        shift: bits & 1 != 0,
        ctrl: bits & 2 != 0,
        alt: bits & 4 != 0,
        super_: bits & 8 != 0,
    }
}

/// The kind of pointer of an input (SPEC §9: `pointer`).
pub const HOTTY_POINTER_MOUSE: u32 = 0;
pub const HOTTY_POINTER_PEN: u32 = 1;
pub const HOTTY_POINTER_TOUCH: u32 = 2;
pub const HOTTY_POINTER_TOUCHPAD: u32 = 3;
/// No pointer at all (`hotty_host_set_pointers`).
pub const HOTTY_POINTER_NONE: u32 = 255;

/// A pointer's phase (`hotty_input`).
pub const HOTTY_PHASE_DOWN: u32 = 0;
pub const HOTTY_PHASE_MOVE: u32 = 1;
pub const HOTTY_PHASE_UP: u32 = 2;
pub const HOTTY_PHASE_CANCEL: u32 = 3;
pub const HOTTY_PHASE_HOLD: u32 = 4;
pub const HOTTY_PHASE_LEAVE: u32 = 5;

/// `hotty_input`'s flags.
pub const HOTTY_INPUT_CONTEXT: u32 = 1;
pub const HOTTY_INPUT_REPORTS: u32 = 2;
pub const HOTTY_INPUT_AT_SCREEN: u32 = 4;

/// One pointer input: see `hotty_host_input` and include/hotty_blitz.h.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HottyInput {
    pub kind: u32,
    pub id: u64,
    pub phase: u32,
    pub x: f32,
    pub y: f32,
    pub button: u32,
    pub mods: u32,
    pub count: u32,
    pub flags: u32,
    /// The platform's event time in ms, 0 when unknown: a precise drag's
    /// points count from the press on it (SPEC §9.1).
    pub time: u32,
    /// A pen's pressure, 0 to 1; negative when unknown.
    pub pressure: f32,
}

fn device(kind: u32) -> Device {
    match kind {
        HOTTY_POINTER_PEN => Device::Pen,
        HOTTY_POINTER_TOUCH => Device::Touch,
        HOTTY_POINTER_TOUCHPAD => Device::Touchpad,
        _ => Device::Mouse,
    }
}

/// A C input as the host takes it; none for a phase it does not know.
fn pointer_input(i: &HottyInput) -> Option<PointerInput> {
    let phase = match i.phase {
        HOTTY_PHASE_DOWN => Phase::Down,
        HOTTY_PHASE_MOVE => Phase::Move,
        HOTTY_PHASE_UP => Phase::Up,
        HOTTY_PHASE_CANCEL => Phase::Cancel,
        HOTTY_PHASE_HOLD => Phase::Hold,
        HOTTY_PHASE_LEAVE => Phase::Leave,
        _ => return None,
    };
    Some(PointerInput {
        device: device(i.kind),
        id: i.id,
        phase,
        x: i.x,
        y: i.y,
        button: i.button,
        mods: mods(i.mods),
        count: i.count,
        context: i.flags & HOTTY_INPUT_CONTEXT != 0,
        reports: i.flags & HOTTY_INPUT_REPORTS != 0,
        at_screen: i.flags & HOTTY_INPUT_AT_SCREEN != 0,
        time: (i.time != 0).then_some(i.time),
        pressure: (i.pressure >= 0.0).then_some(i.pressure),
    })
}

/// Whose an input is, as `hotty_host_input` returns it.
fn whose(out: &crate::input::InputOutcome) -> u32 {
    match out.touch {
        Touch::Terminal if out.taken => 2,
        Touch::Terminal => 0,
        Touch::Undecided => 1,
        Touch::Surface => 2,
    }
}

/// The mouse reports an input made, into `mouse` from slot `*nmouse` on, at
/// most `HOTTY_MOUSE_MAX` in all.
unsafe fn write_mouse(
    out: &crate::input::InputOutcome,
    mouse: *mut HottyMouse,
    nmouse: *mut usize,
) {
    if mouse.is_null() {
        return;
    }
    let to = unsafe { std::slice::from_raw_parts_mut(mouse, HOTTY_MOUSE_MAX) };
    let from = unsafe { nmouse.as_ref() }.copied().unwrap_or(0);
    let clamp = |v: i64| v.clamp(i32::MIN.into(), i32::MAX.into()) as i32;
    let mut n = from;
    for (slot, m) in to.iter_mut().skip(from).zip(&out.mouse) {
        *slot = HottyMouse {
            kind: match m.kind {
                PointerKind::Down => 1,
                PointerKind::Up => 2,
                PointerKind::Move | PointerKind::Leave => 0,
            },
            x: m.x,
            y: m.y,
            c: clamp(m.c),
            r: clamp(m.r),
            mods: mod_bits(m.mods),
        };
        n += 1;
    }
    if let Some(count) = unsafe { nmouse.as_mut() } {
        *count = n;
    }
}

/// One pointer input, a mouse's, a pen's, a touchpad's or a finger's (SPEC
/// §9, §9.1): see include/hotty_blitz.h and `Host::input`. Returns whose
/// it is: 0 the terminal's, 1 undecided, 2 the surface's (for the mouse,
/// the surface took it). In the cells, the mouse reports a finger makes go
/// to `mouse` (at most `HOTTY_MOUSE_MAX`), their count to `*nmouse`.
///
/// # Safety
/// `h` and `input` must be valid; `surface` NUL-terminated or null over the
/// cells; `mouse`, `nmouse` and `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_input(
    h: *mut HottyHost,
    surface: *const c_char,
    input: *const HottyInput,
    mouse: *mut HottyMouse,
    nmouse: *mut usize,
    fx: *const HottyEffects,
) -> u32 {
    unsafe { hotty_host_input_moves(h, surface, input, 1, mouse, nmouse, fx) }
}

/// `hotty_host_input`, with what the terminal tells for the input over
/// cells (SPEC §9.13; `Host::input_cells`): with `HOTTY_CELLS_SCREEN`,
/// where on the screen's cells a finger on a surface is, so that a gesture
/// zone beneath can take it. See include/hotty_blitz.h.
///
/// # Safety
/// As `hotty_host_input`; `cells` may be null, which is `hotty_host_input`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_input_cells(
    h: *mut HottyHost,
    surface: *const c_char,
    input: *const HottyInput,
    cells: *const HottyCellsInput,
    mouse: *mut HottyMouse,
    nmouse: *mut usize,
    fx: *const HottyEffects,
) -> u32 {
    let cells = cells_input(unsafe { cells.as_ref() });
    let screen = cells.screen.filter(|_| !cells.scrollback);
    if let Some(h) = unsafe { h.as_mut() } {
        h.host.zones.touch_screen = screen;
    }
    let whose = unsafe { hotty_host_input(h, surface, input, mouse, nmouse, fx) };
    if let Some(h) = unsafe { h.as_mut() } {
        h.host.zones.touch_screen = None;
    }
    whose
}

/// The moves of one pointer since the last call, oldest first, taken as
/// one (SPEC §9.1, §9.4; `Host::input_moves`): each one's point reaches a
/// drag's path, its ink and its velocity, and the last is handled once for
/// all of them. Inputs that are not all moves of one pointer are handled
/// one by one. Returns whose the last is, as `hotty_host_input`; the mouse
/// reports all of them made go to `mouse`, at most `HOTTY_MOUSE_MAX`.
///
/// # Safety
/// `h` must be valid and `moves` hold `n` inputs; `surface` NUL-terminated
/// or null over the cells; `mouse`, `nmouse` and `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_input_moves(
    h: *mut HottyHost,
    surface: *const c_char,
    moves: *const HottyInput,
    n: usize,
    mouse: *mut HottyMouse,
    nmouse: *mut usize,
    fx: *const HottyEffects,
) -> u32 {
    if let Some(count) = unsafe { nmouse.as_mut() } {
        *count = 0;
    }
    if moves.is_null() || n == 0 {
        return 0;
    }
    let given = unsafe { std::slice::from_raw_parts(moves, n) };
    let inputs: Vec<PointerInput> = given.iter().filter_map(pointer_input).collect();
    let (Some(first), Some(last)) = (given.first(), inputs.last()) else {
        return 0;
    };
    let surface = unsafe { name(surface) }.filter(|s| !s.is_empty());
    let fx = unsafe { fx.as_ref() };
    let moves_of_one = inputs
        .iter()
        .all(|p| p.phase == Phase::Move && crate::fingers::same_pointer(p, last));
    guard_at(h, 0, Home::None, |h| {
        if let Some(name) = surface {
            // A move of the mouse, or of a finger dragging on it, over a
            // surface rendering away waits for it there: the pointer's
            // thread doesn't wait for the render. One pointer's moves all
            // wait, or none does.
            if moves_of_one && h.host.move_if_away(name, &inputs[0]) {
                for p in &inputs[1..] {
                    h.host.move_if_away(name, p);
                }
                return 2;
            }
            h.host.home(name);
        }
        let t0 = trace::now();
        let out = if !moves_of_one {
            let mut out = crate::input::InputOutcome::default();
            for p in &inputs {
                out = h.host.input(surface, p);
                run_paced(h, std::mem::take(&mut out.effects), fx);
                unsafe { write_mouse(&out, mouse, nmouse) };
            }
            out
        } else {
            let mut out = h.host.input_moves(surface, &inputs);
            run_paced(h, std::mem::take(&mut out.effects), fx);
            unsafe { write_mouse(&out, mouse, nmouse) };
            out
        };
        trace::span(
            "blitz.input",
            t0,
            &[
                ("phase", Arg::U(u64::from(first.phase))),
                ("x", Arg::U(last.x.max(0.0) as u64)),
                ("y", Arg::U(last.y.max(0.0) as u64)),
                ("n", Arg::U(inputs.len() as u64)),
            ],
        );
        whose(&out)
    })
}

/// `hotty_scroll`'s units and phases.
pub const HOTTY_SCROLL_PIXELS: u32 = 0;
pub const HOTTY_SCROLL_LINES: u32 = 1;
pub const HOTTY_SCROLL_PAGES: u32 = 2;
pub const HOTTY_SCROLL_NONE: u32 = 0;
pub const HOTTY_SCROLL_BEGIN: u32 = 1;
pub const HOTTY_SCROLL_UPDATE: u32 = 2;
pub const HOTTY_SCROLL_END: u32 = 3;
pub const HOTTY_SCROLL_MOMENTUM: u32 = 4;
/// The platform's momentum is over or was cancelled: no scroll.
pub const HOTTY_SCROLL_MOMENTUM_END: u32 = 5;

/// A scroll: see `hotty_host_scroll` and include/hotty_blitz.h.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HottyScroll {
    pub kind: u32,
    pub x: f32,
    pub y: f32,
    pub dx: f64,
    pub dy: f64,
    pub unit: u32,
    pub precise: bool,
    pub phase: u32,
    pub vx: f32,
    pub vy: f32,
    pub mods: u32,
}

/// A wheel's turn, a touchpad's scroll or a finger's pan over `surface`
/// (SPEC §5.3, §9.9): see include/hotty_blitz.h and `Host::scroll`.
/// Returns true if the surface took it.
///
/// # Safety
/// `h` and `scroll` must be valid; `surface` may be null (the cells); `fx`
/// may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_scroll(
    h: *mut HottyHost,
    surface: *const c_char,
    scroll: *const HottyScroll,
    fx: *const HottyEffects,
) -> bool {
    unsafe { scroll_with(h, surface, scroll, None, fx) }
}

/// What a terminal tells of a scroll or a pinch for the input over cells:
/// see `hotty_host_scroll_cells` and include/hotty_blitz.h.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HottyCellsInput {
    pub flags: u32,
    pub sx: f32,
    pub sy: f32,
}

/// `hotty_cells_input` flags.
pub const HOTTY_CELLS_DIRECT: u32 = 1;
pub const HOTTY_CELLS_CANCEL: u32 = 2;
pub const HOTTY_CELLS_SCROLLBACK: u32 = 4;
pub const HOTTY_CELLS_SCREEN: u32 = 8;

fn cells_input(c: Option<&HottyCellsInput>) -> CellsInput {
    let Some(c) = c else {
        return CellsInput::default();
    };
    CellsInput {
        direct: c.flags & HOTTY_CELLS_DIRECT != 0,
        cancel: c.flags & HOTTY_CELLS_CANCEL != 0,
        scrollback: c.flags & HOTTY_CELLS_SCROLLBACK != 0,
        screen: (c.flags & HOTTY_CELLS_SCREEN != 0).then_some((c.sx, c.sy)),
    }
}

/// `hotty_host_scroll`, with what the terminal tells for the input over
/// cells (SPEC §9.13): see include/hotty_blitz.h and `Host::scroll_cells`.
///
/// # Safety
/// `h` and `scroll` must be valid; `surface` NUL-terminated or null;
/// `cells` and `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_scroll_cells(
    h: *mut HottyHost,
    surface: *const c_char,
    scroll: *const HottyScroll,
    cells: *const HottyCellsInput,
    fx: *const HottyEffects,
) -> bool {
    let cells = unsafe { cells.as_ref() };
    unsafe { scroll_with(h, surface, scroll, cells, fx) }
}

/// # Safety
/// As `hotty_host_scroll_cells`.
unsafe fn scroll_with(
    h: *mut HottyHost,
    surface: *const c_char,
    scroll: *const HottyScroll,
    cells: Option<&HottyCellsInput>,
    fx: *const HottyEffects,
) -> bool {
    let Some(w) = (unsafe { scroll.as_ref() }).copied() else {
        return false;
    };
    let surface = unsafe { name(surface) }.unwrap_or("");
    let fx = unsafe { fx.as_ref() };
    let cells = cells_input(cells);
    let input = ScrollInput {
        device: device(w.kind),
        x: w.x,
        y: w.y,
        dx: w.dx,
        dy: w.dy,
        unit: match w.unit {
            HOTTY_SCROLL_LINES => ScrollUnit::Lines,
            HOTTY_SCROLL_PAGES => ScrollUnit::Pages,
            _ => ScrollUnit::Pixels,
        },
        precise: w.precise,
        phase: match w.phase {
            HOTTY_SCROLL_BEGIN => ScrollPhase::Begin,
            HOTTY_SCROLL_UPDATE => ScrollPhase::Update,
            HOTTY_SCROLL_END => ScrollPhase::End,
            HOTTY_SCROLL_MOMENTUM => ScrollPhase::Momentum,
            HOTTY_SCROLL_MOMENTUM_END => ScrollPhase::MomentumEnd,
            _ => ScrollPhase::None,
        },
        velocity: (w.vx, w.vy),
        mods: mods(w.mods),
    };
    // A step of the wheel over a surface painting away waits for it there
    // (`Host::scroll`): the terminal doesn't wait for the paint under its
    // lock. Anything else brings it home.
    guard_at(h, false, Home::None, |h| {
        let t0 = trace::now();
        let out = h.host.scroll_cells(surface, &input, &cells);
        run_paced(h, out.effects, fx);
        trace::span(
            "blitz.wheel",
            t0,
            &[
                ("taken", Arg::U(out.taken as u64)),
                ("phase", Arg::U(u64::from(w.phase))),
                ("unit", Arg::U(u64::from(w.unit))),
            ],
        );
        out.taken
    })
}

/// A touchpad's pinch: see `hotty_host_pinch` and include/hotty_blitz.h.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HottyPinch {
    pub phase: u32,
    pub x: f32,
    pub y: f32,
    pub scale: f64,
    pub angle: f64,
    pub dx: f32,
    pub dy: f32,
    pub mods: u32,
}

/// A touchpad's pinch or rotation over `surface` (SPEC §9.8): see
/// include/hotty_blitz.h and `Host::pinch`. Returns true if an element
/// takes it as a gesture.
///
/// # Safety
/// `h`, `surface` and `pinch` must be valid; `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_pinch(
    h: *mut HottyHost,
    surface: *const c_char,
    pinch: *const HottyPinch,
    fx: *const HottyEffects,
) -> bool {
    if unsafe { name(surface) }.is_none() {
        return false;
    }
    unsafe { pinch_with(h, surface, pinch, None, fx) }
}

/// `hotty_host_pinch`, with what the terminal tells for the input over
/// cells (SPEC §9.13): over the cells too (`surface` null). See
/// include/hotty_blitz.h and `Host::pinch_cells`.
///
/// # Safety
/// `h` and `pinch` must be valid; `surface` NUL-terminated or null;
/// `cells` and `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_pinch_cells(
    h: *mut HottyHost,
    surface: *const c_char,
    pinch: *const HottyPinch,
    cells: *const HottyCellsInput,
    fx: *const HottyEffects,
) -> bool {
    let cells = unsafe { cells.as_ref() };
    unsafe { pinch_with(h, surface, pinch, cells, fx) }
}

/// # Safety
/// As `hotty_host_pinch_cells`.
unsafe fn pinch_with(
    h: *mut HottyHost,
    surface: *const c_char,
    pinch: *const HottyPinch,
    cells: Option<&HottyCellsInput>,
    fx: *const HottyEffects,
) -> bool {
    let Some(p) = (unsafe { pinch.as_ref() }).copied() else {
        return false;
    };
    let surface = unsafe { name(surface) }.unwrap_or("");
    let fx = unsafe { fx.as_ref() };
    let cells = cells_input(cells);
    let input = PinchInput {
        phase: match p.phase {
            0 => PinchPhase::Begin,
            1 => PinchPhase::Update,
            2 => PinchPhase::End,
            _ => PinchPhase::Cancel,
        },
        x: p.x,
        y: p.y,
        scale: p.scale,
        angle: p.angle,
        dx: p.dx,
        dy: p.dy,
        mods: mods(p.mods),
    };
    let home = if surface.is_empty() {
        Home::None
    } else {
        Home::Named(surface)
    };
    guard_at(h, false, home, |h| {
        let out = h.host.pinch_cells(surface, &input, &cells);
        run_paced(h, out.effects, fx);
        out.taken
    })
}

/// The pointers of the device the host draws on (SPEC §8): see
/// include/hotty_blitz.h and `Host::set_pointers`.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_pointers(
    h: *mut HottyHost,
    primary: u32,
    mouse: bool,
    pen: bool,
    touch: bool,
) {
    let primary = (primary != HOTTY_POINTER_NONE).then(|| device(primary));
    guard(h, (), |h| {
        h.host.set_pointers(Pointers {
            primary,
            mouse,
            pen,
            touch,
        })
    })
}

/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_middle_paste(h: *mut HottyHost, enabled: bool) {
    guard(h, (), |h| h.host.set_middle_paste(enabled))
}

/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_context_menu_on_release(
    h: *mut HottyHost,
    on_release: bool,
) {
    guard(h, (), |h| h.host.set_context_menu_on_release(on_release))
}

/// Offers ContextMenu or Shift+F10 after the surface's normal key routing.
///
/// # Safety
/// `h` and `surface` must be valid; `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_menu_key(
    h: *mut HottyHost,
    surface: *const c_char,
    shift_f10: bool,
    fx: *const HottyEffects,
) -> bool {
    let Some(surface) = (unsafe { name(surface) }) else {
        return false;
    };
    let fx = unsafe { fx.as_ref() };
    guard_at(h, false, Home::Named(surface), |h| {
        let effects = h.host.menu_key(surface, shift_f10);
        let taken = !effects.is_empty();
        run_paced(h, effects, fx);
        taken
    })
}

/// A report of the mouse's primary button for a finger in the cells (SPEC
/// §9.6), which the terminal makes as it reports the mouse's: in the
/// program's mode and encoding. See `hotty_host_input`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HottyMouse {
    /// 0 a move with the button held, 1 the press, 2 the release.
    pub kind: u32,
    /// Device pixels from the top left of the screen's cells.
    pub x: f32,
    pub y: f32,
    /// The screen's cell, from 0 at its top left: negative, or past the
    /// screen, where the finger is off it.
    pub c: i32,
    pub r: i32,
    /// As for pointer events: 1 shift, 2 ctrl, 4 alt, 8 super. Leave out
    /// one with which the terminal keeps a mouse press for itself, such as
    /// shift where shift and a press select (SPEC §9.6).
    pub mods: u32,
}

/// The most reports one call of `hotty_host_input` makes.
pub const HOTTY_MOUSE_MAX: usize = 4;

fn mod_bits(m: Mods) -> u32 {
    u32::from(m.shift) | u32::from(m.ctrl) << 1 | u32::from(m.alt) << 2 | u32::from(m.super_) << 3
}

/// A key for the focused surface as the user pressed it, offered first,
/// before the terminal's own shortcuts and the bindings that translate keys
/// (SPEC §10.4). A press has up to two names, UTF-8, as myelin key names
/// write them, from the key event, with the platform's command key as
/// `super`:
/// - `physical`: the physical key, with the modifiers held
///   (`ctrl+key_w`, `super+arrow_left`, `backspace`); or, for a modifier
///   tapped alone and named on its release, its sided key (`shift_left`);
/// - `other`: the character it types, with the modifiers (`ctrl+w`,
///   `super+c`); or, for that modifier, the modifier key (`shift`). Empty
///   for a key that types no character, such as `arrow_left`.
///
/// Either may be empty (`*_len` 0, the pointer may then be null), not both.
/// The host looks the physical name up first: the surface uses the press if
/// it uses either name, and where a keymap binds both, the physical binding
/// wins. For keys that type no text. Returns true if the surface used it;
/// its events then go through `fx`, and the terminal does nothing more with
/// the key. On false nothing happened: the terminal goes on, with its
/// shortcuts and then [`hotty_host_key_bytes`].
///
/// # Safety
/// `h` must be valid; `physical` and `other` must hold `physical_len` and
/// `other_len` bytes (a pointer may be null when its length is 0); `fx` may
/// be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_key_pressed(
    h: *mut HottyHost,
    physical: *const u8,
    physical_len: usize,
    other: *const u8,
    other_len: usize,
    fx: *const HottyEffects,
) -> bool {
    let fx = unsafe { fx.as_ref() };
    let text = |p: *const u8, n: usize| -> Option<&str> {
        if p.is_null() || n == 0 {
            return Some("");
        }
        std::str::from_utf8(unsafe { std::slice::from_raw_parts(p, n) }).ok()
    };
    let (Some(physical), Some(other)) = (text(physical, physical_len), text(other, other_len))
    else {
        return false;
    };
    if physical.is_empty() && other.is_empty() {
        return false;
    }
    guard_at(h, false, Home::Focused, |h| {
        let Some(surface) = h.host.focused_surface().map(str::to_string) else {
            return false;
        };
        h.host.set_paste(fx.is_some_and(|f| f.paste.is_some()));
        let t0 = trace::now();
        let outcome = h.host.key_pressed(&surface, physical, other);
        run_paced(h, outcome.effects, fx);
        trace::span(
            "blitz.key",
            t0,
            &[("taken", Arg::U(outcome.consumed as u64))],
        );
        outcome.consumed
    })
}

/// A key for the focused surface, as the bytes the terminal would send the
/// program for it (SPEC §10.4): its key encoding, in the modes the program
/// set, or what a binding writes. Returns true if the surface used any of
/// the keys in them; the others then reach the program through `fx`'s
/// replies, in order. On false the host sends the bytes to the program as
/// usual.
///
/// # Safety
/// `h` must be valid; `data` must hold `len` bytes (it may be null when
/// `len` is 0); `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_key_bytes(
    h: *mut HottyHost,
    data: *const u8,
    len: usize,
    fx: *const HottyEffects,
) -> bool {
    let fx = unsafe { fx.as_ref() };
    if data.is_null() || len == 0 {
        return false;
    }
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    guard_at(h, false, Home::Focused, |h| {
        let Some(surface) = h.host.focused_surface().map(str::to_string) else {
            return false;
        };
        h.host.set_paste(fx.is_some_and(|f| f.paste.is_some()));
        let t0 = trace::now();
        let outcome = h.host.key_bytes(&surface, bytes);
        run_paced(h, outcome.effects, fx);
        trace::span(
            "blitz.keybytes",
            t0,
            &[("taken", Arg::U(outcome.consumed as u64))],
        );
        outcome.consumed
    })
}

/// Takes the keyboard from `surface` (a click landed elsewhere).
///
/// # Safety
/// `h` and `surface` must be valid; `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_blur(
    h: *mut HottyHost,
    surface: *const c_char,
    fx: *const HottyEffects,
) {
    let Some(surface) = (unsafe { name(surface) }) else {
        return;
    };
    let fx = unsafe { fx.as_ref() };
    guard_at(h, (), Home::Named(surface), |h| {
        let fx_ = h.host.blur(surface);
        run_paced(h, fx_, fx)
    })
}

/// The surface holding the keyboard, or null. Valid until the next call.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_focused(h: *mut HottyHost) -> *const c_char {
    guard_at(h, std::ptr::null(), Home::Focused, |h| {
        h.focused = h.host.focused_surface().and_then(|s| CString::new(s).ok());
        h.focused.as_ref().map_or(std::ptr::null(), |c| c.as_ptr())
    })
}

/// The pointer's shape over `surface` after the last pointer event, as a CSS
/// `cursor` name ("pointer", "text", ...), or NULL for the host's own.
/// Valid until the next call.
///
/// # Safety
/// `h` must be valid, `surface` NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_cursor(
    h: *mut HottyHost,
    surface: *const c_char,
) -> *const c_char {
    let Some(surface) = (unsafe { name(surface) }) else {
        return std::ptr::null();
    };
    guard_at(h, std::ptr::null(), Home::None, |h| {
        // Away (away.rs): the shape it had.
        if h.host.is_away(surface) {
            return h.cursor.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
        }
        h.cursor = h.host.cursor(surface).and_then(|c| CString::new(c).ok());
        h.cursor.as_ref().map_or(std::ptr::null(), |c| c.as_ptr())
    })
}

/// The hyperlink under the pointer on `surface` after the last pointer
/// event (SPEC §9: a link with `target="_blank"`), as its url, or NULL. The
/// terminal treats it as it treats an OSC 8 hyperlink: its gesture, its
/// feedback, its policies. Valid until the next call.
///
/// # Safety
/// `h` must be valid, `surface` NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_hyperlink(
    h: *mut HottyHost,
    surface: *const c_char,
) -> *const c_char {
    let Some(surface) = (unsafe { name(surface) }) else {
        return std::ptr::null();
    };
    guard_at(h, std::ptr::null(), Home::None, |h| {
        // Away (away.rs): the link it had.
        if h.host.is_away(surface) {
            return h
                .hyperlink
                .as_ref()
                .map_or(std::ptr::null(), |c| c.as_ptr());
        }
        h.hyperlink = h.host.hyperlink(surface).and_then(|u| CString::new(u).ok());
        h.hyperlink
            .as_ref()
            .map_or(std::ptr::null(), |c| c.as_ptr())
    })
}

/// The text selected in the host, UTF-8, or NULL when nothing is (SPEC
/// §11): the selection of a surface's document, or of the focused text
/// field, never a password field's. The terminal's copy takes it when the
/// terminal has no selection of its own, and its copy on select after a
/// press's release. Valid until the next call.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_selected_text(h: *mut HottyHost) -> *const c_char {
    guard_at(h, std::ptr::null(), Home::Focused, |h| {
        h.selected = h
            .host
            .selected_text()
            .and_then(|t| CString::new(t.replace('\0', "")).ok());
        h.selected.as_ref().map_or(std::ptr::null(), |c| c.as_ptr())
    })
}

/// A press's two names from the C ABI (SPEC §10.4), each possibly empty;
/// `None` when both are or either is not UTF-8.
unsafe fn press<'a>(
    p: *const u8,
    pn: usize,
    o: *const u8,
    on: usize,
) -> Option<(&'a str, &'a str)> {
    let text = |p: *const u8, n: usize| -> Option<&'a str> {
        if p.is_null() || n == 0 {
            return Some("");
        }
        std::str::from_utf8(unsafe { std::slice::from_raw_parts(p, n) }).ok()
    };
    let (p, o) = (text(p, pn)?, text(o, on)?);
    (!p.is_empty() || !o.is_empty()).then_some((p, o))
}

/// A key as pressed, for the selection in a surface's document outside a
/// text field (SPEC §11), offered before the surface that has the keyboard
/// and the terminal's own shortcuts, whether or not a surface has the
/// keyboard. It has up to two names, as for [`hotty_host_key_pressed`]
/// (`physical`, `other`; either may be empty, not both); the selection's
/// keymap goes by the first it binds, the physical one first. 0: no surface
/// has such a selection, and the key goes on. 1: the selection's keymap
/// binds the key to `copy`; `*text` is the text to put on the clipboard,
/// valid until the next call, and the key goes no further. 2: it does not,
/// and the key goes on as if nothing were selected, the terminal copying
/// nothing with it.
///
/// # Safety
/// `h` must be valid, `physical` and `other` must point to their lengths in
/// bytes (null when 0), and `text` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_copy_key(
    h: *mut HottyHost,
    physical: *const u8,
    physical_len: usize,
    other: *const u8,
    other_len: usize,
    text: *mut *const c_char,
) -> c_int {
    let Some((physical, other)) = (unsafe { press(physical, physical_len, other, other_len) })
    else {
        return 0;
    };
    guard_at(h, 0, Home::Focused, |h| {
        match h.host.copy_key(physical, other) {
            CopyKey::None => 0,
            CopyKey::Other => 2,
            CopyKey::Copy(t) => {
                h.selected = CString::new(t.replace('\0', "")).ok();
                if let (Some(out), Some(c)) = (unsafe { text.as_mut() }, h.selected.as_ref()) {
                    *out = c.as_ptr();
                }
                1
            }
        }
    })
}

/// Types the UTF-8 `text` into the focused text field of the surface that
/// has the keyboard, as a field's `paste` does (SPEC §10.2, §11): the
/// clipboard read for `fx.paste`, or the terminal's own paste, which then
/// does not reach the program. False when no text field has the keyboard:
/// the terminal pastes to the program as usual. Its events go through `fx`.
///
/// # Safety
/// `h` must be valid, `text` must point to `len` bytes, and `fx` must be
/// null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_paste(
    h: *mut HottyHost,
    text: *const u8,
    len: usize,
    fx: *const HottyEffects,
) -> bool {
    let fx = unsafe { fx.as_ref() };
    let text = if text.is_null() || len == 0 {
        String::new()
    } else {
        String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(text, len) }).into_owned()
    };
    guard_at(h, false, Home::Focused, |h| match h.host.paste(&text) {
        Some(effects) => {
            run_paced(h, effects, fx);
            true
        }
        None => false,
    })
}

/// Drops every surface's selection: there is one selection across the
/// terminal (SPEC §11), and the user pressed on the cells or selected
/// there. A press on a surface drops the others' itself.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_clear_selection(h: *mut HottyHost) {
    guard(h, (), |h| h.host.clear_selection(None))
}

/// The host's half of the network policy (SPEC §7.2), in CSP's syntax:
/// `img-src https://example.com; font-src https:`. Null or empty: none, as
/// a new host starts. The capabilities report it (`net`).
///
/// # Safety
/// `h` must be valid; `policy` null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_network(h: *mut HottyHost, policy: *const c_char) {
    let policy = if policy.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(policy) }
            .to_string_lossy()
            .into_owned()
    };
    guard(h, (), |h| h.host.set_network(&policy))
}

/// A context pointer the terminal vouches for on any thread.
struct WakeCtx(*mut c_void);
unsafe impl Send for WakeCtx {}
unsafe impl Sync for WakeCtx {}

impl WakeCtx {
    /// The pointer, through the whole (Send) value: a closure that named
    /// the field would capture the bare pointer.
    fn ptr(&self) -> *mut c_void {
        self.0
    }
}

/// `wake(ctx)` is called on a fetching thread when something a document
/// fetched from the network arrives, or fails: render then, on the
/// terminal's own thread (`hotty_host_has_dirty` is true). It must return
/// quickly and not call into hotty-blitz. Null `wake` removes it. Once this
/// returns, the old one is not called again; nor is any after
/// `hotty_host_free`.
///
/// # Safety
/// `h` must be valid; `ctx` must stay valid for `wake` until it is
/// replaced or the host freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_waker(
    h: *mut HottyHost,
    wake: Option<extern "C" fn(ctx: *mut c_void)>,
    ctx: *mut c_void,
) {
    guard_at(h, (), Home::None, |h| match wake {
        Some(wake) => {
            let ctx = WakeCtx(ctx);
            h.host.set_waker(move || wake(ctx.ptr()));
        }
        None => h.host.clear_waker(),
    })
}

/// The terminal lets the pointer pass through where a surface does not take
/// it (`hotty_host_takes_pointer`): the capabilities then list the feature
/// `passthrough` (SPEC §4, §9.3).
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_passthrough(h: *mut HottyHost, on: bool) {
    guard(h, (), |h| h.host.set_passthrough(on))
}

/// The terminal offers input over cells (SPEC §9.13): the capabilities of
/// a 0.13 session list `zones`, and `padswipe` with it where the terminal
/// tells a direct touchpad scroll's begin and stop (`HOTTY_CELLS_DIRECT`).
/// Turning it off ends what the zones hold (`Host::set_zones`).
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_zones(h: *mut HottyHost, on: bool, padswipe: bool) {
    guard(h, (), |h| h.host.set_zones(on, padswipe))
}

/// The terminal's window lost focus: a swipe or a gesture a zone holds
/// ends with `cut`, its events to `fx`, and the rest of what the zones
/// hold goes nowhere (SPEC §9.13). An input that holds a stage's camera
/// ends the same way: at rest, with `cut` in its report (§9.12).
///
/// # Safety
/// `h` must be valid; `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_cancel_cells_input(h: *mut HottyHost, fx: *const HottyEffects) {
    let fx = unsafe { fx.as_ref() };
    guard_at(h, (), Home::None, |h| {
        let effects = h.host.cancel_cells_input();
        run_paced(h, effects, fx);
    })
}

/// The terminal passes its platform's count of each press to
/// `hotty_host_input`: the capabilities list the feature `count` (SPEC
/// §4, §9).
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_counts(h: *mut HottyHost, on: bool) {
    guard(h, (), |h| h.host.set_counts(on))
}

/// The terminal draws backdrops under the cells (hotty 0.6, V6-06): a
/// placement with `b=1` reaches `place` as one, and the capabilities list
/// the feature `backdrop` (Host::set_backdrops).
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_backdrops(h: *mut HottyHost, on: bool) {
    guard(h, (), |h| h.host.set_backdrops(on))
}

/// The user asked the system the terminal runs on for less motion (SPEC §8):
/// `prefers-reduced-motion` is `reduce` in every surface, those made later
/// too, and `no-preference` when `reduce` is false, as it is for a new host
/// (Host::set_reduced_motion). A change draws every surface again.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_reduced_motion(h: *mut HottyHost, reduce: bool) {
    guard(h, (), |h| h.host.set_reduced_motion(reduce))
}

/// The terminal plays loops itself (Host::set_hand_over): `hotty_host_render`
/// hands a surface's over through `f` once they are seen whole, and takes
/// them off through it before anything else of the surface is drawn. NULL,
/// as a host starts: hotty-blitz draws them; turned off, the old `f`
/// hears what it played taken off at the next render.
///
/// # Safety
/// `h` must be valid; `f`, when not NULL, callable until it is replaced
/// and one more render has run.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_loops(h: *mut HottyHost, f: Option<HottyLoopsFn>) {
    guard(h, (), |h| {
        if f.is_none() && h.loops.is_some() {
            h.loops_off = h.loops;
        }
        h.loops = f;
        h.host.set_hand_over(f.is_some());
    })
}

/// The refresh rate of the display the terminal's window is on, in
/// millihertz (Host::set_refresh_rate): CSS animations, transitions and
/// fading scrollbars ask for frames at that rate through
/// `hotty_host_next_frame`. 0 when unknown is 60 Hz, as a new host starts;
/// it is clamped to 24–360 Hz.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_refresh_rate(h: *mut HottyHost, millihertz: u32) {
    guard(h, (), |h| h.host.set_refresh_rate(millihertz))
}

/// Whether anybody can see the surface where it is placed
/// (Host::set_seen): false while the terminal's view is scrolled away from
/// its placement, or its window is hidden. What plays on an unseen surface
/// asks for no frames; seen again, it asks at once. Surfaces start seen.
///
/// # Safety
/// `h` must be valid, `surface` NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_seen(
    h: *mut HottyHost,
    surface: *const c_char,
    seen: bool,
) {
    let Some(surface) = (unsafe { name(surface) }) else {
        return;
    };
    guard_at(h, (), Home::Named(surface), |h| {
        h.host.set_seen(surface, seen)
    })
}

/// Whether the surface takes the pointer at device pixel (`x`, `y`) of the
/// surface (Host::takes_pointer). Where it does not, the host hands the
/// pointer to what is below it (SPEC §9.3).
///
/// # Safety
/// `h` must be valid, `surface` NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_takes_pointer(
    h: *mut HottyHost,
    surface: *const c_char,
    x: f32,
    y: f32,
) -> bool {
    let Some(surface) = (unsafe { name(surface) }) else {
        return false;
    };
    guard_at(h, true, Home::None, |h| {
        // Away (away.rs): it takes the pointer, as most of a surface does.
        h.host.is_away(surface) || {
            h.host.home(surface);
            h.host.takes_pointer(surface, x, y)
        }
    })
}

/// How the host reads keys (SPEC §10.2, §10.4–§10.6), from the terminal's
/// settings: `mod_super`, `mod` is `"super"` (macOS's Command) rather than
/// `"ctrl"` (SPEC §4);
/// `edit`, the edit shortcuts as a `data-keys` value of edit actions
/// (`ctrl+c=copy ctrl+insert=copy …`), null for the defaults;
/// `commands`, the terminal takes `a=edit` (`fx.edit`, `hotty_host_command`);
/// `menus`, it shows the program's menu (`fx.menu`), which the
/// capabilities then list as the feature `menu`. A program that asked for
/// the capabilities hears what changed (`caps`) through `fx`.
///
/// # Safety
/// `h` must be valid; `edit` null or NUL-terminated; `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_keys(
    h: *mut HottyHost,
    mod_super: bool,
    edit: *const c_char,
    commands: bool,
    menus: bool,
    fx: *const HottyEffects,
) {
    let fx = unsafe { fx.as_ref() };
    let edit = (!edit.is_null()).then(|| {
        unsafe { CStr::from_ptr(edit) }
            .to_string_lossy()
            .into_owned()
    });
    let k = crate::KeySettings {
        platform: hotty::keys::Platform {
            modifier: if mod_super {
                hotty::keys::Mod::Super
            } else {
                hotty::keys::Mod::Ctrl
            },
            edit: edit.map(|e| edit_shortcuts(&e)),
        },
        commands,
        menus,
    };
    guard(h, (), |h| {
        let effects = h.host.set_keys(k);
        run_paced(h, effects, fx);
    })
}

/// Edit shortcuts from a `data-keys` value: each edit action with the keys
/// bound to it, canonical, in SPEC §10.2's order. Other bindings, and keys
/// that do not parse, are left out.
fn edit_shortcuts(value: &str) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = hotty::keys::EDIT_ACTIONS
        .iter()
        .map(|a| (a.to_string(), Vec::new()))
        .collect();
    for b in value.split_ascii_whitespace() {
        let Some((k, a)) = b.rsplit_once('=') else {
            continue;
        };
        let (Some(k), Some(slot)) = (
            hotty::keys::parse_key(k),
            out.iter_mut().find(|(x, _)| x == a),
        ) else {
            continue;
        };
        if !slot.1.contains(&k) {
            slot.1.push(k);
        }
    }
    out
}

/// The edit command a press is (SPEC §10.6): the edit action whose shortcut
/// either of its names is (`physical`, `other`, UTF-8 as for
/// [`hotty_host_key_pressed`]; either may be empty, not both), the physical
/// one first. NUL-terminated and static; null for none.
///
/// # Safety
/// `h` must be valid; `physical` and `other` must hold their lengths in
/// bytes (null when 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_edit_command(
    h: *mut HottyHost,
    physical: *const u8,
    physical_len: usize,
    other: *const u8,
    other_len: usize,
) -> *const c_char {
    const NAMES: [&CStr; 6] = [c"select-all", c"copy", c"cut", c"paste", c"undo", c"redo"];
    let Some((physical, other)) = (unsafe { press(physical, physical_len, other, other_len) })
    else {
        return std::ptr::null();
    };
    guard_at(h, std::ptr::null(), Home::Focused, |h| {
        h.host
            .edit_command(physical, other)
            .and_then(|a| NAMES.iter().find(|n| n.to_bytes() == a.as_bytes()))
            .map_or(std::ptr::null(), |n| n.as_ptr())
    })
}

/// Confirms that the terminal delivered a pressed key as an edit command.
///
/// # Safety
/// `h` must be valid; `key` must hold `len` bytes of UTF-8.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_command_key_sent(
    h: *mut HottyHost,
    key: *const u8,
    len: usize,
) {
    let Some((key, _)) = (unsafe { press(key, len, std::ptr::null(), 0) }) else {
        return;
    };
    guard_at(h, (), Home::Focused, |h| h.host.command_key_sent(key))
}

/// Sends the program in the cells the edit command `name` (SPEC §10.6),
/// through `fx`'s reply: from the key `key` (null from a menu), and, for a
/// paste, the clipboard's UTF-8 `text` (null when it holds no text or the
/// terminal cannot read it). `repeat`: the key is held, and this is one of
/// its repeats, which the host paces where the screen's `a=edit` asked for
/// `pace=1`: held while the program has not answered, and merged into one
/// command with `times` (SPEC §9.10). Any other command sends what is held
/// first.
///
/// # Safety
/// `h` must be valid; `name` must be NUL-terminated; `key` null or
/// `key_len` bytes; `text` null or `text_len` bytes; `fx` may be null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn hotty_host_command(
    h: *mut HottyHost,
    name: *const c_char,
    key: *const u8,
    key_len: usize,
    text: *const u8,
    text_len: usize,
    repeat: bool,
    fx: *const HottyEffects,
) {
    let fx = unsafe { fx.as_ref() };
    let Some(name) = (unsafe { self::name(name) }) else {
        return;
    };
    let bytes = |p: *const u8, n: usize| {
        (!p.is_null()).then(|| {
            String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(p, n) }).into_owned()
        })
    };
    let (key, text) = (bytes(key, key_len), bytes(text, text_len));
    guard_at(h, (), Home::None, |h| {
        let effects = h
            .host
            .send_command(name, key.as_deref(), text.as_deref(), repeat);
        trace_send(&effects);
        run_effects(effects, fx);
    })
}

/// What paced surfaces and the terminal's stream hold, through `fx`'s
/// reply: call it before writing anything to the program's input yourself,
/// a key's bytes, a paste or a mouse report, and write those after it, so
/// that no merged event comes after what was typed later (SPEC §9.10).
///
/// # Safety
/// `h` must be valid; `fx` may be null (what was held is dropped).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_flush(h: *mut HottyHost, fx: *const HottyEffects) {
    let fx = unsafe { fx.as_ref() };
    guard_at(h, (), Home::None, |h| {
        let effects = h.host.flush_held();
        trace_send(&effects);
        run_effects(effects, fx);
    })
}

/// The modifier keys held changed, with no pointer move (`mods` as for
/// pointer events: 1 shift, 2 ctrl, 4 alt, 8 super): the pointer over an
/// element with `move` in its `data-on` sends a `move` with them (SPEC
/// §9.4), through `fx`.
///
/// # Safety
/// `h` must be valid; `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_modifiers(
    h: *mut HottyHost,
    mods: u32,
    fx: *const HottyEffects,
) {
    let fx = unsafe { fx.as_ref() };
    guard_at(h, (), Home::None, |h| {
        let effects = h.host.modifiers(self::mods(mods));
        run_paced(h, effects, fx);
    })
}

/// A key that reaches the program in the cells, while a level of the
/// program's menu may show (SPEC §10.7): `escape`, and a key it does not
/// list, hide the level. The key has up to two names, UTF-8 as for
/// [`hotty_host_key_pressed`] (either may be empty, not both); it is listed
/// if the level lists either. The key still reaches the program.
///
/// # Safety
/// `h` must be valid; `physical` and `other` must hold their lengths in
/// bytes (null when 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_cells_key(
    h: *mut HottyHost,
    physical: *const u8,
    physical_len: usize,
    other: *const u8,
    other_len: usize,
) {
    let Some((physical, other)) = (unsafe { press(physical, physical_len, other, other_len) })
    else {
        return;
    };
    guard_at(h, (), Home::Focused, |h| h.host.cells_key(physical, other))
}

/// The terminal's screen changed, or is told for the first time (SPEC
/// §10.7): leaving the alternate screen drops its menu and its touch areas
/// (§9.6), and any change hides the level shown.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_screen(h: *mut HottyHost, alt: bool) {
    guard(h, (), |h| h.host.set_screen(alt))
}

/// Updates the terminal modes that determine whether a gesture chains at an edge.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_set_scroll_modes(
    h: *mut HottyHost,
    alt_screen: bool,
    mouse_tracking: bool,
) {
    guard(h, (), |h| {
        h.host.set_scroll_modes(alt_screen, mouse_tracking)
    })
}

/// Picks the first item of the program's menu that has the UTF-8 name
/// `name`, depth-first (SPEC §10.7). If it is enabled, sends the program
/// `command` with exactly `{"name": name}` through `fx`'s reply, as
/// `hotty_host_command` does with no key, and returns true; else sends
/// nothing and returns false. For a list of commands the terminal already
/// has, where it may offer the menu's items; it draws none of its own for
/// them. A terminal routes a pick of `copy` or `paste` through its own Edit
/// menu (SPEC §10.6): the selection first, and the clipboard's text.
///
/// # Safety
/// `h` must be valid; `name` must hold `len` bytes; `fx` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hotty_host_pick(
    h: *mut HottyHost,
    name: *const u8,
    len: usize,
    fx: *const HottyEffects,
) -> bool {
    let fx = unsafe { fx.as_ref() };
    if name.is_null() {
        return false;
    }
    let Ok(name) = std::str::from_utf8(unsafe { std::slice::from_raw_parts(name, len) }) else {
        return false;
    };
    guard(h, false, |h| match h.host.menu_pick(name) {
        Some(event) => {
            run_paced(h, vec![Effect::Reply(event)], fx);
            true
        }
        None => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host as `hotty_host_new` makes one, rendering every surface on
    /// the test's thread, so that a render delivers what it drew.
    fn host_new() -> *mut HottyHost {
        let h = unsafe { hotty_host_new(&c_config(0.0)) };
        unsafe { &mut (*h).host }.config.away = None;
        h
    }

    fn c_config(font_size: f32) -> HottyConfig {
        HottyConfig {
            cell_w: 16,
            cell_h: 34,
            scale: 2.0,
            fg: 0xffffff,
            bg: 0,
            palette: [0; 16],
            dark: true,
            font_family: std::ptr::null(),
            font_size,
        }
    }

    #[test]
    fn font_size_passes_through_and_zero_derives_it() {
        let given = unsafe { config(&c_config(14.0)) };
        assert_eq!(given.font_size, Some(14.0));
        assert!(crate::style::host_css(&given).contains("font-size: 14px;"));
        let derived = unsafe { config(&c_config(0.0)) };
        assert_eq!(derived.font_size, None);
        assert!(crate::style::host_css(&derived).contains("font-size: 13.6px;"));
    }

    #[test]
    fn hit_through_the_c_abi_borrows_a_target_and_leaves_failed_outputs_alone() {
        let h = two_surfaces();
        let host = unsafe { &mut (*h).host };
        host.handle(&hotty::Message::new(
            [("a", "doc"), ("s", "a")].into_iter().collect(),
            b"<style>body{margin:0}</style><div id=d data-on=drop style='height:100px' data-steps='2 2'>d</div>".to_vec(),
        ));
        let mut out = HottyHit {
            t: std::ptr::null(),
            tx: -2,
            ty: -2,
        };
        assert!(unsafe { hotty_host_hit(h, c"a".as_ptr(), 0, 0, &mut out) });
        assert_eq!(unsafe { CStr::from_ptr(out.t) }.to_str().unwrap(), "d");
        assert_eq!((out.tx, out.ty), (0, 0));
        assert!(!unsafe { hotty_host_hit(h, c"missing".as_ptr(), 0, 0, &mut out) });
        assert_eq!((out.tx, out.ty), (0, 0));
        assert!(unsafe { hotty_host_hit(h, c"a".as_ptr(), -1, 0, &mut out) });
        assert_eq!(unsafe { CStr::from_ptr(out.t) }.to_bytes(), b"");
        assert_eq!((out.tx, out.ty), (-1, -1));
        unsafe { hotty_host_free(h) };
    }

    /// A host with surfaces `a` and `b`, placed and drawn.
    fn two_surfaces() -> *mut HottyHost {
        let h = host_new();
        let host = unsafe { &mut (*h).host };
        for s in ["a", "b"] {
            let cmd = |pairs: &[(&str, &str)], payload: &str| {
                hotty::Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
            };
            host.handle(&cmd(&[("a", "doc"), ("s", s), ("q", "2")], "<p>x</p>"));
            host.handle(&cmd(
                &[("a", "place"), ("s", s), ("c", "4"), ("r", "1"), ("q", "2")],
                "",
            ));
        }
        host.render_dirty(&mut |_, _, _| {});
        h
    }

    fn names(h: *mut HottyHost) -> Vec<String> {
        unsafe { &(*h).host }
            .surface_names()
            .map(String::from)
            .collect()
    }

    #[test]
    fn a_panic_in_a_surface_costs_that_surface() {
        let h = two_surfaces();
        guard(h, (), |h| {
            crate::enter(&mut h.host.working, "a");
            panic!("a broken document");
        });
        let host = unsafe { &mut *h };
        assert!(!host.dead);
        assert_eq!(names(h), ["b"]);
        // Its picture goes with the next events; the host still has them due.
        assert!(host.host.has_dirty());
        let events = host.host.take_events();
        assert!(matches!(&events[..], [Effect::Delete { surface }] if surface == "a"));
        assert!(!host.host.has_dirty());
        // The other surface still takes commands.
        let ok = guard(h, false, |h| {
            h.host.handle(&hotty::Message::new(
                [("a", "delta"), ("s", "b"), ("q", "2")]
                    .into_iter()
                    .collect(),
                // {"ops": [{"op": "text", "t": "p", "v": "y"}]}
                b"\x81\xa3ops\x91\x83\xa2op\xa4text\xa1t\xa1p\xa1v\xa1y".to_vec(),
            ));
            true
        });
        assert!(ok);
        unsafe { hotty_host_free(h) };
    }

    extern "C" fn collect(ctx: *mut c_void, data: *const u8, len: usize) {
        let out = unsafe { &mut *(ctx as *mut Vec<u8>) };
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(data, len) });
    }

    #[test]
    fn a_context_press_and_a_long_press_through_the_c_abi() {
        // Cells 16×34 device pixels, 2 per CSS pixel: #i is 10×2 cells.
        let h = host_new();
        let cmd = |pairs: &[(&str, &str)], payload: &str| {
            hotty::Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
        };
        let host = unsafe { &mut (*h).host };
        host.handle(&cmd(
            &[("a", "doc"), ("s", "x"), ("q", "2")],
            "<style>body{margin:0}b{position:absolute;display:block;left:0;width:80px;height:34px}\
             </style><b id=i data-on=contextmenu style=\"top:0\">i</b><b id=n style=\"top:34px\">n</b>",
        ));
        host.handle(&cmd(
            &[
                ("a", "place"),
                ("s", "x"),
                ("c", "20"),
                ("r", "4"),
                ("q", "2"),
            ],
            "",
        ));
        host.render_dirty(&mut |_, _, _| {});
        let mut sent: Vec<u8> = Vec::new();
        // What `reply` collects: the closures below take it through this.
        let sp = &mut sent as *mut Vec<u8>;
        let fx = HottyEffects {
            ctx: sp as *mut c_void,
            reply: Some(collect),
            place: None,
            remove: None,
            hide: None,
            clipboard: None,
            paste: None,
            edit: None,
            menu: None,
            cells: None,
        };
        let s = c"x";
        let q = c"a=q:n=1:v=0.11;";
        unsafe { hotty_host_osc(h, q.as_ptr().cast(), q.to_bytes().len(), &fx) };
        sent.clear();
        let button = |surface: *const c_char, phase: u32, x: f32, y: f32, mods: u32| {
            let input = HottyInput {
                kind: HOTTY_POINTER_MOUSE,
                phase,
                x,
                y,
                button: 2,
                mods,
                ..HottyInput::default()
            };
            let null = std::ptr::null_mut();
            unsafe { hotty_host_input(h, surface, &input, null, std::ptr::null_mut(), &fx) == 2 }
        };
        let press = |x: f32, y: f32, mods: u32| {
            let taken = button(s.as_ptr(), HOTTY_PHASE_DOWN, x, y, mods);
            button(s.as_ptr(), HOTTY_PHASE_UP, x, y, mods);
            (taken, std::mem::take(unsafe { &mut *sp }))
        };
        let (taken, out) = press(40.0, 20.0, 0);
        assert!(taken);
        let text = String::from_utf8_lossy(&out).to_string();
        assert!(
            text.contains("e=contextmenu") && text.contains("t=i"),
            "{text:?}"
        );
        // The kind of pointer first, then msgpack {"area": {..}, "c": 2,
        // "r": 0, "pointer": "mouse"}, with the control's `t` and the body
        // behind it.
        let mut events = Vec::new();
        hotty::host::Splitter::with_max(crate::MAX_COMMAND_BYTES).feed(&out, &mut |o| {
            if let hotty::host::Output::Command(c) = o {
                let body: serde_json::Value = rmp_serde::from_slice(&c.payload).unwrap();
                events.push((c.get("e").unwrap_or("").to_string(), body));
            }
        });
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(
            events[0],
            ("pointer".into(), serde_json::json!({"pointer": "mouse"}))
        );
        assert_eq!(events[1].0, "contextmenu");
        assert_eq!(events[1].1["pointer"], "mouse");
        assert_eq!(
            (&events[1].1["c"], &events[1].1["r"]),
            (&2.into(), &0.into())
        );
        // Not taken, and nothing sent: no opt-in there, Shift, no surface.
        for (x, y, m) in [(40.0, 90.0, 0), (40.0, 20.0, 1)] {
            let (taken, out) = press(x, y, m);
            assert!(!taken && out.is_empty());
        }
        assert!(!button(std::ptr::null(), HOTTY_PHASE_DOWN, 40.0, 20.0, 0));
        button(std::ptr::null(), HOTTY_PHASE_UP, 40.0, 20.0, 0);
        // A long press: phase 4 returns 2 with the press, and the lift 2.
        let phase = |p: u32, y: f32| {
            let input = HottyInput {
                kind: HOTTY_POINTER_TOUCH,
                phase: p,
                x: 40.0,
                y,
                ..HottyInput::default()
            };
            let null = std::ptr::null_mut();
            let r =
                unsafe { hotty_host_input(h, s.as_ptr(), &input, null, std::ptr::null_mut(), &fx) };
            (r, std::mem::take(unsafe { &mut *sp }))
        };
        assert_eq!(phase(0, 20.0).0, 0);
        let (r, out) = phase(4, 20.0);
        assert_eq!(r, 2);
        assert!(String::from_utf8_lossy(&out).contains("t=i"));
        let (r, out) = phase(2, 20.0);
        assert_eq!((r, out.is_empty()), (2, true));
        // Elsewhere a long press is the terminal's.
        phase(0, 90.0);
        assert_eq!(phase(4, 90.0), (0, Vec::new()));
        phase(2, 90.0);
        // Each version reports its own event for the same gestures.
        let query = |v: &str| {
            let body = format!("a=q:n=1:v={v};");
            unsafe { hotty_host_osc(h, body.as_ptr(), body.len(), &fx) };
            std::mem::take(unsafe { &mut *sp })
        };
        for v in ["0.11", "0.12", "0.11,0.12"] {
            assert!(String::from_utf8_lossy(&query(v)).contains("a=ok"));
            let (taken, bytes) = press(40.0, 20.0, 0);
            assert!(taken);
            assert!(String::from_utf8_lossy(&bytes).contains("e=contextmenu"));
            phase(0, 20.0);
            assert_eq!(phase(4, 20.0).0, 2);
            assert_eq!(phase(2, 20.0), (2, Vec::new()));
        }
        unsafe { hotty_host_free(h) };
    }

    #[test]
    fn a_finger_in_an_area_is_the_mouse_through_the_c_abi() {
        // Cells 16×34 device pixels, 2 device pixels per CSS pixel.
        let h = host_new();
        let body = rmp_serde::to_vec_named(&serde_json::json!({
            "areas": [{"c": 1, "r": 0, "w": 10, "h": 1, "drag": "x"}]
        }))
        .unwrap();
        unsafe { &mut (*h).host }.handle(&hotty::Message::new(
            [("a", "touch"), ("q", "2")].into_iter().collect(),
            body,
        ));
        let mut mouse = [HottyMouse::default(); HOTTY_MOUSE_MAX];
        let mut n = 9;
        let mut touch = |phase: u32, x: f32, mods: u32, reports: bool| unsafe {
            let input = HottyInput {
                kind: HOTTY_POINTER_TOUCH,
                phase,
                x,
                y: 17.0,
                mods,
                flags: if reports { HOTTY_INPUT_REPORTS } else { 0 } | HOTTY_INPUT_AT_SCREEN,
                ..HottyInput::default()
            };
            let r = hotty_host_input(
                h,
                std::ptr::null(),
                &input,
                mouse.as_mut_ptr(),
                &mut n,
                std::ptr::null(),
            );
            (r, mouse[..n].to_vec())
        };
        // Outside the area, and in it while the program reads no mouse: the
        // terminal's.
        assert_eq!(touch(0, 8.0, 0, true), (0, vec![]));
        assert_eq!(touch(0, 24.0, 0, false), (0, vec![]));
        // In it, with shift: undecided, then 20 CSS px across, the mouse's.
        assert_eq!(touch(0, 24.0, 1, true), (1, vec![]));
        let (r, got) = touch(1, 64.0, 2, true);
        assert_eq!(r, 2);
        let m = |kind, x, c, mods| HottyMouse {
            kind,
            x,
            y: 17.0,
            c,
            r: 0,
            mods,
        };
        assert_eq!(got, [m(1, 24.0, 1, 1), m(0, 64.0, 4, 2)]);
        assert_eq!(touch(2, -40.0, 8, true), (2, vec![m(2, -40.0, -3, 8)]));
        // A phase there is no such: nothing.
        assert_eq!(touch(9, 24.0, 0, true), (0, vec![]));
        unsafe { hotty_host_free(h) };
    }

    #[test]
    fn a_long_press_that_drags_through_the_c_abi() {
        // Cells 16×34 device pixels, 2 per CSS pixel: #d is 10×4 cells.
        let h = host_new();
        let cmd = |pairs: &[(&str, &str)], payload: &str| {
            hotty::Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
        };
        let host = unsafe { &mut (*h).host };
        host.handle(&cmd(&[("a", "q"), ("v", "0.12")], ""));
        host.handle(&cmd(
            &[("a", "doc"), ("s", "x"), ("q", "2")],
            "<style>body{margin:0}b{position:absolute;display:block;left:0;top:0;width:80px;\
             height:68px}</style><b id=d data-on=drag data-drag=hold>d</b>",
        ));
        host.handle(&cmd(
            &[
                ("a", "place"),
                ("s", "x"),
                ("c", "20"),
                ("r", "4"),
                ("q", "2"),
            ],
            "",
        ));
        host.render_dirty(&mut |_, _, _| {});
        let mut sent: Vec<u8> = Vec::new();
        let sp = &mut sent as *mut Vec<u8>;
        let fx = HottyEffects {
            ctx: sp as *mut c_void,
            reply: Some(collect),
            place: None,
            remove: None,
            hide: None,
            clipboard: None,
            paste: None,
            edit: None,
            menu: None,
            cells: None,
        };
        let s = c"x";
        let phase = |p: u32, y: f32| {
            let input = HottyInput {
                kind: HOTTY_POINTER_TOUCH,
                phase: p,
                x: 40.0,
                y,
                ..HottyInput::default()
            };
            let null = std::ptr::null_mut();
            let r =
                unsafe { hotty_host_input(h, s.as_ptr(), &input, null, std::ptr::null_mut(), &fx) };
            (
                r,
                String::from_utf8_lossy(&std::mem::take(unsafe { &mut *sp })).to_string(),
            )
        };
        // The touch pans (0) until the long press, which begins the drag:
        // from then its moves and its lift are the surface's (2).
        assert_eq!(phase(HOTTY_PHASE_DOWN, 20.0).0, 0);
        let (r, out) = phase(HOTTY_PHASE_HOLD, 20.0);
        assert!(r == 2 && out.contains("e=dragstart"), "{r} {out:?}");
        assert_eq!(phase(HOTTY_PHASE_MOVE, 100.0).0, 2);
        let (r, out) = phase(HOTTY_PHASE_UP, 100.0);
        assert_eq!(r, 2);
        assert!(
            out.contains("e=dragend") && !out.contains("e=click"),
            "{out:?}"
        );
        // A touch that panned first is the terminal's at its long press.
        assert_eq!(phase(HOTTY_PHASE_DOWN, 20.0).0, 0);
        assert_eq!(phase(HOTTY_PHASE_MOVE, 100.0).0, 0);
        assert_eq!(phase(HOTTY_PHASE_HOLD, 100.0), (0, String::new()));
        phase(HOTTY_PHASE_UP, 100.0);
        unsafe { hotty_host_free(h) };
    }

    #[test]
    fn a_panic_in_no_surface_costs_them_all_but_not_the_host() {
        let h = two_surfaces();
        // A call that names no surface: what an earlier call entered no
        // longer counts.
        guard(h, (), |h| crate::enter(&mut h.host.working, "a"));
        guard(h, (), |_| panic!("no surface's fault"));
        let host = unsafe { &mut *h };
        assert!(!host.dead);
        assert!(names(h).is_empty());
        assert_eq!(host.host.take_events().len(), 2);
        unsafe { hotty_host_free(h) };
    }

    /// A host with surfaces `names`, placed and drawn.
    fn surfaces(names: &[&str]) -> *mut HottyHost {
        let h = host_new();
        for s in names {
            add(h, s);
        }
        assert_eq!(render(h), names);
        h
    }

    fn cmd(h: *mut HottyHost, pairs: &[(&str, &str)], payload: &[u8]) {
        let m = hotty::Message::new(pairs.iter().copied().collect(), payload.to_vec());
        unsafe { &mut (*h).host }.handle(&m);
    }

    fn add(h: *mut HottyHost, s: &str) {
        cmd(h, &[("a", "doc"), ("s", s)], b"<p id=p>x</p>");
        cmd(h, &[("a", "place"), ("s", s), ("c", "4"), ("r", "1")], b"");
    }

    /// The text of `s`'s paragraph changes: it draws again.
    fn change(h: *mut HottyHost, s: &str, text: &str) {
        let body = rmp_serde::to_vec_named(&serde_json::json!({
            "ops": [{"op": "text", "t": "p", "v": text}]
        }))
        .unwrap();
        cmd(h, &[("a", "delta"), ("s", s)], &body);
    }

    extern "C" fn drew(
        ctx: *mut c_void,
        surface: *const c_char,
        _: u32,
        _: u32,
        _: *const u8,
        _: usize,
        _: *const HottyRect,
        _: usize,
        _: bool,
    ) {
        let drew = unsafe { &mut *(ctx as *mut Vec<String>) };
        drew.push(unsafe { CStr::from_ptr(surface) }.to_str().unwrap().into());
    }

    /// Renders through the C ABI: the surfaces that drew.
    fn render(h: *mut HottyHost) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        unsafe { hotty_host_render(h, &mut out as *mut _ as *mut c_void, drew) };
        out
    }

    #[test]
    fn feedback_layers_require_an_explicit_supported_version() {
        extern "C" fn decline(
            _: *mut c_void,
            _: *const c_char,
            _: *const feedback::Update,
        ) -> bool {
            false
        }
        let h = surfaces(&["a"]);
        unsafe {
            assert!((*h).feedback.is_none());
            assert!(!hotty_host_set_feedback_layers(h, 6, Some(decline)));
            assert!((*h).feedback.is_none());
            assert!(hotty_host_set_feedback_layers(h, 1, Some(decline)));
            assert!(hotty_host_set_feedback_layers(h, 2, Some(decline)));
            assert!(hotty_host_set_feedback_layers(h, 3, Some(decline)));
            assert!(hotty_host_set_feedback_layers(h, 4, Some(decline)));
            assert!(hotty_host_set_feedback_layers(h, 5, Some(decline)));
            assert!(!hotty_host_set_feedback_layers(h, 0, None));
            assert!((*h).feedback.is_some());
            assert!(hotty_host_set_feedback_layers(h, 1, None));
            change(h, "a", "after unregister");
            assert_eq!(render(h), ["a"]);
            hotty_host_free(h);
        }
    }

    #[test]
    fn reduced_motion_through_the_c_abi_draws_every_surface_again() {
        let h = surfaces(&["a", "b"]);
        assert!(render(h).is_empty());
        unsafe { hotty_host_set_reduced_motion(h, true) };
        let mut drawn = render(h);
        drawn.sort();
        assert_eq!(drawn, ["a", "b"]);
        // The same setting again draws nothing.
        unsafe { hotty_host_set_reduced_motion(h, true) };
        assert!(render(h).is_empty());
        unsafe { hotty_host_set_reduced_motion(h, false) };
        assert_eq!(render(h).len(), 2);
        unsafe { hotty_host_free(h) };
    }

    #[test]
    fn the_devices_pointers_through_the_c_abi_draw_every_surface_again() {
        let h = surfaces(&["a", "b"]);
        assert!(render(h).is_empty());
        unsafe { hotty_host_set_pointers(h, HOTTY_POINTER_TOUCH, false, false, true) };
        assert_eq!(render(h).len(), 2);
        unsafe { hotty_host_set_pointers(h, HOTTY_POINTER_TOUCH, false, false, true) };
        assert!(render(h).is_empty());
        unsafe { hotty_host_set_pointers(h, HOTTY_POINTER_NONE, false, false, false) };
        assert_eq!(render(h).len(), 2);
        unsafe { hotty_host_free(h) };
    }

    #[test]
    fn zones_through_the_c_abi_and_the_old_entry_points_unchanged() {
        // Cells 16×34 device pixels: cell (7, 4)'s centre is (120, 153).
        let h = host_new();
        let host = unsafe { &mut (*h).host };
        unsafe { hotty_host_set_zones(h, true, true) };
        host.handle(&hotty::Message::new(
            [("a", "q"), ("v", "0.13")].into_iter().collect(),
            Vec::new(),
        ));
        host.set_scroll_modes(true, true);
        let areas = serde_json::json!({"areas": [
            {"id": "work", "c": 2, "r": 1, "w": 20, "h": 10, "gesture": true, "wheel": [8]}
        ]});
        host.handle(&hotty::Message::new(
            [("a", "zones")].into_iter().collect(),
            rmp_serde::to_vec_named(&areas).unwrap(),
        ));
        let mut sent: Vec<u8> = Vec::new();
        let sp = &mut sent as *mut Vec<u8>;
        let fx = HottyEffects {
            ctx: sp as *mut c_void,
            reply: Some(collect),
            place: None,
            remove: None,
            hide: None,
            clipboard: None,
            paste: None,
            edit: None,
            menu: None,
            cells: None,
        };
        let events = || {
            unsafe { hotty_host_events(h, &fx) };
            let mut out = Vec::new();
            let bytes = std::mem::take(unsafe { &mut *sp });
            hotty::host::Splitter::with_max(crate::MAX_COMMAND_BYTES).feed(&bytes, &mut |o| {
                if let hotty::host::Output::Command(c) = o
                    && c.get("a") == Some("ev")
                {
                    let body: serde_json::Value = rmp_serde::from_slice(&c.payload).unwrap();
                    out.push((
                        c.get("e").unwrap_or("").to_string(),
                        c.get("t").unwrap_or("").to_string(),
                        body,
                    ));
                }
            });
            out
        };
        // A Super notch over the cells: the zone's, by either entry point.
        let notch = HottyScroll {
            kind: HOTTY_POINTER_MOUSE,
            x: 120.0,
            y: 153.0,
            dy: 1.0,
            unit: HOTTY_SCROLL_LINES,
            mods: 8,
            ..HottyScroll::default()
        };
        assert!(unsafe { hotty_host_scroll(h, std::ptr::null(), &notch, &fx) });
        let ev = events();
        let wheel: Vec<_> = ev.iter().filter(|e| e.0 == "wheel").collect();
        assert_eq!(wheel.len(), 1, "{ev:?}");
        assert_eq!(
            (wheel[0].1.as_str(), &wheel[0].2["mods"]),
            ("work", &8.into())
        );
        // A pinch over the cells: none through hotty_host_pinch, as in
        // 0.13.0; a gesture zone's through hotty_host_pinch_cells.
        let p = HottyPinch {
            phase: 0,
            x: 120.0,
            y: 153.0,
            scale: 1.0,
            ..HottyPinch::default()
        };
        assert!(!unsafe { hotty_host_pinch(h, std::ptr::null(), &p, &fx) });
        assert!(unsafe { hotty_host_pinch_cells(h, std::ptr::null(), &p, std::ptr::null(), &fx) });
        let ev = events();
        assert!(
            ev.iter().any(|e| e.0 == "gesturestart" && e.1 == "work"),
            "{ev:?}"
        );
        // Focus lost: cut once.
        unsafe { hotty_host_cancel_cells_input(h, &fx) };
        let ev = events();
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(
            (ev[0].0.as_str(), &ev[0].2["cut"]),
            ("gestureend", &true.into())
        );
        // A direct touchpad scroll told cancelled: its swipe cut, here with
        // no swipe zone, nothing; the flags reach the host.
        let cells = HottyCellsInput {
            flags: HOTTY_CELLS_DIRECT | HOTTY_CELLS_SCROLLBACK,
            ..HottyCellsInput::default()
        };
        let pad = HottyScroll {
            kind: HOTTY_POINTER_TOUCHPAD,
            x: 120.0,
            y: 153.0,
            dy: 3.0,
            precise: true,
            phase: HOTTY_SCROLL_BEGIN,
            mods: 8,
            ..HottyScroll::default()
        };
        // Over the scrollback no zone takes it.
        assert!(!unsafe { hotty_host_scroll_cells(h, std::ptr::null(), &pad, &cells, &fx) });
        // Two fingers on a surface with no gesture element, its top left at
        // screen pixel (64, 68), told through hotty_host_input_cells: the
        // zone beneath's. Through hotty_host_input, none.
        host.handle(&hotty::Message::new(
            [("a", "doc"), ("s", "x"), ("q", "2")].into_iter().collect(),
            b"<style>body{margin:0}</style><p data-on=click style='margin:0;height:100vh'>p</p>"
                .to_vec(),
        ));
        host.handle(&hotty::Message::new(
            [
                ("a", "place"),
                ("s", "x"),
                ("c", "12"),
                ("r", "3"),
                ("q", "2"),
            ]
            .into_iter()
            .collect(),
            Vec::new(),
        ));
        host.render_dirty(&mut |_, _, _| {});
        events();
        let x = c"x";
        for told in [false, true] {
            let mut zoned = Vec::new();
            for (id, phase, lx) in [
                (1, HOTTY_PHASE_DOWN, 10.0),
                (2, HOTTY_PHASE_DOWN, 150.0),
                (2, HOTTY_PHASE_MOVE, 80.0),
                (2, HOTTY_PHASE_UP, 80.0),
                (1, HOTTY_PHASE_UP, 10.0),
            ] {
                let input = HottyInput {
                    kind: HOTTY_POINTER_TOUCH,
                    id,
                    phase,
                    x: lx,
                    y: 10.0,
                    pressure: -1.0,
                    ..HottyInput::default()
                };
                let cells = HottyCellsInput {
                    flags: HOTTY_CELLS_SCREEN,
                    sx: lx + 64.0,
                    sy: 78.0,
                };
                unsafe {
                    if told {
                        hotty_host_input_cells(
                            h,
                            x.as_ptr(),
                            &input,
                            &cells,
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            &fx,
                        );
                    } else {
                        hotty_host_input(
                            h,
                            x.as_ptr(),
                            &input,
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            &fx,
                        );
                    }
                }
                zoned.extend(events().into_iter().filter(|e| e.1 == "work").map(|e| e.0));
            }
            let want: &[&str] = if told {
                &["gesturestart", "gesture", "gestureend"]
            } else {
                &[]
            };
            assert_eq!(zoned, want, "told {told}");
        }
        unsafe { hotty_host_free(h) };
    }

    #[test]
    fn a_touchpads_pinch_and_a_scrolls_end_through_the_c_abi() {
        // Cells 16×34 device pixels, 2 per CSS pixel: #g is 10×2 cells.
        let h = host_new();
        let cmd = |pairs: &[(&str, &str)], payload: &str| {
            hotty::Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
        };
        let host = unsafe { &mut (*h).host };
        host.handle(&cmd(
            &[("a", "doc"), ("s", "x"), ("q", "2")],
            "<style>body{margin:0}b{position:absolute;display:block;left:0;top:0;\
             width:80px;height:34px}</style><b id=g data-on='gesture wheel'>g</b>",
        ));
        host.handle(&cmd(
            &[
                ("a", "place"),
                ("s", "x"),
                ("c", "20"),
                ("r", "4"),
                ("q", "2"),
            ],
            "",
        ));
        host.render_dirty(&mut |_, _, _| {});
        let mut sent: Vec<u8> = Vec::new();
        let sp = &mut sent as *mut Vec<u8>;
        let fx = HottyEffects {
            ctx: sp as *mut c_void,
            reply: Some(collect),
            place: None,
            remove: None,
            hide: None,
            clipboard: None,
            paste: None,
            edit: None,
            menu: None,
            cells: None,
        };
        let s = c"x";
        let events = |extra: bool| {
            if extra {
                unsafe { hotty_host_events(h, &fx) };
            }
            let mut out = Vec::new();
            let bytes = std::mem::take(unsafe { &mut *sp });
            hotty::host::Splitter::with_max(crate::MAX_COMMAND_BYTES).feed(&bytes, &mut |o| {
                if let hotty::host::Output::Command(c) = o {
                    let body: serde_json::Value = rmp_serde::from_slice(&c.payload).unwrap();
                    out.push((c.get("e").unwrap_or("").to_string(), body));
                }
            });
            out
        };
        let pinch = |phase: u32, scale: f64, angle: f64, dx: f32| {
            let p = HottyPinch {
                phase,
                x: 16.0,
                y: 17.0,
                scale,
                angle,
                dx,
                dy: 0.0,
                mods: 0,
            };
            unsafe { hotty_host_pinch(h, s.as_ptr(), &p, &fx) }
        };
        assert!(pinch(0, 1.0, 0.0, 0.0));
        let ev = events(false);
        assert_eq!(ev[0].0, "gesturestart");
        assert_eq!(
            (&ev[0].1["c"], &ev[0].1["pointer"]),
            (&1.into(), &"mouse".into())
        );
        // 48 device pixels across: the centre is 3 cells on.
        assert!(pinch(1, 0.5, 90.0, 48.0));
        let ev = events(true);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].0, "gesture");
        assert_eq!(
            (&ev[0].1["c"], &ev[0].1["scale"], &ev[0].1["rotation"]),
            (&4.into(), &0.5.into(), &90.0.into())
        );
        assert!(pinch(2, 0.5, 90.0, 0.0));
        assert_eq!(events(true)[0].0, "gestureend");
        // A touchpad's scroll: summed to the frame; its end ends the
        // gesture, and a cancel of a pinch never begun is nothing.
        let scroll = |phase: u32, dy: f64| {
            let w = HottyScroll {
                kind: HOTTY_POINTER_TOUCHPAD,
                x: 16.0,
                y: 17.0,
                dy,
                precise: true,
                phase,
                ..HottyScroll::default()
            };
            unsafe { hotty_host_scroll(h, s.as_ptr(), &w, &fx) }
        };
        assert!(scroll(HOTTY_SCROLL_BEGIN, 1.5));
        assert!(scroll(HOTTY_SCROLL_UPDATE, 1.5));
        assert!(!scroll(HOTTY_SCROLL_END, 0.0));
        let ev = events(true);
        assert_eq!(ev.len(), 1);
        assert_eq!(
            (&ev[0].0[..], &ev[0].1["dy"], &ev[0].1["precise"]),
            ("wheel", &3.0.into(), &true.into())
        );
        assert!(!pinch(3, 1.0, 0.0, 0.0));
        unsafe { hotty_host_free(h) };
    }

    #[test]
    fn a_refresh_rate_through_the_c_abi_sets_the_frame_interval() {
        let h = surfaces(&["a"]);
        let frame = || unsafe { &(*h).host }.frame_interval();
        assert_eq!(frame(), std::time::Duration::from_nanos(16_666_666));
        unsafe { hotty_host_set_refresh_rate(h, 120_000) };
        assert_eq!(frame(), std::time::Duration::from_nanos(8_333_333));
        unsafe { hotty_host_set_refresh_rate(h, 0) };
        assert_eq!(frame(), std::time::Duration::from_nanos(16_666_666));
        unsafe { hotty_host_free(h) };
    }

    fn deleted(h: *mut HottyHost) -> Vec<String> {
        let events = unsafe { &mut (*h).host }.take_events();
        events
            .into_iter()
            .filter_map(|e| match e {
                Effect::Delete { surface } => Some(surface),
                _ => None,
            })
            .collect()
    }

    /// Surface `a` panics while it is styled or painted, in the frame `b`
    /// and `c` changed in: they draw in that frame all the same, and after
    /// it, as does a new surface `d`; `a` alone is deleted, and the
    /// thread is left as it was, so another host on it draws too.
    fn a_fault_costs_its_surface(fault: crate::surface::Fault) {
        let h = surfaces(&["a", "b", "c"]);
        let other = surfaces(&["a", "z"]);
        unsafe { &mut (*h).host }
            .surfaces
            .get_mut("a")
            .unwrap()
            .fault = Some(fault);
        change(h, "a", "y");
        change(h, "b", "y");
        change(h, "c", "y");
        assert_eq!(render(h), ["b", "c"]);
        assert!(!unsafe { &*h }.dead);
        assert_eq!(names(h), ["b", "c"]);
        assert_eq!(deleted(h), ["a"]);
        assert!(!style::thread_state::get().is_layout());
        change(h, "b", "z");
        change(h, "c", "z");
        assert_eq!(render(h), ["b", "c"]);
        add(h, "d");
        assert_eq!(render(h), ["d"]);
        assert!(deleted(h).is_empty());
        // The other host, on the same thread, styles and paints.
        change(other, "a", "y");
        change(other, "z", "y");
        assert_eq!(render(other), ["a", "z"]);
        unsafe { hotty_host_free(h) };
        unsafe { hotty_host_free(other) };
    }

    #[test]
    fn a_panic_while_styling_costs_that_surface_alone() {
        a_fault_costs_its_surface(crate::surface::Fault::Style);
    }

    #[test]
    fn a_panic_while_painting_costs_that_surface_alone() {
        a_fault_costs_its_surface(crate::surface::Fault::Paint);
    }

    #[test]
    fn a_frames_moves_through_the_c_abi_are_one_round() {
        let h = host_new();
        let cmd = |pairs: &[(&str, &str)], payload: &str| {
            hotty::Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
        };
        let host = unsafe { &mut (*h).host };
        host.handle(&cmd(
            &[("a", "doc"), ("s", "x"), ("q", "2")],
            "<style>body{margin:0}#c{width:320px;height:68px}</style>\
             <div id=c data-on=\"drag path\" data-steps=\"320 0\"></div>",
        ));
        host.handle(&cmd(
            &[("a", "place"), ("s", "x"), ("c", "20"), ("r", "4")],
            "",
        ));
        host.render_dirty(&mut |_, _, _| {});
        let mut sent: Vec<u8> = Vec::new();
        let sp = &mut sent as *mut Vec<u8>;
        let fx = HottyEffects {
            ctx: sp as *mut c_void,
            reply: Some(collect),
            place: None,
            remove: None,
            hide: None,
            clipboard: None,
            paste: None,
            edit: None,
            menu: None,
            cells: None,
        };
        let s = c"x";
        let at = |phase: u32, x: f32, time: u32| HottyInput {
            kind: HOTTY_POINTER_MOUSE,
            phase,
            x,
            y: 20.0,
            time,
            pressure: -1.0,
            ..HottyInput::default()
        };
        let null = std::ptr::null_mut();
        let one = |i: HottyInput| unsafe {
            hotty_host_input(h, s.as_ptr(), &i, null, std::ptr::null_mut(), &fx)
        };
        one(at(HOTTY_PHASE_MOVE, 20.0, 1000));
        assert_eq!(one(at(HOTTY_PHASE_DOWN, 20.0, 1000)), 2);
        sent.clear();
        let frame: Vec<HottyInput> = (1..=8)
            .map(|i| at(HOTTY_PHASE_MOVE, 20.0 + 10.0 * i as f32, 1000 + i))
            .collect();
        let before = unsafe { &(*h).host }.pointer_rounds();
        let r = unsafe {
            hotty_host_input_moves(
                h,
                s.as_ptr(),
                frame.as_ptr(),
                frame.len(),
                null,
                std::ptr::null_mut(),
                &fx,
            )
        };
        assert_eq!(r, 2);
        assert_eq!(unsafe { &(*h).host }.pointer_rounds(), before + 1);
        let mut events = Vec::new();
        hotty::host::Splitter::with_max(crate::MAX_COMMAND_BYTES).feed(&sent, &mut |o| {
            if let hotty::host::Output::Command(c) = o {
                let body: serde_json::Value = rmp_serde::from_slice(&c.payload).unwrap();
                events.push((c.get("e").unwrap_or("").to_string(), body));
            }
        });
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].0, "drag");
        // Device pixels at scale 2: 100 CSS px at the last move.
        assert_eq!(events[0].1["x"], 50);
        let ms: Vec<i64> = events[0].1["pts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p[2].as_i64().unwrap())
            .collect();
        assert_eq!(ms, (1..=8).collect::<Vec<i64>>());
        unsafe { hotty_host_free(h) };
    }
}
