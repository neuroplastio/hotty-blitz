//! hotty-blitz: everything a hotty host needs between "a command arrived" and
//! "here are the pixels for this cell rectangle".
//!
//! Two hosts use it: the `hotty run` polyfill (through the Rust API)
//! and the Ghostty fork (PoC-2, through [`ffi`]). Neither knows anything about
//! HTML; both hand commands to a [`Host`] and draw the frames it produces.

mod anim;
mod away;
pub mod body;
pub mod delta;
mod edit;
mod feedback;
pub mod fetch;
pub mod ffi;
mod fingers;
pub mod fonts;
mod glide;
mod inlet;
pub mod input;
mod loops;
pub use loops::Handed;
mod menu;
mod motion;
pub mod net;
pub mod pace;
pub mod paint;
pub mod policy;
mod rec;
mod scroll;
pub mod style;
mod surface;
pub mod trace;
mod zones;

use away::Queued;
use body::Detail;
use hotty::Message;
use hotty::keys::{self, Platform};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

pub use input::{
    ButtonOutcome, CellsInput, CellsTouch, CellsTouchOutcome, Device, Event, InputOutcome, Key,
    KeyName, KeyOutcome, Mods, MouseReport, Phase, PinchInput, PinchPhase, PointerInput,
    PointerKind, Pointers, ScrollInput, ScrollPhase, ScrollUnit, Touch, TouchOutcome, TouchPhase,
    WheelOutcome,
};
pub use menu::{MENU, Shown};
pub use surface::{Damage, Frame, Look, Timings};

/// The hotty version this host speaks, the highest of the two it speaks
/// (SPEC §4, §15): the one a package's MAJOR.MINOR names (gov P-5 rule 6),
/// and the one a session is in until a query says otherwise. It is a string
/// literal on one line, which hottyterm's scripts/versions.sh reads; a test
/// holds it to the hotty crate's, which also lists the lower ones it speaks
/// ([`hotty::VERSIONS`]: 0.11, 0.12 and 0.13, HOST.md §5). A query that
/// lists none of them is answered with `EVERSION`.
pub const VERSION: &str = "0.13";

/// The most bytes one command's payload decodes to, after base64 and zlib
/// (SPEC §3.4): what the capabilities report as `limits.message` (§13). A
/// larger one is dropped.
pub const MAX_COMMAND_BYTES: usize = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub fn parse(s: &str) -> Option<Rgb> {
        // "#rrggbb" or X11 "rgb:rr/gg/bb" (1–4 hex digits per channel).
        if let Some(h) = s.strip_prefix('#') {
            if h.len() == 6 {
                let v = u32::from_str_radix(h, 16).ok()?;
                return Some(Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8));
            }
            return None;
        }
        let body = s.strip_prefix("rgb:")?;
        let mut parts = body.split('/');
        let mut chan = || -> Option<u8> {
            let p = parts.next()?;
            let v = u32::from_str_radix(p, 16).ok()?;
            let max = (1u32 << (4 * p.len() as u32)) - 1;
            Some(((v * 255 + max / 2) / max) as u8)
        };
        Some(Rgb(chan()?, chan()?, chan()?))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub fg: Rgb,
    pub bg: Rgb,
    pub palette: [Rgb; 16],
    pub dark: bool,
}

impl Default for Theme {
    fn default() -> Theme {
        // One Dark, which is also the maintainer's Ghostty theme.
        let p = [
            "#282c34", "#e06c75", "#98c379", "#e5c07b", "#61afef", "#c678dd", "#56b6c2", "#abb2bf",
            "#5c6370", "#e06c75", "#98c379", "#e5c07b", "#61afef", "#c678dd", "#56b6c2", "#ffffff",
        ];
        Theme {
            fg: Rgb(0xab, 0xb2, 0xbf),
            bg: Rgb(0x28, 0x2c, 0x34),
            palette: p.map(|c| Rgb::parse(c).unwrap()),
            dark: true,
        }
    }
}

/// The terminal's cell geometry, in device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub cell_w: u32,
    pub cell_h: u32,
    /// Device pixels per CSS pixel.
    pub scale: f32,
}

impl Default for Metrics {
    fn default() -> Metrics {
        Metrics {
            cell_w: 10,
            cell_h: 21,
            scale: 1.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub metrics: Metrics,
    pub theme: Theme,
    /// The terminal's font family; the host stylesheet makes it the default.
    pub font_family: String,
    /// Root font size in CSS px; derived from the cell height when `None`.
    pub font_size: Option<f32>,
    /// Size limit of the in-band resource store.
    pub resource_quota: usize,
    /// How long a surface's frame may take before its next renders go to a
    /// thread of their own, so that the others keep their frame rate; `None`
    /// renders every surface on the caller's thread, each frame delivered
    /// by the [`Host::render_dirty`] that drew it.
    pub away: Option<std::time::Duration>,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            metrics: Metrics::default(),
            theme: Theme::default(),
            font_family: String::new(),
            font_size: None,
            resource_quota: 64 << 20,
            away: None,
        }
    }
}

/// How the host reads keys (SPEC §10.2, §10.4–§10.6), as the terminal
/// embedding it sets them ([`Host::set_keys`]). The capabilities report
/// them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeySettings {
    /// What `Mod` stands for, and the edit shortcuts.
    pub platform: Platform,
    /// The terminal takes edit commands from a program in the cells (SPEC
    /// §10.6): the capabilities report `edit`, and the host reads `a=edit`
    /// ([`Effect::Edit`]).
    pub commands: bool,
    /// The terminal shows a program's menu ([`Effect::Menu`], `a=menu`,
    /// SPEC §10.7), which the capabilities then report as the feature
    /// `menu`.
    pub menus: bool,
}

/// What the host adapter must do after a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Bytes for the program's input: replies and events.
    Reply(Vec<u8>),
    /// Place `surface` at the current output position (the cursor): the
    /// surface is `cols`×`rows` cells, and the placement shows `window` of
    /// it (SPEC §5.2), over the window's cells, above or below overlapping
    /// placements by `z` (greater above; among equals, the one whose
    /// surface was `created` later above). Its pixels come from
    /// [`Host::render_dirty`] when the surface changed; an adapter that no
    /// longer has them asks again with [`Host::redeliver`].
    ///
    /// A `backdrop` (hotty 0.6, V6-06), which only a host that said it
    /// draws them is given ([`Host::set_backdrops`]), is drawn under the
    /// cells instead: a cell with the default background is transparent
    /// over it, and any other background, the text and the cursor cover it.
    /// Backdrops stack among themselves by `z` and `created`, under every
    /// other placement, and take no pointer: the host hands it to what is
    /// above them.
    Place {
        surface: String,
        cols: u16,
        rows: u16,
        window: Window,
        z: i16,
        created: u32,
        move_cursor: bool,
        backdrop: bool,
    },
    /// The cells surface `surface` was placed at the cursor (SPEC §5.6). It
    /// has no pixels of its own; the cursor moves as for any placement of
    /// its size, where `move_cursor`.
    Cells {
        surface: String,
        cols: u16,
        rows: u16,
        move_cursor: bool,
    },
    /// The surface is hidden (SPEC §5.4): remove its placement. Its document
    /// stays; an adapter that keeps the pixels can show it again without them.
    Hide { surface: String },
    /// The surface is gone; remove its placement.
    Delete { surface: String },
    /// Put the text on the clipboard: a text field's `copy` or `cut` (SPEC
    /// §10.2).
    Clipboard(String),
    /// A text field's `paste` (SPEC §10.2): read the clipboard, and give
    /// its text to [`Host::paste`]. Only where `set_paste` said the
    /// terminal reads it.
    Paste,
    /// `a=edit` (SPEC §10.6): the edit commands the program takes from now
    /// on the screen it is on, in place of what it took before; none, to
    /// take none. The terminal keeps them per screen, sends a key of one
    /// as [`Host::send_command`], and drops them on leaving the alternate
    /// screen and on a full reset.
    Edit(Vec<String>),
    /// Show the level of the program's menu that the keys typed reach, the
    /// surface [`MENU`], `cols`×`rows` cells, at the bottom right of the
    /// terminal's viewport, above everything (SPEC §10.7). Its pixels come
    /// from [`Host::render_dirty`]; [`Effect::Delete`] hides it.
    Menu {
        surface: String,
        cols: u16,
        rows: u16,
    },
}

/// What [`Host::copy_key`] makes of a key.
#[derive(Debug, PartialEq, Eq)]
pub enum CopyKey {
    /// No surface has a selection outside a text field: the key goes on.
    None,
    /// The selection's keymap binds the key to `copy`: put the text on the
    /// clipboard, and the key goes no further.
    Copy(String),
    /// It does not: the key goes on as if nothing were selected, and the
    /// terminal copies nothing with it.
    Other,
}

/// The part of a surface a placement shows, in cells from its top-left
/// corner (SPEC §5.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

pub struct Host {
    /// Motion is not turned off (motion.rs).
    motion: bool,
    /// The terminal draws native cells in a stage (motion/cells.rs).
    native_cells: bool,
    /// The screen's columns and rows, from a terminal that draws `parts`.
    screen: Option<(u16, u16)>,
    /// A synchronized update is open: what is painted now is not shown
    /// before the rest of it.
    updating: bool,
    /// The cells surfaces (`a=cells`), by name.
    cells: BTreeMap<String, motion::cells::Cells>,
    /// Where the terminal's cursor is, where it says.
    cursor: Option<(u16, u16)>,
    /// The program's last query was answered in 0.13: a session that asked
    /// nothing has none of what 0.13 added.
    asked_013: bool,
    config: Config,
    css: String,
    store: Arc<net::Store>,
    surfaces: BTreeMap<String, surface::Surface>,
    /// Render contexts the surfaces share (surface.rs).
    renderers: surface::Renderers,
    /// Surfaces created so far, for their order (SPEC §5.2).
    created: u32,
    /// A press with Alt held began the gesture under way: it and the rest
    /// of the gesture are the program's, not a surface's (SPEC §9.2).
    program_press: bool,
    /// The embedding terminal hands the pointer through where a surface
    /// does not take it (`takes_pointer`, SPEC §9.3), and says so in the
    /// capabilities.
    passthrough: bool,
    /// The embedding terminal hands over its platform's count of each press
    /// (`pointer_counted`), and the capabilities say `count` (SPEC §9).
    counts: bool,
    /// The embedding terminal draws backdrops under the cells
    /// ([`Host::set_backdrops`]), and the capabilities say `backdrop`
    /// (hotty 0.6, V6-06).
    backdrops: bool,
    /// The embedding terminal reads the clipboard for a field's `paste`
    /// ([`Effect::Paste`], `set_paste`).
    paste: bool,
    /// The user's `prefers-reduced-motion` (Host::set_reduced_motion).
    reduced_motion: bool,
    /// How long a frame of the terminal's display shows
    /// ([`Host::set_refresh_rate`]), which every surface paces its motion to.
    frame: std::time::Duration,
    /// The run of clicks the last click by the pointer was in: its surface,
    /// the element that reported it (its id, and a link's href), and the
    /// platform's count the run began at.
    click_run: Option<(String, String, Option<String>, u32)>,
    /// `fit` events renders found (SPEC §5.2), at most one per surface:
    /// the rows of the last frame drawn.
    fits: Vec<(String, u16)>,
    /// `view` events renders found (SPEC §9.5), at most one per surface:
    /// what the last frame drawn shows.
    views: Vec<(String, body::View)>,
    /// `caret` events held back to the next frame (SPEC §9), now sent.
    carets: Vec<Effect>,
    /// The wheel gesture under way (SPEC §5.3): where its first wheel sent
    /// it, which the rest of it follows.
    gesture: Option<Gesture>,
    /// A scroll that ends with a speed coasts on (SPEC §5.3): not where
    /// the platform sends momentum of its own after it (AppKit).
    coasts: bool,
    mouse_tracking: bool,
    button_hold: Option<ButtonHold>,
    middle_paste: bool,
    context_on_release: bool,
    /// The fingers down on surfaces (Host::input, SPEC §9.1).
    fingers: Vec<fingers::Finger>,
    /// The gesture of fingers or of a touchpad's pinch, pending or under
    /// way (SPEC §9.8).
    recogniser: Option<fingers::Recogniser>,
    /// The wheel an element took since the last frame (SPEC §9.9), and
    /// where the wheel gesture under way goes.
    wheel_sum: Option<fingers::WheelSum>,
    wheel_route: fingers::WheelRoute,
    /// The kind of pointer the program last heard of (SPEC §9: `pointer`):
    /// none before a query, `Some(None)` from a query to the next input.
    pointer_heard: Option<Option<&'static str>>,
    /// The pointer whose input a surface takes now (Surface::use_slot).
    slot: (u64, Option<u32>),
    /// The pointers of the device (SPEC §8: Host::set_pointers).
    pointers: Pointers,
    /// The touch on the cells under way (Host::cells_touch).
    cells_finger: Option<CellsFinger>,
    /// The touch areas of the main screen and the alternate screen
    /// (`a=touch`, SPEC §9.6), on the screen `menu.on_alt` says.
    areas: [Vec<hotty::TouchArea>; 2],
    /// The input over cells (`a=zones`, SPEC §9.13).
    zones: zones::Zones,
    frame_log: Option<FrameLog>,
    /// The surface whose document the host is working in (empty: none),
    /// so that a panic there costs that surface alone ([`Host::recover`]).
    working: String,
    /// The C ABI holds the host and catches its panics: a render goes on
    /// past a surface that panics, which [`Host::recover`] then deletes.
    /// A Rust caller gets the panic.
    pub(crate) contained: bool,
    /// What surfaces lost to a panic leave the embedder to do: delete
    /// their pictures. [`Host::take_events`] hands them over.
    lost: Vec<Effect>,
    /// How the host reads keys ([`Host::set_keys`]).
    keys: KeySettings,
    /// The capabilities a program last heard since the last reset, when it
    /// asked for them: it hears `caps` when they change (SPEC §4, §9).
    heard: Option<Heard>,
    /// The version the program's session is in (SPEC §4): what the last
    /// query was answered in, [`VERSION`] before one (HOST.md §5). A full
    /// reset or the end of the program's output ends it ([`Host::reset`]).
    version: &'static str,
    /// `caps` events that settings changed, for [`Host::take_events`].
    owed: Vec<Effect>,
    /// The events whose rounds the hold follows, of surfaces rendering
    /// away.
    went: Vec<feedback::Sent>,
    /// The surfaces a `move` went to since the last render, and the latest
    /// of those after it, which wait for the next (SPEC §9.4).
    moves_sent: BTreeSet<String>,
    moves_owed: BTreeMap<String, Event>,
    moves_at: Option<std::time::Instant>,
    /// How many pointer inputs reached a surface's document: hit-tested,
    /// hovered, made events. A frame's moves taken as one count once
    /// ([`Host::input_moves`]).
    pointer_rounds: u64,
    /// The program's menu (SPEC §10.7).
    menu: MenuState,
    /// Surfaces rendering on threads of their own (away.rs), out of
    /// `surfaces` until they are back.
    away: BTreeMap<String, away::Away>,
    /// The embedder accepts two independently positioned textures (v3).
    pane_layers: bool,
    /// The presenter accepts an ordered scene of source instances (v4).
    scene_layers: bool,
    /// It shows a scene no sooner than the cells it belongs to
    /// (`LayerContent::Views::needs`).
    scene_swaps: bool,
    /// The presenter says which of a stage's scenes is on the screen
    /// (`scene_shown`), and which of its cells are (`cells_shown`).
    tells_shown: bool,
    /// The terminal says when a stage's scene is shown, too
    /// (`Host::set_tells_shown_time`).
    tells_time: bool,
    /// How far ahead of its making the terminal last said a frame is shown
    /// (`frame_shown_in`); nothing for one that never said.
    lead: std::time::Duration,
    /// How often a stage was told to show live cells: a plan or `a=live`.
    cells_mark: u64,
    /// The surfaces that were still to be drawn when it became so many.
    /// They are in the terminal's own picture, as its cells are.
    cells_behind: Vec<(String, u64, std::time::Instant)>,
    /// The synchronized updates that ended and whose surfaces aren't all
    /// drawn (`update_owed`), oldest first: each with `cells_mark` as it
    /// became at its end, which their frames are measured against.
    updates: VecDeque<(u64, inlet::Update)>,
    /// The last update whose wait was stamped (`blitz.update.owed`).
    owed_traced: u64,
    /// By surface name, `cells_mark` of the newest picture of it that the
    /// embedder was given (`Surface::drawn` of it): a frame, or what the
    /// embedder composes instead. By name, so that it is there while the
    /// surface renders away; an update is measured against it
    /// (`update_owed`).
    given: HashMap<String, u64>,
    /// What the embedder's stream thread does between a render's two looks
    /// at the inlet, for the tests.
    #[cfg(test)]
    meanwhile: Option<Box<dyn FnOnce(&mut inlet::Inlet) + Send>>,
    /// The embedder plays loops itself (`set_hand_over`).
    hand_over: bool,
    /// The surfaces whose loops it plays now: a surface replaced under the
    /// same name has them taken off as the old one would.
    handed: BTreeSet<String>,
    /// What the program sends, decoded, and the deltas for surfaces
    /// rendering away (`inlet`).
    pub(crate) inlet: inlet::Shared,
    /// Frames rendered away and back, for the next render to deliver.
    ready: Vec<(String, Option<Damage>)>,
    /// Each surface's own render contexts, for its renders away.
    own_renderers: HashMap<String, surface::Renderers>,
    /// How long each surface's last render took.
    costs: HashMap<String, std::time::Duration>,
    /// The render threads of surfaces that rendered away.
    workers: HashMap<String, away::Worker>,
}

/// The capabilities that can change in a session, as a program last heard
/// them or as they are now (SPEC §4): what a `caps` event is the
/// difference of.
#[derive(Clone, Debug, PartialEq)]
struct Heard {
    cellcss: hotty::CellCss,
    scale: f64,
    scheme: &'static str,
    modifier: &'static str,
    features: Vec<&'static str>,
    net: policy::Policy,
    edit: Option<body::Edit>,
}

/// The program's menu: what `a=menu` sent on each screen, the level shown
/// with its surface, and what showing or hiding it leaves the embedder to
/// do.
#[derive(Default)]
struct MenuState {
    /// The menus of the main screen and the alternate screen (`a=menu`,
    /// SPEC §10.7), kept while the terminal shows menus.
    main: Option<hotty::MenuTree>,
    alt: Option<hotty::MenuTree>,
    /// The terminal is on the alternate screen.
    on_alt: bool,
    /// The keys of the level shown (`a=menu:show=1`).
    seq: Option<Vec<String>>,
    shown: Option<(menu::Level, surface::Surface)>,
    /// Something happened that may change them: Host::render_dirty looks.
    stale: bool,
    effects: Vec<Effect>,
}

impl MenuState {
    /// The menu of the screen the terminal is on.
    fn current(&self) -> Option<&hotty::MenuTree> {
        if self.on_alt { &self.alt } else { &self.main }.as_ref()
    }

    fn current_mut(&mut self) -> &mut Option<hotty::MenuTree> {
        if self.on_alt {
            &mut self.alt
        } else {
            &mut self.main
        }
    }
}

/// What a surface's render leaves the host to do: its events, and its
/// frame out through `out`.
#[allow(clippy::too_many_arguments)]
fn finish(
    owed: &mut Vec<Effect>,
    fits: &mut Vec<(String, u16)>,
    views: &mut Vec<(String, body::View)>,
    frame_log: &mut Option<FrameLog>,
    name: &str,
    s: &mut surface::Surface,
    damage: Option<Damage>,
    out: &mut dyn FnMut(&str, &Frame, &Damage),
) {
    owed.extend(
        s.focus_events
            .drain(..)
            .map(|e| Effect::Reply(e.encode(name))),
    );
    if let Some(rows) = s.fit_event.take() {
        match fits.iter_mut().find(|(n, _)| n == name) {
            Some(f) => f.1 = rows,
            None => fits.push((name.to_string(), rows)),
        }
    }
    if let Some(view) = s.view_event.take() {
        match views.iter_mut().find(|(n, _)| n == name) {
            Some(v) => v.1 = view,
            None => views.push((name.to_string(), view)),
        }
    }
    let Some(damage) = damage else {
        return;
    };
    deliver(frame_log, name, &s.frame, s.loop_why as u64, damage, out);
}

/// What a render owes the host besides its frame: focus events, `fit`
/// and `view`.
fn finish_events(
    owed: &mut Vec<Effect>,
    fits: &mut Vec<(String, u16)>,
    views: &mut Vec<(String, body::View)>,
    name: &str,
    s: &mut surface::Surface,
) {
    owed.extend(
        s.focus_events
            .drain(..)
            .map(|e| Effect::Reply(e.encode(name))),
    );
    if let Some(rows) = s.fit_event.take() {
        match fits.iter_mut().find(|(n, _)| n == name) {
            Some(f) => f.1 = rows,
            None => fits.push((name.to_string(), rows)),
        }
    }
    if let Some(view) = s.view_event.take() {
        match views.iter_mut().find(|(n, _)| n == name) {
            Some(v) => v.1 = view,
            None => views.push((name.to_string(), view)),
        }
    }
}

/// The embedder has a picture of surface `name` with all that changed it
/// before `Host::cells_mark` was `mark` (`Host::given`).
fn gave(given: &mut HashMap<String, u64>, name: &str, mark: u64) {
    match given.get_mut(name) {
        Some(g) => *g = (*g).max(mark),
        None if mark > 0 => {
            given.insert(name.to_string(), mark);
        }
        None => {}
    }
}

/// Hands a surface's frame to the embedder.
fn deliver(
    frame_log: &mut Option<FrameLog>,
    name: &str,
    frame: &Frame,
    loop_why: u64,
    damage: Damage,
    out: &mut dyn FnMut(&str, &Frame, &Damage),
) {
    let t = std::time::Instant::now();
    let t0 = trace::now();
    out(name, frame, &damage);
    if trace::on() {
        let (full, px) = match &damage {
            Damage::Full => (1, frame.width as u64 * frame.height as u64),
            Damage::Rects(rs) => (0, rs.iter().map(|r| r.w as u64 * r.h as u64).sum()),
        };
        trace::span(
            "blitz.deliver",
            t0,
            &[
                ("s", trace::Arg::S(name)),
                ("full", trace::Arg::U(full)),
                ("px", trace::Arg::U(px)),
                ("loop", trace::Arg::U(loop_why)),
            ],
        );
    }
    if let Some(log) = frame_log {
        use std::io::Write;
        let deliver = t.elapsed();
        let tm = frame.timings;
        let px: u64 = match &damage {
            Damage::Full => frame.width as u64 * frame.height as u64,
            Damage::Rects(rs) => rs.iter().map(|r| r.w as u64 * r.h as u64).sum(),
        };
        let handle = log.handle.as_micros() as u64;
        let total =
            handle + (tm.resolve_us + tm.diff_us + tm.paint_us) as u64 + deliver.as_micros() as u64;
        let _ = writeln!(
            log.file,
            "{name}\t{}\t{handle}\t{}\t{}\t{}\t{}\t{total}\t{px}",
            log.commands,
            tm.resolve_us,
            tm.diff_us,
            tm.paint_us,
            deliver.as_micros(),
        );
        log.commands = 0;
        log.handle = std::time::Duration::ZERO;
    }
}

/// Puts back what a panic in a surface's document left that the others
/// share. Blitz enters Stylo's LAYOUT state on the thread for a style pass
/// and leaves it at the end, which an unwind skips: a debug build then
/// asserts at the next pass, in whichever surface or host styles on the
/// thread. And one of the render contexts may be left mid-paint: new ones
/// are made as they are needed.
pub(crate) fn unwound(renderers: &mut surface::Renderers) {
    use ::style::thread_state::{self, ThreadState};
    if thread_state::get().is_layout() {
        thread_state::exit(ThreadState::LAYOUT);
    }
    *renderers = surface::Renderers::default();
}

/// Notes that the host now works in `surface`'s document ([`Host::recover`]).
fn enter(working: &mut String, surface: &str) {
    working.clear();
    working.push_str(surface);
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct PhysicalButton {
    number: u32,
    context_gesture: bool,
}

impl PhysicalButton {
    const PRIMARY: Self = Self {
        number: 0,
        context_gesture: false,
    };
}

/// The first press decides who owns the chord until every button is up.
struct ButtonHold {
    button: Option<PhysicalButton>,
    surface: String,
    taken: bool,
    other: BTreeSet<PhysicalButton>,
}

/// A touch on the cells under way (SPEC §9.6): where it began and where it
/// last was, with which keys held when it began, the pans the area it
/// began in leaves (none when no area applies), whose it is so far, and
/// whether it can still be a tap.
struct CellsFinger {
    /// The platform's id for the finger.
    id: u64,
    start: (f32, f32),
    at: (f32, f32),
    mods: Mods,
    pans: Option<(bool, bool)>,
    touch: CellsTouch,
    tap: bool,
    /// Its moves, in CSS pixels, for how fast a swipe lets go (§9.13).
    motion: feedback::Motion,
    /// A zone's (SPEC §9.13), `touch` then `Mouse` with no reports: a
    /// swipe, a gesture, or what is left of one that ended early.
    zoned: bool,
    /// The swipe zone it may swipe in and the gesture zone it may make a
    /// gesture in with another finger (SPEC §9.13).
    zone_swipe: Option<String>,
    zone_gesture: Option<String>,
}

/// How far a finger moves, in CSS pixels, before its touch is a pan or a
/// drag rather than a tap: GTK's drag threshold, and xterm-addon-hotty's.
pub const TAP_SLOP: f32 = 8.0;

/// Whether a touch that went past [`TAP_SLOP`] by (`dx`, `dy`) pans, where
/// `pans` are the pans allowed across and up and down: along the larger
/// delta, and a tie pans (SPEC §9.1, §9.6).
fn pans_along(dx: f32, dy: f32, pans: (bool, bool)) -> bool {
    if dx.abs() > dy.abs() {
        pans.0
    } else if dy.abs() > dx.abs() {
        pans.1
    } else {
        // A tie pans where either pan is allowed (SPEC §9.1).
        pans.0 || pans.1
    }
}

/// A wheel gesture: a wheel's notches, or a touchpad's scroll and its
/// momentum, as long as they come within [`GESTURE`] of each other; or a
/// finger's pan, until it ends.
struct Gesture {
    route_x: Option<(String, scroll::Route)>,
    route_y: Option<(String, scroll::Route)>,
    scrolled: BTreeSet<String>,
    at: std::time::Instant,
    /// A finger's pan under way: it ends when the platform says, not when
    /// the finger holds still.
    held: bool,
    /// A finger's pan's last steps, when and by how much (CSS px): the
    /// speed it lifts with, where the terminal tells none.
    recent: std::collections::VecDeque<(std::time::Instant, f64, f64)>,
}

impl Gesture {
    fn new(at: std::time::Instant) -> Gesture {
        Gesture {
            route_x: None,
            route_y: None,
            scrolled: BTreeSet::new(),
            at,
            held: false,
            recent: Default::default(),
        }
    }

    /// A pan's step by (`dx`, `dy`) at `now`.
    fn stepped(&mut self, now: std::time::Instant, dx: f64, dy: f64) {
        self.recent.push_back((now, dx, dy));
        while self
            .recent
            .front()
            .is_some_and(|(at, ..)| now.saturating_duration_since(*at) > LIFT_WINDOW)
        {
            self.recent.pop_front();
        }
    }

    /// The speed the pan has as it lifts at `now`, CSS px per ms: its
    /// steps over the last [`LIFT_WINDOW`], none from a finger that rested
    /// that long.
    fn lift_speed(&self, now: std::time::Instant) -> (f64, f64) {
        let mut steps = self
            .recent
            .iter()
            .filter(|(at, ..)| now.saturating_duration_since(*at) <= LIFT_WINDOW);
        let Some(&(first, ..)) = steps.next() else {
            return (0.0, 0.0);
        };
        // The first step's own travel came before the window it opens.
        let (dx, dy) = steps.fold((0.0, 0.0), |(x, y), (_, dx, dy)| (x + dx, y + dy));
        // At least a frame: the steps came over it.
        let ms = (now.saturating_duration_since(first).as_secs_f64() * 1000.0).max(8.0);
        (dx / ms, dy / ms)
    }

    /// When it ends if nothing more scrolls: never of itself while held.
    fn ends(&self) -> Option<std::time::Instant> {
        (!self.held).then(|| self.at + GESTURE)
    }

    fn live(&self, now: std::time::Instant) -> bool {
        self.ends().is_none_or(|end| now < end)
    }

    fn slot(&mut self, axis: scroll::Axis) -> &mut Option<(String, scroll::Route)> {
        match axis {
            scroll::Axis::X => &mut self.route_x,
            scroll::Axis::Y => &mut self.route_y,
        }
    }

    fn routes(&self) -> impl Iterator<Item = &(String, scroll::Route)> {
        self.route_x.iter().chain(self.route_y.iter())
    }

    fn on(&self, surface: &str) -> bool {
        self.scrolls(surface) || self.routes().any(|(name, _)| name == surface)
    }

    fn scrolls(&self, surface: &str) -> bool {
        self.scrolled.contains(surface)
    }
}

/// A wheel this soon after the one before belongs to the same gesture, as
/// xterm-addon-hotty has it.
const GESTURE: std::time::Duration = std::time::Duration::from_millis(150);

/// A finger's speed as it lifts is its travel over this long, and a finger
/// that rested this long before it lifts flings nothing: the window a
/// terminal measures a touchpad's over.
const LIFT_WINDOW: std::time::Duration = std::time::Duration::from_millis(100);

/// An update that is owed for this long is stamped with what it waits for
/// (`blitz.update.owed`): longer than a slow surface's paint, and before
/// a terminal stops waiting.
const OWED_TRACED: std::time::Duration = std::time::Duration::from_millis(150);

/// Whether a wheel gesture still scrolls the document of `surface` at
/// `now`: the gesture under way, a wheel's notches or a touchpad's scroll
/// and its momentum, went to it and has not come to rest. A `view` waits
/// for its rest (SPEC §9.5).
fn scrolling(gesture: &Option<Gesture>, surface: &str, now: std::time::Instant) -> bool {
    gesture
        .as_ref()
        .is_some_and(|g| g.scrolls(surface) && g.live(now))
}

/// When the `view` that `s`, named `surface`, owes (SPEC §9.5) can be found:
/// once the gesture that scrolled it comes to rest, `now` if none moves.
/// None while it owes none, or while a thumb is held: the release draws
/// the surface again.
fn view_rest(
    gesture: &Option<Gesture>,
    surface: &str,
    s: &surface::Surface,
    now: std::time::Instant,
) -> Option<std::time::Instant> {
    // A coast's rest draws the surface again.
    if !(s.placed && s.view_due) || s.scroll_held() || s.gliding() {
        return None;
    }
    // While the host's feedback moves it, the release or the coast's rest
    // draws it again; a wheel's has a known end.
    let after = match s.feedback_motion(now) {
        Some(None) => return None,
        Some(Some(end)) => end,
        None => now,
    };
    match gesture {
        Some(g) if g.scrolls(surface) => g.ends().map(|end| end.max(after)),
        _ => Some(after),
    }
}

/// When the wheel gesture that scrolled `s`, named `surface`, comes to rest
/// there, so that what it scrolled snaps (CSS Scroll Snap): once the gesture
/// under way ends, `now` if it has. None while it owes no rest.
fn wheel_rest_at(
    gesture: &Option<Gesture>,
    surface: &str,
    s: &surface::Surface,
    now: std::time::Instant,
) -> Option<std::time::Instant> {
    // What coasts on after its gesture snaps where the coast ends.
    if !s.wheel_owed() || s.gliding() {
        return None;
    }
    match gesture {
        Some(g) if g.scrolls(surface) => g.ends().map(|end| end.max(now)),
        _ => Some(now),
    }
}

/// `HOTTY_FRAME_LOG=<file>`: one tab-separated line per rendered surface,
/// timing the commands applied since the last frame and each render stage,
/// including the host's own handling of the pixels (`deliver`, the callback).
struct FrameLog {
    file: std::fs::File,
    commands: u32,
    handle: std::time::Duration,
}

impl FrameLog {
    const HEADER: &str = "surface\tcommands\thandle_us\tresolve_us\tdiff_us\tpaint_us\tdeliver_us\ttotal_us\tdamaged_px";

    fn open() -> Option<FrameLog> {
        use std::io::Write;
        let path = std::env::var_os("HOTTY_FRAME_LOG")?;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()?;
        writeln!(file, "{}", Self::HEADER).ok()?;
        Some(FrameLog {
            file,
            commands: 0,
            handle: std::time::Duration::ZERO,
        })
    }
}

impl Drop for Host {
    /// Fetches still under way outlive the host; its waker does not.
    fn drop(&mut self) {
        self.store.set_waker(None);
    }
}

impl Host {
    pub fn new(config: Config) -> Host {
        // Stylo ships `:has()` behind a pref that Blitz leaves off.
        stylo_static_prefs::set_pref!("layout.css.has-selector.enabled", true);
        let css = style::host_css(&config);
        fonts::warm();
        Host {
            motion: motion::enabled(),
            native_cells: false,
            screen: None,
            updating: false,
            cells: BTreeMap::new(),
            cursor: None,
            asked_013: false,
            store: net::Store::new(config.resource_quota),
            config,
            css,
            surfaces: BTreeMap::new(),
            away: BTreeMap::new(),
            pane_layers: false,
            scene_layers: false,
            scene_swaps: false,
            tells_shown: false,
            tells_time: false,
            lead: std::time::Duration::ZERO,
            cells_mark: 0,
            cells_behind: Vec::new(),
            updates: VecDeque::new(),
            owed_traced: 0,
            given: HashMap::new(),
            #[cfg(test)]
            meanwhile: None,
            hand_over: false,
            handed: BTreeSet::new(),
            inlet: inlet::Shared::new(MAX_COMMAND_BYTES),
            ready: Vec::new(),
            own_renderers: HashMap::new(),
            costs: HashMap::new(),
            workers: HashMap::new(),
            renderers: surface::Renderers::default(),
            created: 0,
            program_press: false,
            passthrough: false,
            counts: false,
            backdrops: false,
            paste: false,
            reduced_motion: false,
            frame: surface::DEFAULT_FRAME,
            click_run: None,
            fits: Vec::new(),
            views: Vec::new(),
            carets: Vec::new(),
            gesture: None,
            coasts: !cfg!(target_os = "macos"),
            mouse_tracking: false,
            button_hold: None,
            middle_paste: false,
            context_on_release: cfg!(target_os = "windows"),
            fingers: Vec::new(),
            recogniser: None,
            wheel_sum: None,
            wheel_route: fingers::WheelRoute::default(),
            pointer_heard: None,
            slot: (surface::MOUSE_SLOT, None),
            pointers: Pointers::default(),
            cells_finger: None,
            zones: Default::default(),
            areas: Default::default(),
            frame_log: FrameLog::open(),
            working: String::new(),
            contained: false,
            lost: Vec::new(),
            keys: KeySettings::default(),
            heard: None,
            version: VERSION,
            owed: Vec::new(),
            went: Vec::new(),
            moves_sent: BTreeSet::new(),
            moves_owed: BTreeMap::new(),
            moves_at: None,
            pointer_rounds: 0,
            menu: MenuState::default(),
        }
    }

    /// How the host reads keys, as the terminal embedding it sets them
    /// (SPEC §10.2, §10.4–§10.6). A program that asked for the capabilities
    /// hears the fields that changed as `caps` (SPEC §9): the effects.
    pub fn set_keys(&mut self, keys: KeySettings) -> Vec<Effect> {
        if keys == self.keys {
            return Vec::new();
        }
        self.keys = keys;
        for s in self.surfaces.values_mut() {
            s.settings = self.keys.clone();
        }
        self.menu.stale = true;
        if !self.keys.menus {
            self.menu.main = None;
            self.menu.alt = None;
            self.menu.seq = None;
        }
        self.caps_changed()
    }

    /// The capabilities that can change as they are now (SPEC §4).
    fn snapshot(&self) -> Heard {
        let features = [
            ("passthrough", self.passthrough),
            // Every host of this one sends `hover`; the embedder passes the
            // pointer's leaving (`PointerKind::Leave`).
            ("hover", true),
            ("count", self.counts),
            ("menu", self.keys.menus),
            ("backdrop", self.backdrops),
            // Local feedback (SPEC §9.11), which a session before 0.12
            // does not have.
            ("feedback", self.v012()),
            ("motion", self.has_motion()),
            ("cells", self.has_cells()),
            ("parts", self.has_parts()),
            // Input over cells (SPEC §9.13), only in a 0.13 session.
            ("zones", self.zones_offered()),
            ("padswipe", self.zones_offered() && self.zones.padswipe),
            // CSS `scroll-behavior`, and a wheel's notches by
            // `--hotty-wheel-behavior` (SPEC §5.3).
            ("smoothscroll", true),
        ];
        Heard {
            cellcss: cellcss(&self.config.metrics),
            scale: body::float(self.config.metrics.scale),
            scheme: if self.config.theme.dark {
                "dark"
            } else {
                "light"
            },
            modifier: self.keys.platform.modifier.name(),
            features: features.into_iter().filter(|f| f.1).map(|f| f.0).collect(),
            net: self.store.host_policy(),
            edit: edit_of(&self.keys),
        }
    }

    /// The `caps` event a program that asked for the capabilities is owed
    /// (SPEC §4, §9): the fields that differ from what it last heard, a
    /// field that became absent as its type's empty value. `cellcss` is
    /// owed whenever a cell's size in CSS pixels differs: a new font, or a
    /// zoom or another display whose device pixels round the cell to
    /// another size (SPEC §4). `scale` is only sent along with a change of
    /// another field. None when nothing is owed.
    fn caps_changed(&mut self) -> Vec<Effect> {
        let Some(old) = self.heard.clone() else {
            return Vec::new();
        };
        let now = self.snapshot();
        let mut c = hotty::Caps {
            cell_css: (old.cellcss != now.cellcss).then_some(now.cellcss),
            scheme: (old.scheme != now.scheme).then(|| now.scheme.to_string()),
            modifier: (old.modifier != now.modifier).then(|| now.modifier.to_string()),
            features: (old.features != now.features).then(|| strings(&now.features)),
            net: (old.net != now.net).then(|| now.net.to_map()),
            edit: (old.edit != now.edit)
                .then(|| now.edit.clone().unwrap_or_default().into_iter().collect()),
            ..hotty::Caps::default()
        };
        if c == hotty::Caps::default() {
            return Vec::new();
        }
        c.scale = (old.scale != now.scale).then_some(now.scale);
        // What the program heard now: the fields sent, and the rest as they were.
        let mut next = now;
        if c.cell_css.is_none() {
            next.cellcss = old.cellcss;
        }
        if c.scale.is_none() {
            next.scale = old.scale;
        }
        self.heard = Some(next);
        vec![Effect::Reply(terminal_event("caps", &Detail::Caps(c)))]
    }

    /// The edit command a press is (SPEC §10.6): the edit action whose
    /// shortcut either of its names is (`physical` and `other`, SPEC §10.4,
    /// each possibly empty), the physical one first.
    pub fn edit_command(&self, physical: &str, other: &str) -> Option<String> {
        self.keys.platform.edit_press(&press_names(physical, other))
    }

    /// Confirms that the terminal delivered a pressed key as a taken edit
    /// command (SPEC §10.6). A prefix starts here when the command replaces
    /// the key's terminal bytes. Call after the terminal's selection check.
    pub fn command_key_sent(&mut self, key: &str) {
        if let Some(surface) = self.focused_surface().map(str::to_string)
            && let Some(s) = self.surfaces.get_mut(&surface)
        {
            s.command_key_sent(key);
        }
    }

    /// The event `command` (SPEC §10.6) for the program in the cells: the
    /// command, its key (none from a menu), and a paste's text (none when
    /// the clipboard holds no text). Unpaced: [`Host::send_command`] is
    /// what a terminal sends.
    pub fn command_event(name: &str, key: Option<&str>, text: Option<&str>) -> Vec<u8> {
        terminal_event(
            "command",
            &Detail::Command {
                name: name.to_string(),
                key: key.map(str::to_string),
                text: text.map(str::to_string),
                times: 1,
            },
        )
    }

    /// [`Host::command_event`], paced (SPEC §9.10): what goes to the
    /// program now, as it is. `repeat` says the key is held and this is
    /// one of its repeats: while the screen's `a=edit` asked for `pace=1`
    /// and the terminal's stream has a round out, it is held, and merged
    /// with the repeats after it of the same name and key into one command
    /// with `times`. Any other command sends what is held first.
    pub fn send_command(
        &mut self,
        name: &str,
        key: Option<&str>,
        text: Option<&str>,
        repeat: bool,
    ) -> Vec<Effect> {
        let event = Host::command_event(name, key, text);
        self.inlet
            .lock()
            .pacer
            .pace_with(vec![Effect::Reply(event)], repeat)
    }

    /// A key that reaches the program in the cells, named as SPEC §10.4
    /// names it (a press has two names, each possibly empty), while it shows
    /// a level of its menu (SPEC §10.7): `escape`,
    /// and a key the level does not list, hide it. Keys that reach no group
    /// list none. The key still reaches the program.
    pub fn cells_key(&mut self, physical: &str, other: &str) {
        let names = press_names(physical, other);
        if !names.is_empty() {
            self.cells_names(&names);
        }
    }

    /// [`Host::cells_key`] for a press with several names: it is listed if
    /// the level lists either.
    fn cells_names(&mut self, names: &[String]) {
        if self.menu.seq.is_none() {
            return;
        }
        let p = &self.keys.platform;
        let read: Vec<String> = names.iter().filter_map(|n| keys::read_key(p, n)).collect();
        let listed = self.level().is_some_and(|level| {
            level
                .items
                .iter()
                .any(|i| keys::read_key(p, &i.key).is_some_and(|k| read.contains(&k)))
        });
        if read.iter().any(|n| n == "escape") || !listed {
            self.hide_level();
        }
    }

    /// The level shown hides (SPEC §10.7).
    pub fn hide_level(&mut self) {
        if self.menu.seq.take().is_some() {
            self.menu.stale = true;
        }
    }

    /// The level of the current screen's menu that the keys shown reach.
    fn level(&self) -> Option<menu::Level> {
        let seq = self.menu.seq.as_ref()?;
        menu::level(self.menu.current()?, seq, &self.keys.platform)
    }

    /// The items of the level shown (SPEC §10.7), keys and labels as the
    /// program sent them; none when no level shows. The test interface's
    /// (SPEC §16).
    #[doc(hidden)]
    pub fn menu_shown(&self) -> Option<Vec<Shown>> {
        self.level().map(|l| l.items)
    }

    /// The terminal's screen changed, or is told for the first time (SPEC
    /// §10.7): leaving the alternate screen drops its menu and its touch
    /// areas (§9.6), as the edit commands taken there are; any change hides
    /// the level shown.
    pub fn set_screen(&mut self, alt: bool) {
        if alt == self.menu.on_alt {
            return;
        }
        // What a zone holds ends with its screen (SPEC §9.13).
        let cut = self.cut_zones();
        self.owed.extend(cut);
        if self.menu.on_alt {
            self.menu.alt = None;
            self.areas[1].clear();
            self.zones.lists[1].clear();
            self.cells_unplaced();
        }
        self.end_gesture();
        self.inlet.lock().pacer.set_screen(alt);
        self.menu.on_alt = alt;
        self.menu.seq = None;
        self.menu.stale = true;
    }

    /// The terminal's alternate screen and mouse tracking modes (SPEC §5.3).
    pub fn set_scroll_modes(&mut self, alt_screen: bool, mouse_tracking: bool) {
        self.set_screen(alt_screen);
        if self.mouse_tracking != mouse_tracking {
            self.mouse_tracking = mouse_tracking;
            self.end_gesture();
            // The zones work only while the program reads the mouse.
            if !mouse_tracking {
                let cut = self.cut_zones();
                self.owed.extend(cut);
            }
        }
    }

    /// The event `command` (SPEC §10.6, §10.7) of a pick of the item named
    /// `name`: the first with that name, depth-first. None for an item that
    /// is not enabled, a name no item has, or no menu.
    pub fn menu_pick(&self, name: &str) -> Option<Vec<u8>> {
        if name.is_empty() {
            return None;
        }
        let item = menu::find(&self.menu.current()?.items, name)?;
        item.enabled.then(|| Host::command_event(name, None, None))
    }

    /// Sets the current screen's menu; the level shown refreshes with the
    /// keys it has (SPEC §10.7).
    fn set_menu(&mut self, menu: Option<hotty::MenuTree>) {
        *self.menu.current_mut() = menu;
        self.menu.stale = true;
    }

    /// Shows the level the keys typed reach, or hides it (SPEC §10.7).
    fn sync_menu(&mut self) {
        if !std::mem::take(&mut self.menu.stale) {
            return;
        }
        let want = if self.keys.menus { self.level() } else { None };
        if want.as_ref() != self.menu.shown.as_ref().map(|(l, _)| l) {
            self.sync_level(want);
        }
    }

    /// A document of the host's own, placed at once for a terminal that
    /// draws it as soon as it has its size.
    fn menu_surface(&self, html: &str) -> surface::Surface {
        surface::Surface::new(
            html,
            &self.config,
            &self.css,
            self.store.clone(),
            fonts::context(),
            (500, 100),
            0,
            self.media(),
            self.frame,
        )
    }

    fn sync_level(&mut self, want: Option<menu::Level>) {
        if let Some((_, old)) = self.menu.shown.take() {
            self.store.forget_document(old.doc_id());
            if want.is_none() {
                self.menu.effects.push(Effect::Delete {
                    surface: MENU.to_string(),
                });
            }
        }
        let Some(l) = want else {
            return;
        };
        // Laid out wide, then cut to the cells what it shows covers.
        let mut s = self.menu_surface(&menu::menu_html(&l, &self.keys.platform));
        let (w, h) = css_cell(&self.config.metrics);
        let (mw, mh) = s.element_size("m").unwrap_or_default();
        let cells = |px: f64, cell: f32| {
            ((px - 0.5) / f64::from(cell.max(1.0)))
                .ceil()
                .clamp(1.0, 500.0) as u16
        };
        let (cols, rows) = (cells(mw, w), cells(mh, h));
        s.set_size(cols, rows);
        s.placed = true;
        s.set_dirty();
        s.redeliver = true;
        self.menu.effects.push(Effect::Menu {
            surface: MENU.to_string(),
            cols,
            rows,
        });
        self.menu.shown = Some((l, s));
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// New cell size, theme or font: every surface restyles and re-renders at
    /// the new pixel size, with no help from the program (PoC-2's promise).
    /// A zoom or another display (SPEC §5.3) changes `scale` with the cells,
    /// so a cell keeps its size in CSS pixels, but for the rounding of its
    /// device pixels: only `--hotty-px` (§8) changes, and the program hears
    /// nothing unless that rounding moved the cell. A new font changes the
    /// cell in CSS pixels. Either way each placed surface is laid out again,
    /// and a program that asked for the capabilities hears `caps` with the
    /// new `cellcss` (SPEC §4, §9), as does one whose terminal's theme
    /// changed. The event goes out with [`Host::take_events`].
    pub fn set_config(&mut self, config: Config) {
        if config == self.config {
            return;
        }
        let css = style::host_css(&config);
        let own = self.menu.shown.as_mut().map(|(_, s)| s);
        for s in self.surfaces.values_mut().chain(own) {
            s.replace_host_css(&self.css, &css);
            s.set_dirty();
        }
        self.css = css;
        self.config = config;
        self.cells_resized();
        let owed = self.caps_changed();
        self.owed.extend(owed);
    }

    /// Whether the user asked the system the terminal runs on for less
    /// motion (SPEC §8): `prefers-reduced-motion` is `reduce` in every
    /// surface, those made later too, and `no-preference` otherwise, which
    /// it is until this is called. A change draws every surface again, as
    /// a new theme does.
    pub fn set_reduced_motion(&mut self, reduce: bool) {
        if reduce == self.reduced_motion {
            return;
        }
        self.reduced_motion = reduce;
        self.media_changed();
    }

    /// The pointers of the device the host draws on (SPEC §8, HOST.md
    /// §4.2), for the media features `pointer`, `any-pointer`, `hover` and
    /// `any-hover`: a mouse's until the host says. Every surface is drawn
    /// again when they change, a mouse plugged in or a tablet docked, as
    /// for a new theme, in every session. The program hears nothing of
    /// them: it hears the kind of the input as it comes (`pointer`, §9).
    pub fn set_pointers(&mut self, pointers: Pointers) {
        if pointers == self.pointers {
            return;
        }
        self.pointers = pointers;
        self.media_changed();
    }

    fn media(&self) -> surface::Media {
        surface::Media {
            reduced_motion: self.reduced_motion,
            pointers: self.pointers,
        }
    }

    fn media_changed(&mut self) {
        let media = self.media();
        let own = self.menu.shown.as_mut().map(|(_, s)| s);
        for s in self.surfaces.values_mut().chain(own) {
            s.set_media(media);
        }
    }

    /// The refresh rate of the display the terminal's window is on, in
    /// millihertz (GTK's `gdk_monitor_get_refresh_rate`; AppKit's
    /// 1000 / `minimumRefreshInterval`): CSS animations and transitions
    /// mid-flight, and scrollbars fading, ask for a frame at that rate
    /// ([`Host::next_frame`]), in every surface, those made later too. 0,
    /// for a rate the terminal cannot tell, is 60 Hz, as a new host starts;
    /// a rate is taken within 24–360 Hz. Call it again when the window
    /// moves to another display, or that display's mode changes.
    /// Whether anybody can see `surface` where it is placed: false once
    /// the terminal scrolls its placement out of view, or its window is
    /// hidden (minimised, covered, on another desktop). An unseen surface
    /// still takes commands and renders what they change, but what plays
    /// on it stops asking for frames ([`Host::next_frame`]); seen again,
    /// it asks at once, for a frame at the time it is then. New surfaces
    /// are seen. The terminal still shows the last frame where it is, as
    /// a browser does for a tab in the background.
    pub fn set_seen(&mut self, surface: &str, seen: bool) {
        if let Some(s) = self.surfaces.get_mut(surface) {
            s.unseen = !seen;
        }
    }

    /// The embedder plays a surface's infinite animations itself once
    /// they are seen whole (hottyterm's docs/compositor.md, stage 2a):
    /// [`Host::render_dirty_loops`] hands them over rather than drawing
    /// their frames. Off, as a host starts. Turned off, what it plays is
    /// taken off at the next render.
    pub fn set_hand_over(&mut self, on: bool) {
        self.hand_over = on;
        if !on {
            for name in &self.handed {
                if let Some(s) = self.surfaces.get_mut(name) {
                    s.not_only_animation();
                    s.set_dirty();
                }
            }
        }
    }

    pub fn set_refresh_rate(&mut self, millihertz: u32) {
        let frame = surface::interval_at(millihertz);
        if frame == self.frame {
            return;
        }
        self.frame = frame;
        self.inlet.lock().pacer.set_frame(frame);
        let own = self.menu.shown.as_mut().map(|(_, s)| s);
        for s in self.surfaces.values_mut().chain(own) {
            s.set_frame_interval(frame);
        }
    }

    /// How long a frame of the display shows, as
    /// [`Host::set_refresh_rate`] last set it.
    pub fn frame_interval(&self) -> std::time::Duration {
        self.frame
    }

    /// Paint every surface in full on the next render, for a terminal that
    /// lost the images it had (and for checking partial paints against it).
    pub fn repaint(&mut self) {
        for s in self.surfaces.values_mut() {
            s.repaint();
        }
    }

    pub fn surface_names(&self) -> impl Iterator<Item = &str> {
        self.surfaces.keys().map(String::as_str)
    }

    /// Placement of a surface, if it is placed: `(cols, rows)`.
    pub fn placement(&self, name: &str) -> Option<(u16, u16)> {
        self.surfaces
            .get(name)
            .filter(|s| s.placed)
            .map(|s| (s.cols, s.rows))
    }

    /// An element of `surface` as the program wrote it, for the shared
    /// conformance vectors (conformance/README.md).
    pub fn inspect(&self, surface: &str, id: &str) -> Option<serde_json::Value> {
        self.surfaces.get(surface)?.inspect(id)
    }

    /// Text field `id` of `surface`: its value and where its caret is, a
    /// count of characters (grapheme clusters). The test interface's
    /// (SPEC §16), for the `edit` vectors.
    #[doc(hidden)]
    pub fn text_field(&self, surface: &str, id: &str) -> Option<(String, usize)> {
        self.surfaces.get(surface)?.text_field(id)
    }

    /// Where text field `id` of `surface` has its selection's anchor, a
    /// count of characters: its caret when nothing is selected. The test
    /// interface's (SPEC §16).
    #[doc(hidden)]
    pub fn text_anchor(&self, surface: &str, id: &str) -> Option<usize> {
        self.surfaces.get(surface)?.text_anchor(id)
    }

    /// Sets text field `id` of `surface`: its value, and its selection's
    /// anchor and its caret, counts of characters (equal: nothing
    /// selected). The test interface's (SPEC §16).
    #[doc(hidden)]
    pub fn set_text_field(
        &mut self,
        surface: &str,
        id: &str,
        value: &str,
        anchor: usize,
        caret: usize,
    ) -> bool {
        enter(&mut self.working, surface);
        self.surfaces
            .get_mut(surface)
            .is_some_and(|s| s.set_text_field(id, value, anchor, caret))
    }

    /// Does an action of SPEC §10.2 in the focused text field of `surface`,
    /// as a key bound to it does; with `extend`, as the key with Shift
    /// does. The test interface's (SPEC §16).
    #[doc(hidden)]
    pub fn text_action(&mut self, surface: &str, action: &str, extend: bool) -> Vec<Effect> {
        enter(&mut self.working, surface);
        let Some(s) = self.surfaces.get_mut(surface) else {
            return Vec::new();
        };
        s.text_action(action, extend)
            .into_iter()
            .map(|e| Effect::Reply(e.encode(surface)))
            .collect()
    }

    /// The centre of element `id` of `surface`, in pixels from the
    /// surface's top left, for [`Host::pointer`]: the test interface's way
    /// to point at an element (SPEC §16). The layout is the last render's.
    pub fn element_centre(&self, surface: &str, id: &str) -> Option<(f32, f32)> {
        let scale = self.config.metrics.scale;
        let (x, y) = self.surfaces.get(surface)?.element_centre(id)?;
        Some((x * scale, y * scale))
    }

    /// Whether `surface` is placed: shown, and so able to take the pointer.
    pub fn is_placed(&self, surface: &str) -> bool {
        self.surfaces.get(surface).is_some_and(|s| s.placed)
    }

    /// The next render delivers `surface`'s whole frame, changed or not: for
    /// an adapter that must show it anew and no longer has its pixels.
    pub fn redeliver(&mut self, surface: &str) {
        let shown = match surface {
            MENU => self.menu.shown.as_mut().map(|(_, s)| s),
            _ => None,
        };
        if let Some(s) = shown {
            s.redeliver = true;
            s.set_dirty();
            return;
        }
        enter(&mut self.working, surface);
        if let Some(s) = self.surfaces.get_mut(surface).filter(|s| s.placed) {
            s.redeliver = true;
            s.set_dirty();
            // What the embedder played over the frame it lost goes with it,
            // and it may take them again.
            s.handed = false;
            s.declined = false;
            self.handed.remove(surface);
        }
    }

    /// The updates that ended since the last call (`Inlet::set_updating`)
    /// and changed a layout; one of content alone is not noted, and raises
    /// no mark of the cells (a stage's plan raises its own, `mark_cells`):
    /// a frame asked for from now on shows all of them, once the deltas
    /// that the inlet holds are applied. A render takes them before it
    /// takes those deltas (`drain_inlet`), not after: the stream thread
    /// may feed a delta and end its update between the two.
    fn take_updates(&mut self) {
        let closed = std::mem::take(&mut self.inlet.lock().closed);
        if closed.is_empty() {
            return;
        }
        self.cells_mark += 1;
        let mark = self.cells_mark;
        self.updates.extend(closed.into_iter().map(|u| (mark, u)));
        // An embedder that never asks (`update_owed`) leaves them here.
        let over = self.updates.len().saturating_sub(inlet::UPDATES_MAX);
        self.updates.drain(..over);
    }

    /// The oldest synchronized update with a number above `after` that
    /// ended and isn't all drawn: its number, and how long ago it ended.
    /// Only an update that changed a layout counts: one with a command
    /// that changed where or whether a surface shows (`Inlet::moved`).
    /// Its cells are drawn for the new layout, and all that it changed
    /// is one picture. An update that changed content alone is shown as
    /// it comes, the cells at once: text beside a surface a frame behind
    /// is hardly seen, and cells that wait for a slow surface are felt
    /// at every key.
    /// It is drawn when each surface that a command inside it named has
    /// given the embedder a picture of its state at the update's end, or
    /// a later one (`given`): a frame that came home from another thread
    /// and waits for the next render to go out is not given yet. From
    /// then on the surface is not waited for, whatever it does next: it
    /// may be away again for the next update, with that one's deltas
    /// waiting for it. Before, it is waited for as long as a picture is
    /// to come. Only a placed surface that is seen counts, and what made
    /// it dirty besides (an animation, a hover, an image that came) does
    /// not. A stage is not waited for: it keeps what it showed by itself
    /// (`render_motion`).
    ///
    /// The terminal holds its picture for it (SPEC §6.3): it shows no
    /// state from inside an update, so not the cells after it beside a
    /// surface as it was before it. `after` is the last update it stopped
    /// waiting for.
    pub fn update_owed(&mut self, after: u64) -> Option<(u64, std::time::Duration)> {
        self.take_updates();
        let inlet = self.inlet.lock();
        let (surfaces, away, ready) = (&self.surfaces, &self.away, &self.ready);
        let given = &self.given;
        // What surface `n` is still to give for an update of `mark`.
        let to_come = |n: &String, mark: u64| -> Option<&'static str> {
            if given.get(n).is_some_and(|g| *g >= mark) {
                return None;
            }
            match surfaces.get(n) {
                // Rendering away: its frame is still to come.
                None => away.contains_key(n).then_some("away"),
                Some(s) if !s.placed || s.unseen || s.motion.is_some() => None,
                Some(_) if inlet.holds(n) => Some("deltas held"),
                Some(_) if ready.iter().any(|(r, d)| r == n && d.is_some()) => Some("home"),
                Some(s) if s.dirty => Some("to draw"),
                Some(s) if s.pipe_pending() => Some("raster"),
                Some(s) if s.feedback_owed() => Some("scene"),
                Some(_) => None,
            }
        };
        self.updates.retain(|(mark, u)| {
            u.number > after && u.names.iter().any(|n| to_come(n, *mark).is_some())
        });
        // One that is waited for this long, once: for which surface, and
        // for what.
        if let Some((mark, u)) = self.updates.front()
            && trace::on()
            && u.number != self.owed_traced
            && u.at.elapsed() >= OWED_TRACED
        {
            self.owed_traced = u.number;
            for n in &u.names {
                if let Some(why) = to_come(n, *mark) {
                    trace::instant(
                        "blitz.update.owed",
                        &[
                            ("s", trace::Arg::S(n)),
                            ("why", trace::Arg::S(why)),
                            ("number", trace::Arg::U(u.number)),
                            ("mark", trace::Arg::U(*mark)),
                            ("given", trace::Arg::U(given.get(n).copied().unwrap_or(0))),
                        ],
                    );
                }
            }
        }
        drop(inlet);
        self.updates
            .front()
            .map(|(_, u)| (u.number, u.at.elapsed()))
    }

    /// Whether [`Host::render_dirty`] has something to render: a placed
    /// surface changed, an animated image on one is due to show its next
    /// frame, a CSS animation or transition on one is mid-flight, something
    /// a document fetched arrived, or a scroll came to rest that held a
    /// `view` back (SPEC §9.5).
    pub fn has_dirty(&self) -> bool {
        let now = std::time::Instant::now();
        // Lost surfaces' deletions go out with the next frame's events, and
        // so do the `caps` that settings changed, and the menu.
        self.motion_due(now).is_some_and(|t| t <= now)
            || !self.lost.is_empty()
            || !self.owed.is_empty()
            || self.moves_due().is_some_and(|t| t <= now)
            || self.inlet.lock().pacer.due_at().is_some_and(|t| t <= now)
            || self.owed_input()
            || self.inlet.lock().has_deltas()
            || !self.ready.is_empty()
            || self.away.values().any(|a| a.done())
            || self.menu.stale
            || self.menu.shown.as_ref().is_some_and(|(_, s)| s.dirty)
            || self.store.has_delivered()
            || self.surfaces.iter().any(|(name, s)| {
                s.placed
                    && (s.dirty
                        || s.pipe_done()
                        || s.feedback_done()
                        || !s.unseen && s.next_frame().is_some_and(|t| t <= now)
                        || view_rest(&self.gesture, name, s, now).is_some_and(|t| t <= now)
                        || wheel_rest_at(&self.gesture, name, s, now).is_some_and(|t| t <= now))
            })
    }

    /// When an animated image (GIF, APNG, WebP) on a placed surface is due
    /// to show its next frame, scrollbars that fade are drawn again, a CSS
    /// animation or transition on one is mid-flight, or a scroll that held
    /// a `view` back (SPEC §9.5) or that snaps (CSS Scroll Snap) comes to
    /// rest: render then. `None` while nothing plays, or nothing that plays
    /// is in a placement's window, no scrollbar fades and no `view` or snap
    /// waits. Each animated image has one deadline at a time, so a host
    /// needs one timer. Now, when something a document fetched has arrived,
    /// or `caps` is owed.
    pub fn next_frame(&self) -> Option<std::time::Instant> {
        let now = std::time::Instant::now();
        if self.store.has_delivered()
            || !self.owed.is_empty()
            || self.owed_input()
            || !self.ready.is_empty()
            || self.away.values().any(|a| a.done())
            || self
                .surfaces
                .values()
                .any(|s| s.placed && (s.pipe_done() || s.feedback_done()))
        {
            return Some(now);
        }
        self.surfaces
            .iter()
            .filter(|(_, s)| s.placed)
            .flat_map(|(name, s)| {
                let rest = view_rest(&self.gesture, name, s, now);
                let wheel = wheel_rest_at(&self.gesture, name, s, now);
                let plays = if s.unseen { None } else { s.next_frame() };
                plays.into_iter().chain(rest).chain(wheel)
            })
            .chain(self.motion_due(now))
            .chain(self.moves_due())
            .chain(self.inlet.lock().pacer.due_at())
            .min()
    }

    /// The host's half of the network policy (SPEC §7.2), in CSP's syntax:
    /// `img-src https://example.com; font-src https:`. A host run by a
    /// person starts with none, and its user grants it. The capabilities
    /// report it (`net`), and a program that asked for them hears a change
    /// as `caps` (SPEC §9), with [`Host::take_events`]. Fetching happens on
    /// threads of its own; set a waker ([`Host::set_waker`]) to hear when
    /// something arrives.
    pub fn set_network(&mut self, policy: &str) {
        self.store.set_host_policy(policy::Policy::parse(policy));
        let owed = self.caps_changed();
        self.owed.extend(owed);
    }

    /// Called on a fetching thread when something a document fetched
    /// arrives (or fails): render on the host's own thread then
    /// ([`Host::has_dirty`] is true).
    pub fn set_waker(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        self.store.set_waker(Some(Arc::new(wake)));
    }

    /// No waker: once this returns, the last one is not called again.
    pub fn clear_waker(&mut self) {
        self.store.set_waker(None);
    }

    /// How many times this session parsed a `cid:` stylesheet to share it
    /// between its documents: a test's view of that cache.
    #[doc(hidden)]
    pub fn sheets_parsed(&self) -> usize {
        self.store.sheets_parsed()
    }

    /// How many times this session handed a `cid:` or `data:` resource to
    /// a document that fetched it: a test's view of how often one is
    /// decoded.
    #[doc(hidden)]
    pub fn resources_handed_over(&self) -> usize {
        self.store.handed_over()
    }

    /// How many times a document, in any session of the process, took the
    /// author style data of another with the same sheets rather than
    /// building its own (Stylo's author cascade data cache): a test's view
    /// of that cache.
    #[doc(hidden)]
    pub fn author_data_reused() -> usize {
        ::style::stylist::author_cascade_data_hits()
    }

    /// The fetch limits ([`fetch::MAX_BYTES`], [`fetch::TIMEOUT`]), for
    /// tests that cannot wait for the real ones.
    #[doc(hidden)]
    pub fn set_fetch_limits(&mut self, max_bytes: usize, timeout: std::time::Duration) {
        self.store.set_limits(fetch::Limits { max_bytes, timeout });
    }

    /// Hands the surfaces whose documents fetched something what arrived:
    /// they draw again.
    fn take_network(&mut self) {
        let docs = self.store.take_delivered();
        if docs.is_empty() {
            return;
        }
        for (name, s) in self.surfaces.iter_mut() {
            if docs.contains(&s.doc_id()) {
                enter(&mut self.working, name);
                s.net_arrived();
            }
        }
    }

    /// Moves the animated images of placed surfaces to the frames they show
    /// at `now`, fades their scrollbars, blinks their carets, and asks for
    /// a frame of every surface whose CSS animations or transitions are
    /// mid-flight; the surfaces that changed are dirty.
    /// [`Host::render_dirty`] does it with the current time.
    pub fn animate(&mut self, now: std::time::Instant) {
        let rests: Vec<String> = self
            .surfaces
            .iter()
            .filter(|(_, s)| s.placed && !s.unseen && s.wheel_rests(now))
            .map(|(name, _)| name.clone())
            .collect();
        // A `wheel` still owed goes before its `wheelend`.
        for name in rests {
            let owed = self.wheel_before_rest(&name);
            self.owed.extend(owed);
        }
        for (name, s) in self.surfaces.iter_mut() {
            if s.placed && !s.unseen {
                enter(&mut self.working, name);
                s.advance(now);
                let mut events = s.reaim();
                events.extend(s.rest_wheels(now));
                self.owed
                    .extend(events.into_iter().map(|e| Effect::Reply(e.encode(name))));
            }
        }
    }

    /// Everything goes: full reset (RIS), or the program's session ended.
    /// The touch areas of both screens go too (SPEC §9.6), and so does the
    /// session's version: the next program asks again, and until it does the
    /// session is in [`VERSION`].
    pub fn reset(&mut self) -> Vec<Effect> {
        self.areas = Default::default();
        self.reset_zones();
        self.version = VERSION;
        self.asked_013 = false;
        self.inlet.lock().pacer.reset();
        self.mouse_tracking = false;
        self.button_hold = None;
        self.program_press = false;
        let effects = self.delete_all();
        self.store = self.store.next_session();
        self.gesture = None;
        self.fingers.clear();
        self.cells_finger = None;
        self.reset_input();
        effects
    }

    /// Every surface goes (`a=del`): what [`Host::reset`] drops, but the
    /// touch areas.
    fn delete_all(&mut self) -> Vec<Effect> {
        self.cells.clear();
        let names: Vec<String> = self.surfaces.keys().cloned().collect();
        let mut effects: Vec<Effect> = names
            .into_iter()
            .filter_map(|n| self.remove_surface(&n))
            .collect();
        // The program's menus go, and the capabilities it asked for: the
        // next program asks again (SPEC §10.7).
        self.menu.main = None;
        self.menu.alt = None;
        self.menu.seq = None;
        self.menu.stale = false;
        self.menu.effects.clear();
        self.owed.clear();
        self.heard = None;
        if let Some((_, s)) = self.menu.shown.take() {
            self.store.forget_document(s.doc_id());
            effects.push(Effect::Delete {
                surface: MENU.to_string(),
            });
        }
        effects
    }

    pub fn remove_surface(&mut self, name: &str) -> Option<Effect> {
        self.home(name);
        self.end_touch_on(name, false);
        self.own_renderers.remove(name);
        self.costs.remove(name);
        self.workers.remove(name);
        self.ready.retain(|(n, _)| n != name);
        self.given.remove(name);
        let s = self.surfaces.remove(name)?;
        self.inlet.lock().pacer.gone(name);
        self.moves_owed.remove(name);
        self.store.forget_document(s.doc_id());
        s.placed.then(|| Effect::Delete {
            surface: name.to_string(),
        })
    }

    /// The host is in no surface's document until a call enters one.
    pub(crate) fn leave(&mut self) {
        self.working.clear();
    }

    /// After a panic: the surface the host was working in goes, as if the
    /// program had deleted it, since its document may be broken; the
    /// others stay. A panic in no surface's document takes them all, as a
    /// full reset would. The program hears nothing (the protocol has no
    /// event for it); what it sends the lost surfaces gets ENOENT. Returns
    /// the surface lost, if it was one.
    pub(crate) fn recover(&mut self) -> Option<String> {
        let name = std::mem::take(&mut self.working);
        self.gesture = None;
        self.program_press = false;
        unwound(&mut self.renderers);
        if self.surfaces.contains_key(&name) {
            let deleted = self.remove_surface(&name);
            self.lost.extend(deleted);
            Some(name)
        } else {
            // The program goes on in the version it asked for.
            let (version, asked) = (self.version, self.asked_013);
            let all = self.reset();
            (self.version, self.asked_013) = (version, asked);
            self.inlet.lock().pacer.set_session(self.version);
            self.lost.extend(all);
            None
        }
    }

    /// Renders every placed surface whose document changed, calling `out`
    /// with its frame and what changed. A surface whose last frame took
    /// longer than the budget (away.rs) renders on a thread of its own, and
    /// a later call delivers its frame.
    pub fn render_dirty(&mut self, out: &mut dyn FnMut(&str, &Frame, &Damage)) {
        self.render_dirty_loops(out, &mut |_, _| false);
    }

    /// As [`Host::render_dirty`], and with [`Host::set_hand_over`] on, the
    /// surfaces' loops through `loops` (`hotty_loops_fn` in the C ABI
    /// says when): handed over once seen whole, and taken off (empty)
    /// before anything else of the surface is drawn, in the render whose
    /// frame shows it. `loops` says whether it took what it was handed;
    /// what it did not take is drawn here, and offered again once something
    /// else changes or the whole frame is delivered again.
    pub fn render_dirty_loops(
        &mut self,
        out: &mut dyn FnMut(&str, &Frame, &Damage),
        loops: &mut dyn FnMut(&str, &[Handed]) -> bool,
    ) {
        self.render_dirty_feedback(out, loops, None, &mut |_| {});
    }

    pub(crate) fn render_dirty_feedback(
        &mut self,
        out: &mut dyn FnMut(&str, &Frame, &Damage),
        loops: &mut dyn FnMut(&str, &[Handed]) -> bool,
        mut feedback: Option<&mut surface::feedback_layers::Presenter<'_>>,
        cells: &mut dyn FnMut(motion::cells::CellPose),
    ) {
        // The moves that waited for this frame go with its events.
        self.moves_sent.clear();
        self.moves_at = None;
        for (name, e) in std::mem::take(&mut self.moves_owed) {
            if self.surfaces.contains_key(&name) {
                let _via = input::via(self.surfaces[&name].moving.as_ref().map(|m| m.pointer));
                self.owed.push(Effect::Reply(e.encode(&name)));
                self.moves_sent.insert(name);
                self.moves_at = Some(std::time::Instant::now());
            }
        }
        // A surface that lost its placement lost what was played over it.
        for (name, s) in self.surfaces.iter_mut() {
            s.hand_over = self.hand_over;
            if s.handed && !s.placed {
                s.handed = false;
                self.handed.remove(name);
            }
        }
        self.handed
            .retain(|n| self.surfaces.get(n).is_some_and(|s| s.placed));
        // The updates first, then the deltas: every delta of an update
        // taken here is in the inlet by now, so the frames asked for
        // below have it. An update that ends between the two is taken
        // next time, with a later mark.
        self.take_updates();
        #[cfg(test)]
        if let Some(stream) = self.meanwhile.take() {
            stream(&mut self.inlet.lock());
        }
        // The stream may have begun an update since the embedder said that
        // none was open: its deltas so far are applied below, and what is
        // drawn from them may be half of it.
        let half = self.drain_inlet() && !self.updating;
        self.collect();
        let metrics = self.config.metrics;
        let mut ready = Vec::new();
        // In an open update only what has no frame of its placement yet is
        // drawn: the embedder makes the placement from it. The rest shows
        // whole, once the update is over (SPEC §6.3).
        let open = self.updating;
        let back = if open {
            Vec::new()
        } else {
            std::mem::take(&mut self.ready)
        };
        for (name, damage) in back {
            let Some(s) = self.surfaces.get_mut(&name) else {
                continue;
            };
            // Placed again, at another size, or with other cells since it
            // went: the frame is of the old placement, and a new one is
            // drawn whole. Delivered, the embedder would take its size for
            // the surface's.
            let size = (
                s.cols as u32 * metrics.cell_w,
                s.rows as u32 * metrics.cell_h,
            );
            if !s.placed || (s.frame.width, s.frame.height) != size {
                s.drawn = 0;
                if s.placed {
                    s.redeliver = true;
                    s.set_dirty();
                } else if damage.is_some() {
                    // Hidden since it went: the embedder keeps the image
                    // it had (SPEC §5.4) and shows it when the surface is
                    // placed again, so what this frame changed goes out
                    // whole with the frame of that placement.
                    s.redeliver = true;
                }
                continue;
            }
            // The frame goes after the renders below: a surface that goes
            // away again lends it, and styles its next frame meanwhile.
            finish_events(&mut self.owed, &mut self.fits, &mut self.views, &name, s);
            if let Some(d) = damage {
                ready.push((name, d, s.loop_why as u64));
            }
        }
        // Before a slow surface goes away again: one that always changes is
        // never seen drawn.
        if !open {
            self.catch_up();
        }
        self.take_network();
        self.animate(std::time::Instant::now());
        self.sync_menu();
        let dark = self.config.theme.dark;
        let now = std::time::Instant::now();
        let budget = self.config.away;
        // Under the C ABI, a panic in one surface's document costs that
        // surface, not the frames of the others after it (Host::recover).
        let mut lost = Vec::new();
        let mut send = Vec::new();
        // What a stage shows of a surface it holds is what this paint makes
        // of it, so stages are last, and what they moved away from is kept
        // first.
        let held = self.keep_motion();
        for (name, s) in self.surfaces.iter_mut() {
            if s.motion.is_some() || open && !s.unframed(&metrics) {
                continue;
            }
            let drawn = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // A new frame: a `caret` held back to one a frame (SPEC §9).
                if let Some(e) = s.new_frame() {
                    self.carets.push(Effect::Reply(e.encode(name)));
                }
                // A wheel gesture came to rest: what it scrolled snaps, before
                // the frame and its `view`.
                if wheel_rest_at(&self.gesture, name, s, now).is_some_and(|t| t <= now) {
                    enter(&mut self.working, name);
                    s.not_only_animation();
                    s.wheel_rest();
                }
                // A scroll came to rest: the `view` it held back (SPEC §9.5).
                if view_rest(&self.gesture, name, s, now).is_some_and(|t| t <= now) {
                    s.not_only_animation();
                    s.set_dirty();
                }
                if !((s.dirty || s.pipe_done() || s.feedback_done()) && s.placed) {
                    return;
                }
                // What it shows from here on has all that changed it so far.
                s.asked = self.cells_mark;
                // Loops the embedder plays come off first: the frame this
                // render delivers shows with that, so it draws here.
                let took_off = self.handed.remove(name);
                if took_off {
                    s.handed = false;
                    loops(name, &[]);
                }
                let moving = scrolling(&self.gesture, name, now) || s.gliding();
                if self.pane_layers
                    && !took_off
                    && let Some(present) = feedback.as_deref_mut()
                    && ((self.scene_layers
                        && s.present_camera(&mut self.renderers, moving, &mut |u| {
                            present(name, u)
                        }))
                        || s.present_panes(&mut self.renderers, moving, &mut |u| present(name, u)))
                {
                    ready.retain(|(n, _, _)| n != name);
                    finish_events(&mut self.owed, &mut self.fits, &mut self.views, name, s);
                    return;
                }
                s.drop_panes();
                if s.has_feedback_scene() {
                    if let Some(present) = feedback.as_deref_mut()
                        && s.present_feedback(&mut self.renderers, moving, half, &mut |u| {
                            present(name, u)
                        })
                    {
                        finish_events(&mut self.owed, &mut self.fits, &mut self.views, name, s);
                        return;
                    }
                    s.materialize_layer();
                }
                let offer_feedback = feedback.is_some() && s.can_offer_feedback();
                // A surface owed a whole frame, as a new placement is, draws
                // here: the embedder places it from this render's frame, and
                // one that came back later would find no placement.
                let owed = s.unframed(&metrics);
                if !owed
                    && !took_off
                    && !offer_feedback
                    && s.dirty
                    && !held.contains(name)
                    && budget.is_some_and(|b| self.costs.get(name).is_some_and(|c| *c >= b))
                {
                    send.push((name.clone(), moving));
                    return;
                }
                enter(&mut self.working, name);
                s.asked = self.cells_mark;
                s.set_parallel_style(false);
                s.set_piped(None);
                let t = std::time::Instant::now();
                let damage = s.render(&metrics, dark, moving, &mut self.renderers);
                let cost = t.elapsed();
                match self.costs.get_mut(name) {
                    Some(c) => *c = cost,
                    None => {
                        self.costs.insert(name.clone(), cost);
                    }
                }
                if offer_feedback
                    && damage.is_some()
                    && !s.offer
                    && let Some(present) = feedback.as_deref_mut()
                    && s.offer_feedback(&mut self.renderers, &mut |u| present(name, u))
                {
                    // This publication supersedes any previous flat frame
                    // returned by an away worker in the same render.
                    ready.retain(|(n, _, _)| n != name);
                    finish_events(&mut self.owed, &mut self.fits, &mut self.views, name, s);
                    return;
                }
                let full = matches!(damage, Some(Damage::Full));
                finish(
                    &mut self.owed,
                    &mut self.fits,
                    &mut self.views,
                    &mut self.frame_log,
                    name,
                    s,
                    damage,
                    out,
                );
                if full {
                    s.feedback_flat_published();
                }
                if std::mem::take(&mut s.offer) {
                    match s.handed_loops() {
                        Some(h) if loops(name, &h) => {
                            s.handed = true;
                            s.loop_why = surface::Why::Handed;
                            self.handed.insert(name.clone());
                        }
                        _ => s.declined = true,
                    }
                }
            }));
            match drawn {
                // The embedder has its picture, or has it when this
                // render returns: the frame it drew here, the one that
                // came home with this render and goes out below, or what
                // the embedder composes instead. A frame still with the
                // raster thread is not in `drawn` yet.
                Ok(()) => gave(&mut self.given, name, s.drawn),
                Err(_) if self.contained => {
                    // Before the next surface draws.
                    unwound(&mut self.renderers);
                    lost.push(name.clone());
                }
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        let mut lent = HashMap::new();
        for (name, moving) in send {
            let Some(mut s) = self.surfaces.remove(&name) else {
                continue;
            };
            s.asked = self.cells_mark;
            s.set_parallel_style(away::parallel_style());
            s.set_piped(away::piped().then(|| {
                let store = self.store.clone();
                std::sync::Arc::new(move || store.wake()) as std::sync::Arc<dyn Fn() + Send + Sync>
            }));
            if ready.iter().any(|(n, _, _)| *n == name) {
                let (tx, rx) = std::sync::mpsc::channel();
                lent.insert(name.clone(), (s.lend(rx), tx));
            }
            let focused = s.has_focus();
            let renderers = self.own_renderers.remove(&name).unwrap_or_default();
            let worker = self
                .workers
                .entry(name.clone())
                .or_insert_with(away::Worker::new);
            let a = away::Away::send(
                worker,
                s,
                renderers,
                metrics,
                dark,
                moving,
                focused,
                self.store.clone(),
            );
            self.inlet.lock().went(&name);
            self.away.insert(name, a);
        }
        for (name, damage, why) in ready {
            if let Some((frame, back)) = lent.remove(&name) {
                deliver(&mut self.frame_log, &name, &frame, why, damage, out);
                let _ = back.send(frame);
            } else if let Some(s) = self.surfaces.get(&name) {
                deliver(&mut self.frame_log, &name, &s.frame, why, damage, out);
            }
        }
        if !open {
            self.catch_up();
        }
        self.render_motion(out, cells, &mut feedback);
        for name in lost {
            eprintln!("hotty-blitz: surface {name} panicked and is deleted");
            self.working = name;
            self.recover();
        }
        if let Some((_, s)) = self.menu.shown.as_mut()
            && s.dirty
        {
            self.working.clear();
            if let Some(damage) = s.render(&metrics, dark, false, &mut self.renderers) {
                out(MENU, &s.frame, &damage);
            }
        }
        trace::flush();
    }

    /// Surface `name` back from rendering away, if it is away: waits for
    /// it. Its frame goes out with the next render, and the deltas that
    /// waited for it are applied.
    pub(crate) fn home(&mut self, name: &str) {
        let Some(mut a) = self.away.remove(name) else {
            return;
        };
        let t0 = trace::now();
        let queued = std::mem::take(&mut a.queued);
        let mut back = a.wait();
        let commands = self.inlet.lock().back(name);
        if let Some(b) = back.as_mut() {
            b.surface.reclaim();
        }
        trace::span("blitz.home", t0, &[("s", trace::Arg::S(name))]);
        let Some(b) = back else {
            self.lost.push(Effect::Delete {
                surface: name.to_string(),
            });
            return;
        };
        self.costs.insert(name.to_string(), b.cost);
        self.own_renderers.insert(name.to_string(), b.renderers);
        let mut surface = b.surface;
        (surface.v012, surface.v013) = (self.v012(), self.v013());
        // What changed while it was away (Host::set_pointers).
        surface.set_media(self.media());
        self.surfaces.insert(name.to_string(), surface);
        match b.damage {
            Ok(damage) => self.ready.push((name.to_string(), damage)),
            Err(_) => {
                eprintln!("hotty-blitz: surface {name} panicked and is deleted");
                self.working = name.to_string();
                self.recover();
                return;
            }
        }
        let fx = self.commands(commands);
        self.owed.extend(fx);
        let paced = self.inlet.lock().pacer.paced(name);
        for (i, q) in queued.iter().enumerate() {
            if !self.surfaces.contains_key(name) {
                break;
            }
            let effects = match q {
                Queued::Move(p, stamp, screen) => {
                    // A run of one pointer's moves is taken as one, as a
                    // frame's are (Host::input_moves): each one's point, its
                    // last's events.
                    let next = queued.get(i + 1);
                    if next.is_some_and(
                        |n| matches!(n, Queued::Move(next, ..) if fingers::same_pointer(p, next)),
                    ) {
                        self.trail_at(Some(name), p, *stamp);
                        continue;
                    }
                    let told = std::mem::replace(&mut self.zones.touch_screen, *screen);
                    let out = self.input_at(Some(name), p, *stamp);
                    self.zones.touch_screen = told;
                    out.effects
                }
                Queued::Wheel(step) => self.wheel_step(name, step),
            };
            if paced {
                // Paced now, in the order the moves came, and passed out as
                // they are: paced again, they would be counted twice.
                let fx = self.pace(effects);
                self.inlet.lock().pacer.pass(fx);
            } else {
                self.owed.extend(effects);
            }
        }
    }

    /// Every surface back from rendering away (see [`Host::home`]).
    pub(crate) fn home_all(&mut self) {
        while let Some(name) = self.away.keys().next().cloned() {
            self.home(&name);
        }
    }

    /// The surface that had the keyboard back, if it went away with it.
    pub(crate) fn home_focused(&mut self) {
        let names: Vec<String> = self
            .away
            .iter()
            .filter(|(_, a)| a.focused)
            .map(|(n, _)| n.clone())
            .collect();
        for name in names {
            self.home(&name);
        }
    }

    /// The surfaces whose renders away ended, back without waiting.
    fn collect(&mut self) {
        let names: Vec<String> = self
            .away
            .iter()
            .filter(|(_, a)| a.done())
            .map(|(n, _)| n.clone())
            .collect();
        for name in names {
            self.home(&name);
        }
    }

    /// Whether surface `name` is rendering away.
    pub(crate) fn is_away(&self, name: &str) -> bool {
        self.away.contains_key(name)
    }

    /// A move of the mouse, or of a finger dragging on the surface, over a
    /// surface rendering away: it waits there, the latest of each pointer
    /// only. False when it is not away, or for a finger the surface has
    /// no drag of (a pan's or a gesture's, which the terminal hears of at
    /// once).
    pub(crate) fn move_if_away(&mut self, name: &str, p: &PointerInput) -> bool {
        const MOVES_MAX: usize = 4096;
        if p.device == Device::Touch && !self.finger_drags(name, p.id) {
            return false;
        }
        let paced = self.inlet.lock().pacer.paced(name);
        let Some(a) = self.away.get_mut(name) else {
            return false;
        };
        if !paced {
            a.queued.retain(|q| match q {
                Queued::Move(q, ..) => {
                    (q.device == Device::Touch) != (p.device == Device::Touch) || q.id != p.id
                }
                Queued::Wheel(_) => true,
            });
        } else if a.queued.len() >= MOVES_MAX
            && let Some(last) = a.queued.iter().rposition(|q| matches!(q, Queued::Move(..)))
        {
            a.queued.remove(last);
        }
        a.queued.push(Queued::Move(
            *p,
            input::Stamp::of(p),
            self.zones.touch_screen,
        ));
        true
    }

    /// A whole command from the program: a delta to a surface rendering
    /// away waits for it there; a command that names no surface may touch
    /// any.
    pub(crate) fn command(&mut self, c: &Message) -> Vec<Effect> {
        if c.get("s").is_none() && c.action() != "q" {
            self.home_all();
        }
        if self.queue_if_away(c) {
            return Vec::new();
        }
        self.handle_answered(c)
    }

    /// Applies the deltas that the inlet holds; what they owe the program
    /// goes out with the frame's events. True if the stream is inside a
    /// synchronized update as they are taken.
    ///
    /// A command held after them waits for the embedder's stream thread
    /// (`hotty_host_osc`): a `place` handled here would be placed where
    /// the cursor is when the frame is drawn, not where the command came,
    /// and a `hide` would never reach the terminal's images.
    fn drain_inlet(&mut self) -> bool {
        let (held, open) = {
            let mut inlet = self.inlet.lock();
            (inlet.deltas(), inlet.open())
        };
        let fx = self.commands(held);
        self.owed.extend(fx);
        open
    }

    /// Commands from the program, in order. Deltas in a row for one
    /// surface that is home, which only set custom properties on elements
    /// it has and ask for no reply, apply as one: a property set again
    /// later in the row is set once, to its last value. No event or reply
    /// comes between them, so nothing tells the two apart. The rest are
    /// handled one by one.
    pub(crate) fn commands(&mut self, msgs: Vec<Message>) -> Vec<Effect> {
        let mut fx = Vec::new();
        let mut run: Option<(String, Vec<hotty::Op>)> = None;
        for m in msgs {
            match self.vars_only(&m) {
                Some((name, ops)) => match &mut run {
                    Some((on, all)) if *on == name => all.extend(ops),
                    _ => {
                        if let Some((on, all)) = run.replace((name, ops)) {
                            self.apply_vars(&on, all);
                        }
                    }
                },
                None => {
                    if let Some((on, all)) = run.take() {
                        self.apply_vars(&on, all);
                    }
                    fx.extend(self.command(&m));
                }
            }
        }
        if let Some((on, all)) = run {
            self.apply_vars(&on, all);
        }
        fx
    }

    /// `m`'s surface and ops, if it is a delta `commands` may join.
    fn vars_only(&self, m: &Message) -> Option<(String, Vec<hotty::Op>)> {
        // No reply but an error (SPEC §3.6): none comes, since every target
        // is found. `n` or `q=0` asks for one.
        let quiet = match m.get("q") {
            None => m.control.len() == 2,
            Some("1" | "2") => m.control.len() == 3,
            Some(_) => false,
        };
        if m.action() != "delta" || !quiet {
            return None;
        }
        let name = m.get("s")?;
        if self.away.contains_key(name) {
            return None;
        }
        let s = self.surfaces.get(name)?;
        let ops = hotty::host::delta_of(m).ok()?;
        ops.iter()
            .all(|o| o.op == "var" && s.has_id(&o.target))
            .then(|| (name.to_string(), ops))
    }

    /// Custom properties set on surface `name`, each once, to its last
    /// value. None can fail: every target was found (`vars_only`).
    fn apply_vars(&mut self, name: &str, ops: Vec<hotty::Op>) {
        let t0 = trace::now();
        let n = ops.len();
        let mut kept = vec![false; n];
        {
            let mut last = HashMap::with_capacity(n);
            for (i, o) in ops.iter().enumerate() {
                if let Some(was) = last.insert((o.target.as_str(), o.key.as_str()), i) {
                    kept[was] = false;
                }
                kept[i] = true;
            }
        }
        let keep: Vec<hotty::Op> = ops
            .into_iter()
            .zip(kept)
            .filter_map(|(o, k)| k.then_some(o))
            .collect();
        if let Some(s) = self.surfaces.get_mut(name) {
            let _ = s.apply(&keep, &self.config.metrics);
        }
        trace::span(
            "blitz.vars",
            t0,
            &[
                ("s", trace::Arg::S(name)),
                ("ops", trace::Arg::U(n as u64)),
                ("kept", trace::Arg::U(keep.len() as u64)),
            ],
        );
    }

    /// A command for a surface rendering away: a delta or a ready waits
    /// for it, and anything else waits until it is back. False when it is not away.
    pub(crate) fn queue_if_away(&mut self, cmd: &Message) -> bool {
        let Some(name) = cmd.get("s") else {
            return false;
        };
        if !self.away.contains_key(name) {
            return false;
        }
        if self.inlet.lock().queue(cmd) {
            return true;
        }
        let name = name.to_string();
        self.home(&name);
        false
    }

    /// The events rendering and the terminal's settings produced, for the
    /// program: `caps` (SPEC §4, §9) after the terminal's font, theme or
    /// other settings changed what its capabilities say, `fit` (SPEC §5.2),
    /// with the rows of the last frame drawn, `view` (§9.5), with what it
    /// shows, at most one each per surface, and a `caret` (§9) held back
    /// to this frame. Take them after [`Host::render_dirty`].
    /// `effects` paced (SPEC §9.10, pace.rs): every event counted, and
    /// what a paced surface holds kept until the program answers it. The
    /// embedder passes every effect through here once on the way to the
    /// program, and takes what the program's answers released with it.
    pub fn pace(&mut self, effects: Vec<Effect>) -> Vec<Effect> {
        self.inlet.lock().pacer.pace(effects)
    }

    /// What the program is to hear with the next [`Host::take_events`].
    pub(crate) fn owe(&mut self, effects: Vec<Effect>) {
        self.owed.extend(effects);
    }

    /// What paced surfaces and the terminal's stream hold, to write before
    /// anything the embedder writes to the program's input itself: a key's
    /// bytes, a paste, a mouse report (SPEC §9.10).
    pub fn flush_held(&mut self) -> Vec<Effect> {
        self.inlet.lock().pacer.flush_all()
    }

    /// The test interface's window of one round (SPEC §16): what a paced
    /// surface holds does not depend on the host's estimate.
    #[doc(hidden)]
    pub fn set_pace_window_one(&mut self, one: bool) {
        self.inlet.lock().pacer.set_window_one(one);
    }

    pub fn take_events(&mut self) -> Vec<Effect> {
        // What is owed to a surface painting away (its `wheel`, `fit` and
        // `view`) waits for the first frame after it is back: the frame
        // doesn't wait for the paint, and without its surface it would be
        // dropped.
        let input = self.take_input();
        let lost = std::mem::take(&mut self.lost);
        let owed = std::mem::take(&mut self.owed);
        let (fits, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.fits)
            .into_iter()
            .partition(|(name, _)| !self.away.contains_key(name));
        self.fits = later;
        let (views, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.views)
            .into_iter()
            .partition(|(name, _)| !self.away.contains_key(name));
        self.views = later;
        let fits = fits
            .into_iter()
            .filter(|(name, _)| {
                self.surfaces
                    .get(name)
                    .is_some_and(|s| s.placed && s.fit.is_some() && !s.is_detached())
            })
            .map(|(name, rows)| {
                let e = Event {
                    kind: "fit",
                    target: String::new(),
                    detail: Some(Detail::Fit { r: rows }),
                };
                Effect::Reply(e.encode(&name))
            });
        let views = views
            .into_iter()
            .filter(|(name, _)| {
                self.surfaces
                    .get(name)
                    .is_some_and(|s| s.placed && !s.is_detached())
            })
            .map(|(name, view)| {
                let e = Event {
                    kind: "view",
                    target: String::new(),
                    detail: Some(Detail::View(view)),
                };
                Effect::Reply(e.encode(&name))
            });
        let menu = std::mem::take(&mut self.menu.effects);
        let carets = std::mem::take(&mut self.carets);
        lost.into_iter()
            .chain(input)
            .chain(menu)
            .chain(owed)
            .chain(carets)
            .chain(fits)
            .chain(views)
            .collect()
    }

    pub fn frame(&self, name: &str) -> Option<&Frame> {
        self.surfaces.get(name).map(|s| &s.frame)
    }

    /// How many frames of surface `name` infinite animations drew from
    /// memory, with nothing resolved or painted: a test's view of it.
    #[doc(hidden)]
    pub fn loop_frames(&self, name: &str) -> u64 {
        self.surfaces.get(name).map_or(0, |s| s.loop_drawn)
    }

    /// The resolved value of the CSS `property` on the first element of
    /// surface `name` that `selector` matches, as getComputedStyle gives
    /// it, or on its `::selection` with `selection` (`color` and
    /// `background-color`). Empty when there is none. For tests of the
    /// host stylesheet (SPEC §8): the shared vectors check the wire, not
    /// styles.
    #[doc(hidden)]
    pub fn computed_style(
        &self,
        name: &str,
        selector: &str,
        property: &str,
        selection: bool,
    ) -> String {
        self.surfaces
            .get(name)
            .map(|s| s.computed_style(selector, property, selection))
            .unwrap_or_default()
    }

    /// The surface's text, one string per terminal row it covers (SPEC §11).
    pub fn text_rows(&self, name: &str) -> Vec<String> {
        let m = self.config.metrics;
        self.surfaces
            .get(name)
            .map(|s| s.text_rows(&m))
            .unwrap_or_default()
    }

    /// What a drag would name at the centre of surface cell (`c`, `r`)
    /// (SPEC §9.7). Uses only this surface, including a backdrop, without
    /// changing focus, hover or input state. Hidden surfaces answer empty.
    pub fn hit(&mut self, name: &str, c: i64, r: i64) -> Result<hotty::HitCell, hotty::Error> {
        enter(&mut self.working, name);
        let s = self.surfaces.get_mut(name).ok_or_else(|| hotty::Error {
            code: "ENOENT".into(),
            detail: format!("no surface {name}"),
            ..hotty::Error::default()
        })?;
        if s.is_detached() {
            return Err(hotty::Error {
                code: "EDETACHED".into(),
                detail: name.to_string(),
                ..hotty::Error::default()
            });
        }
        Ok(s.hit(c, r, &self.config.metrics))
    }

    pub fn handle(&mut self, cmd: &Message) -> Vec<Effect> {
        self.inlet.lock().pacer.answer(cmd);
        self.handle_answered(cmd)
    }

    /// [`Host::handle`] for a command whose `ack` the pacer already heard:
    /// the inlet that decoded it answered (pace.rs), so that an answer that
    /// comes while a paint has the host releases what it held at once.
    pub(crate) fn handle_answered(&mut self, cmd: &Message) -> Vec<Effect> {
        let start = self.frame_log.is_some().then(std::time::Instant::now);
        let t0 = trace::now();
        self.menu.stale = true;
        enter(&mut self.working, cmd.get("s").unwrap_or_default());
        self.keep_pictures(cmd);
        let effects = self.handle_command(cmd);
        // The animated images the command had documents load start now.
        let now = std::time::Instant::now();
        for (name, s) in self.surfaces.iter_mut() {
            enter(&mut self.working, name);
            s.adopt_animations(now);
        }
        if let (Some(start), Some(log)) = (start, &mut self.frame_log) {
            log.commands += 1;
            log.handle += start.elapsed();
        }
        trace::span(
            "blitz.handle",
            t0,
            &[
                ("a", trace::Arg::S(cmd.action())),
                ("s", trace::Arg::S(cmd.get("s").unwrap_or_default())),
            ],
        );
        trace::flush();
        effects
    }

    fn handle_command(&mut self, cmd: &Message) -> Vec<Effect> {
        let mut effects = Vec::new();
        let mut failed = None;
        self.follow_rounds();
        let result = self.dispatch(cmd, &mut effects, &mut failed);
        // What the command answers is applied: what the host showed for it
        // goes with the same frame (SPEC §9.11).
        if let Ok(Some(answer)) = hotty::host::answer_of(cmd)
            && let Some(name) = &answer.surface
            && let Some(s) = self.surfaces.get_mut(name.as_str())
        {
            s.answered(answer.ack);
        }
        // Without `q`, a command is answered only with an error, unless it
        // has `n` or is a query (SPEC §3.5, §3.6).
        let quiet = hotty::host::quiet_of(cmd);
        match result {
            Ok((extra, body)) => {
                if quiet == hotty::Quiet::ReplyAlways && cmd.action() != "ev" {
                    let extra: Vec<(&str, &str)> = extra
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect();
                    let r = hotty::host::reply_ok(cmd, &extra, body.as_deref().unwrap_or_default());
                    effects.push(Effect::Reply(r.into_bytes()));
                }
            }
            Err((code, detail)) => {
                if quiet != hotty::Quiet::NoReply {
                    // A delta's error names the op that failed (SPEC §3.6).
                    let err = hotty::Error {
                        code: code.to_string(),
                        detail,
                        op: failed.and_then(|i| u32::try_from(i).ok()),
                        ..hotty::Error::default()
                    };
                    effects.push(Effect::Reply(
                        hotty::host::reply_err(cmd, &err).into_bytes(),
                    ));
                }
            }
        }
        effects
    }

    /// Tells each surface which of its events went, in which rounds.
    fn follow_rounds(&mut self) {
        self.went.extend(self.inlet.lock().pacer.take_sent());
        let (surfaces, away) = (&mut self.surfaces, &self.away);
        self.went.retain(|e| match surfaces.get_mut(&e.surface) {
            Some(s) => {
                s.event_went(e);
                false
            }
            None => away.contains_key(&e.surface),
        });
    }

    /// What the host shows on the element with id `id` of surface `name`
    /// (SPEC §9.11), for a test: see `Surface::look`.
    #[doc(hidden)]
    pub fn look(&mut self, name: &str, id: &str, properties: &[String]) -> Option<surface::Look> {
        self.home(name);
        enter(&mut self.working, name);
        self.surfaces.get_mut(name)?.look(id, properties)
    }

    /// Does what a command asks. `failed` is the index of the op of a delta
    /// that an error names (SPEC §6.1).
    fn dispatch(
        &mut self,
        cmd: &Message,
        effects: &mut Vec<Effect>,
        failed: &mut Option<usize>,
    ) -> Result<ReplyExtra, (&'static str, String)> {
        let surface_name = || -> Result<&str, (&'static str, String)> {
            let s = cmd
                .get("s")
                .ok_or(("EINVAL", "missing s=<surface>".to_string()))?;
            if s.is_empty()
                || s.len() > 64
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(("EINVAL", format!("bad surface name {s:?}")));
            }
            Ok(s)
        };
        // An `ack` that is no count refuses the whole command (SPEC §9.10).
        if let Err(e) = hotty::host::answer_of(cmd) {
            return Err(("EINVAL", e.detail));
        }
        // A stage whose last pose is made has landed: what the program
        // does to it before that pose's time has come is after its
        // `landed`, which goes out first, once. A new document takes the
        // stage with it.
        if matches!(
            cmd.action(),
            "doc" | "place" | "hide" | "del" | "detach" | "scrub"
        ) && let Some(name) = cmd.get("s")
            && let Some(stage) = self
                .surfaces
                .get_mut(name)
                .and_then(|s| s.motion.as_deref_mut())
        {
            effects.extend(stage.landing_first(name));
        }
        // Cells are no document: they are placed, hidden and deleted.
        if let Some(name) = cmd.get("s")
            && self.cells.contains_key(name)
            && !matches!(
                cmd.action(),
                "cells" | "doc" | "place" | "hide" | "del" | "ready"
            )
        {
            return Err(("EINVAL", format!("{name} is cells, not a document")));
        }
        match cmd.action() {
            "q" => {
                // `v` lists the versions the program speaks, comma-separated
                // (SPEC §4), and this host answers in the highest it shares
                // (`answer_in`), whatever the order, and speaks it to the
                // program from then on (HOST.md §5.1). Otherwise, a query
                // with no `v` too, EVERSION, its detail the versions this
                // host speaks, lowest first, as a query lists them.
                let Some(v) = hotty::host::answer_in(cmd) else {
                    return Err(("EVERSION", hotty::VERSIONS.join(",")));
                };
                self.version = v;
                self.asked_013 = v == "0.13";
                // A session without input over cells loses its zones.
                if !self.zones_offered() {
                    let cut = self.cut_zones();
                    self.owed.extend(cut);
                    self.zones.lists = Default::default();
                }
                if !self.has_motion() {
                    self.end_motion();
                }
                let mut pacer = self.inlet.lock();
                pacer.pacer.set_session(self.version);
                let paced: Vec<String> = self
                    .surfaces
                    .keys()
                    .filter(|name| !pacer.pacer.paced(name))
                    .cloned()
                    .collect();
                drop(pacer);
                for name in paced {
                    if let Some(s) = self.surfaces.get_mut(&name) {
                        s.set_paced(false);
                    }
                }
                // Each query starts the session's `pointer` again (SPEC §9).
                self.pointer_heard = Some(None);
                let (v012, v013) = (self.v012(), self.v013());
                for s in self.surfaces.values_mut() {
                    (s.v012, s.v013) = (v012, v013);
                }
                let now = self.snapshot();
                self.heard = Some(now.clone());
                let caps = hotty::Caps {
                    v: Some(v.to_string()),
                    cell_css: Some(now.cellcss),
                    scale: Some(now.scale),
                    scheme: Some(now.scheme.to_string()),
                    modifier: Some(now.modifier.to_string()),
                    // The optional features the host has; none: absent.
                    features: (!now.features.is_empty()).then(|| strings(&now.features)),
                    // The resource store's size, held within what a body
                    // carries however large, and the most one message
                    // decodes to (SPEC §13).
                    limits: Some(
                        [
                            (
                                "resources".to_string(),
                                i64::try_from(self.store.quota).unwrap_or(i64::MAX),
                            ),
                            ("message".to_string(), MAX_COMMAND_BYTES as i64),
                        ]
                        .into(),
                    ),
                    // The host's half of the network policy (SPEC §7.2):
                    // empty unless its user granted something.
                    net: Some(now.net.to_map()),
                    edit: now.edit.map(|e| e.into_iter().collect()),
                    host: Some("hotty-blitz".to_string()),
                    // The package's version. From 0.4.0, the first under gov
                    // P-5 rule 6, its MAJOR.MINOR is the hotty version the
                    // host speaks (VERSION), and its PATCH is raised with a
                    // change of its own a program may need to know of (SPEC
                    // §15). Before that it counted those changes alone: 0.0.2
                    // paints a box resized through a var delta (Blitz fork
                    // 0005); 0.0.3 takes `a=delta`, which was `a=patch`, and
                    // no longer the old name.
                    version: Some(env!("CARGO_PKG_VERSION").to_string()),
                };
                Ok((Vec::new(), Some(hotty::host::caps_body(&caps))))
            }
            "doc" => {
                let name = surface_name()?.to_string();
                let html = std::str::from_utf8(&cmd.payload)
                    .map_err(|_| ("EINVAL", "payload is not UTF-8".to_string()))?;
                let detached = cmd.get("d") == Some("1");
                let source = if self.has_motion() && cmd.get("source").is_some() {
                    Some(self.motion_source(cmd, &name)?)
                } else {
                    None
                };
                if self.cells.contains_key(&name) {
                    self.release_cells(&name);
                    self.cells.remove(&name);
                }
                // A gesture latched to the old document's boxes ends with it.
                if self.gesture.as_ref().is_some_and(|g| g.on(&name)) {
                    self.gesture = None;
                }
                // A gesture on the old document ends with it (SPEC §9.8).
                effects.extend(self.end_touch_on(&name, !detached));
                // The old document is dropped once the new one is built, so
                // that the sheets they share stay parsed (net.rs).
                let mut previous = self.surfaces.remove(&name);
                let at = previous.as_ref().and_then(|o| o.at);
                let (cols, rows, auto, placed, backdrop, presses, fit, hover, created, window) =
                    match previous.as_mut() {
                        Some(old) => {
                            self.store.forget_document(old.doc_id());
                            // A new document ends every drag under way, each
                            // finger's (SPEC §9.1), unless it detaches the
                            // surface (§5.5).
                            // And stops every coast (§9.11).
                            for e in old.cut_coasts().into_iter().chain(old.cancel_drags()) {
                                if !detached {
                                    effects.push(Effect::Reply(e.encode(&name)));
                                }
                            }
                            (
                                old.cols,
                                old.rows,
                                old.auto_rows,
                                old.placed,
                                old.backdrop,
                                old.presses,
                                old.fit,
                                old.hover.take(),
                                old.created,
                                old.window,
                            )
                        }
                        None => {
                            self.created += 1;
                            // Its count of events starts here (SPEC §9.10).
                            self.inlet.lock().pacer.created(&name);
                            (
                                80,
                                24,
                                false,
                                false,
                                false,
                                false,
                                None,
                                None,
                                self.created,
                                None,
                            )
                        }
                    };
                let mut s = surface::Surface::new(
                    html,
                    &self.config,
                    &self.css,
                    self.store.clone(),
                    fonts::context(),
                    (cols, rows),
                    // Like `d`, the document's: without it, it does not
                    // scroll (SPEC §5.1).
                    scroll::axes(cmd.get("scroll")),
                    self.media(),
                    self.frame,
                );
                // A replaced document keeps its placement: `r=auto` is
                // measured when placed, not on every change. A backdrop stays
                // one (hotty 0.6, V6-06): it is the placement's.
                if let Some((id, c, r)) = source {
                    s.source_for = Some(id);
                    s.set_size(c, r);
                }
                s.placed = placed;
                s.at = at;
                s.backdrop = backdrop;
                s.window = window;
                (s.v012, s.v013) = (self.v012(), self.v013());
                s.paced = self.inlet.lock().pacer.paced(&name);
                s.presses = presses;
                s.fit = fit;
                // `hover` goes on from what the program last heard (SPEC §9.4),
                // and so does `move`.
                s.hover = hover;
                s.moving = previous.as_mut().and_then(|o| o.moving.take());
                s.auto_rows = auto;
                if source.is_none() {
                    s.rows = rows;
                }
                s.created = created;
                s.settings = self.keys.clone();
                // `d=1`: detached from the start (SPEC §5.5). Without it, the
                // surface is the program's again, detached before or not.
                if detached {
                    s.detach();
                } else if let Some(old) = &mut previous {
                    s.keep_keyboard_after_doc(old);
                }
                self.surfaces.insert(name, s);
                drop(previous);
                Ok((Vec::new(), None))
            }
            "place" => {
                let name = surface_name()?.to_string();
                if self.cells.contains_key(&name) {
                    let (effect, c, r) = self.place_cells(cmd, &name)?;
                    effects.push(effect);
                    let size = vec![("c".into(), c.to_string()), ("r".into(), r.to_string())];
                    return Ok((size, None));
                }
                let plan = if self.has_motion() && cmd.get("motion") == Some("1") {
                    Some(self.motion_plan(cmd, &name)?)
                } else {
                    None
                };
                let s = self
                    .surfaces
                    .get_mut(&name)
                    .ok_or(("ENOENT", format!("no surface {name}")))?;
                if s.source_for.is_some() {
                    return Err(("EINVAL", "a motion source is not placed".into()));
                }
                let cols: u16 = cmd
                    .get("c")
                    .ok_or(("EINVAL", "place needs c=<cols>".to_string()))?
                    .parse()
                    .map_err(|_| ("EINVAL", "bad c".to_string()))?;
                if cols == 0 || cols > 1000 {
                    return Err(("EINVAL", "c out of range".into()));
                }
                let auto = cmd.get("r").is_none_or(|r| r == "auto");
                let rows: u16 = if auto {
                    s.content_rows(&self.config.metrics, cols)
                } else {
                    cmd.get("r")
                        .unwrap()
                        .parse()
                        .map_err(|_| ("EINVAL", "bad r".to_string()))?
                };
                if rows == 0 || rows > 1000 {
                    return Err(("EINVAL", "r out of range".into()));
                }
                let window = window(cmd, cols, rows)?;
                let z: i16 = match cmd.get("z") {
                    None => 0,
                    Some(v) => v
                        .parse()
                        .ok()
                        .filter(|z| (-1000..=1000).contains(z))
                        .ok_or(("EINVAL", "z is an integer from -1000 to 1000".to_string()))?,
                };
                // A backdrop (hotty 0.6, V6-06), where the terminal draws
                // them; elsewhere `b` is a key the host doesn't know, and
                // the surface is placed above the cells (SPEC §15). Like
                // `z`, the placement's: one without `b=1` is above them.
                let backdrop = self.backdrops && cmd.get("b") == Some("1");
                // A backdrop never has the keyboard: one that had it gives
                // it back to the terminal, as with a=blur.
                if backdrop && s.has_focus() {
                    for e in s.blur() {
                        effects.push(Effect::Reply(e.encode(&name)));
                    }
                }
                let (left, top) = self.cursor.unwrap_or_default();
                let area = [left, top, cols, rows];
                let mut arrives = false;
                match plan {
                    Some(plan) => {
                        let parts = plan.uses_parts();
                        let stage = s.motion.get_or_insert_default();
                        let moved = stage.install(plan, self.reduced_motion, area);
                        // One that moves or resizes the stage comes with
                        // cells as one that shows parts of them does: the
                        // terminal shows its scene at its place.
                        if parts || moved {
                            let mark = self.cells_mark + 1;
                            stage.arrive(mark, self.tells_shown);
                            arrives = true;
                        }
                    }
                    None => s.motion = None,
                }
                // A placement that says what the surface has already moves
                // nothing: a program may place all it shows with every
                // frame.
                let was = (s.placed, s.at, s.cols, s.rows, s.z, s.backdrop, s.window);
                let now = (true, self.cursor, cols, rows, z, backdrop, Some(window));
                if was != now {
                    self.inlet.lock().moved();
                }
                s.backdrop = backdrop;
                s.set_size(cols, rows);
                s.auto_rows = auto;
                s.placed = true;
                s.at = self.cursor;
                s.z = z;
                // A drag goes on across a new placement (SPEC §9.1).
                s.window = Some(window);
                // What the program hears belongs to the surface: `1` turns it
                // on, `0` off, and a placement without it, or with any other
                // value, leaves it as it was (SPEC §5.2).
                match cmd.get("p") {
                    Some("1") => s.presses = true,
                    Some("0") => s.presses = false,
                    _ => {}
                }
                // `fit` starts from the placement's own rows.
                match cmd.get("f") {
                    Some("1") => s.fit = Some(rows),
                    Some("0") => s.fit = None,
                    _ if s.fit.is_some() => s.fit = Some(rows),
                    _ => {}
                }
                // `hover` starts from out when it is turned on (SPEC §9.4).
                match cmd.get("v") {
                    Some("1") => {
                        s.hover.get_or_insert(surface::Hovered::Out);
                    }
                    Some("0") => s.hover = None,
                    _ => {}
                }
                // `pace` belongs to the surface too (SPEC §9.10).
                if let Some(on) = hotty::host::placement_of(cmd).ok().and_then(|p| p.pace) {
                    let mut inlet = self.inlet.lock();
                    inlet.pacer.set_paced(&name, on);
                    let paced = inlet.pacer.paced(&name);
                    drop(inlet);
                    s.set_paced(paced);
                }
                s.set_dirty();
                effects.push(Effect::Place {
                    surface: name,
                    cols,
                    rows,
                    window,
                    z,
                    created: s.created,
                    move_cursor: cmd.get("C") != Some("1"),
                    backdrop,
                });
                if arrives {
                    self.mark_cells();
                }
                Ok((
                    vec![
                        ("c".into(), cols.to_string()),
                        ("r".into(), rows.to_string()),
                    ],
                    None,
                ))
            }
            "hit" => {
                let name = surface_name()?;
                let cell = hotty::host::hit_of(cmd).map_err(|e| ("EINVAL", e.detail))?;
                let hit = self.hit(name, cell.c, cell.r).map_err(|e| {
                    let code = if e.code == "EDETACHED" {
                        "EDETACHED"
                    } else {
                        "ENOENT"
                    };
                    (code, e.detail)
                })?;
                Ok((Vec::new(), Some(hotty::host::hit_body(&hit))))
            }
            // Cells of the screen as a surface (SPEC §5.6), where the
            // terminal draws them in a stage.
            "cells" if self.has_cells() => {
                let name = surface_name()?.to_string();
                if !cmd.payload.is_empty() {
                    return Err(("EINVAL", "a=cells has no body".into()));
                }
                effects.extend(self.declare_cells(&name));
                Ok((Vec::new(), None))
            }
            "live" if self.has_parts() => {
                let name = surface_name()?.to_string();
                self.live_ready(cmd, &name)?;
                Ok((Vec::new(), None))
            }
            "scrub" if self.has_parts() => {
                let name = surface_name()?.to_string();
                self.scrub_route(cmd, &name)?;
                Ok((Vec::new(), None))
            }
            "delta" => {
                let name = surface_name()?.to_string();
                let s = self
                    .surfaces
                    .get_mut(&name)
                    .ok_or(("ENOENT", format!("no surface {name}")))?;
                // The whole delta is checked before any op applies (SPEC
                // §6.1).
                let ops = hotty::host::delta_of(cmd).map_err(|e| {
                    *failed = e.op.map(|i| i as usize);
                    ("EINVAL", e.detail)
                })?;
                if ops.iter().any(|op| op.op == "scroll")
                    && self.gesture.as_ref().is_some_and(|g| g.on(&name))
                {
                    self.gesture = None;
                }
                let result = s.apply(&ops, &self.config.metrics);
                effects.extend(
                    s.focus_events
                        .drain(..)
                        .map(|e| Effect::Reply(e.encode(&name))),
                );
                result.map_err(|(i, e)| {
                    *failed = Some(i);
                    (e.code, e.detail)
                })?;
                Ok((Vec::new(), None))
            }
            "res" => {
                let id = cmd
                    .get("id")
                    .ok_or(("EINVAL", "res needs id=<name>".to_string()))?;
                let mime = cmd.get("type").unwrap_or("application/octet-stream");
                let users = self
                    .store
                    .put(id, mime, cmd.payload.clone())
                    .map_err(|e| ("EQUOTA", e))?;
                for (href, users) in &users {
                    for s in self.surfaces.values_mut() {
                        if users.contains(&s.doc_id()) {
                            s.resource_changed(href);
                        }
                    }
                }
                Ok((Vec::new(), None))
            }
            "del" => {
                if let Some(id) = cmd.get("id") {
                    self.store.remove(id);
                    return Ok((Vec::new(), None));
                }
                match cmd.get("s") {
                    Some(name) if self.cells.contains_key(name) => {
                        self.release_cells(name);
                        self.cells.remove(name);
                    }
                    Some(name) => {
                        let name = name.to_string();
                        if !self.surfaces.contains_key(&name) {
                            return Err(("ENOENT", format!("no surface {name}")));
                        }
                        // It was placed, if the embedder hears of it.
                        let gone = self.remove_surface(&name);
                        if gone.is_some() {
                            self.inlet.lock().moved();
                        }
                        effects.extend(gone);
                    }
                    // The touch areas stay: they are cells of the screen
                    // (SPEC §9.6).
                    None => {
                        let gone = self.delete_all();
                        if !gone.is_empty() {
                            self.inlet.lock().moved();
                        }
                        effects.extend(gone);
                    }
                }
                Ok((Vec::new(), None))
            }
            "hide" => {
                let name = surface_name()?.to_string();
                if self.cells.contains_key(&name) {
                    self.release_cells(&name);
                    return Ok((Vec::new(), None));
                }
                let placed = self
                    .surfaces
                    .get(&name)
                    .ok_or(("ENOENT", format!("no surface {name}")))?
                    .placed;
                effects.extend(self.unplaced(&name));
                if placed {
                    self.inlet.lock().moved();
                    effects.push(Effect::Hide { surface: name });
                }
                Ok((Vec::new(), None))
            }
            "detach" => {
                let name = surface_name()?.to_string();
                let s = self
                    .surfaces
                    .get_mut(&name)
                    .ok_or(("ENOENT", format!("no surface {name}")))?;
                s.motion = None;
                s.detach();
                Ok((Vec::new(), None))
            }
            // An answer and nothing else (SPEC §9.10): its `ack`, which the
            // pacer heard, to a surface that is there or to the stream.
            "ready" => {
                if cmd.get("s").is_some() {
                    let name = surface_name()?;
                    if !self.surfaces.contains_key(name)
                        && !self.away.contains_key(name)
                        && !self.cells.contains_key(name)
                    {
                        return Err(("ENOENT", format!("no surface {name}")));
                    }
                }
                Ok((Vec::new(), None))
            }
            "focus" | "blur" => {
                let name = surface_name()?.to_string();
                let s = self
                    .surfaces
                    .get_mut(&name)
                    .ok_or(("ENOENT", format!("no surface {name}")))?;
                if cmd.action() == "focus" && s.is_detached() {
                    return Err(("EDETACHED", format!("surface {name} is detached")));
                }
                // A backdrop never has the keyboard (hotty 0.6, V6-06).
                if cmd.action() == "focus" && s.backdrop {
                    return Err(("EINVAL", format!("surface {name} is a backdrop")));
                }
                if cmd.action() == "focus" {
                    s.input_viewport(&self.config);
                    // The surface asks for a frame itself, where the focus
                    // or the keyboard changed.
                    for e in s.focus(cmd.get("t")).map_err(|e| ("ENOTARGET", e))? {
                        effects.push(Effect::Reply(e.encode(&name)));
                    }
                    // There is one keyboard: a surface that had it gives it
                    // back, as for a click on another surface (SPEC §10.1).
                    for (other_name, other) in self.surfaces.iter_mut() {
                        if *other_name != name && other.has_focus() {
                            for e in other.blur() {
                                effects.push(Effect::Reply(e.encode(other_name)));
                            }
                            other.set_dirty();
                        }
                    }
                } else {
                    for e in s.blur() {
                        effects.push(Effect::Reply(e.encode(&name)));
                    }
                    s.set_dirty();
                }
                Ok((Vec::new(), None))
            }
            // The program changes a control as the user would, unless the
            // user changed it since (SPEC §6.4). Nothing is heard of it.
            "field" => {
                let name = surface_name()?.to_string();
                let s = self
                    .surfaces
                    .get_mut(&name)
                    .ok_or(("ENOENT", format!("no surface {name}")))?;
                if s.is_detached() {
                    return Err(("EDETACHED", format!("surface {name} is detached")));
                }
                let t = cmd.get("t").unwrap_or_default();
                if !t.is_empty() && !s.has_element(t) {
                    return Err(("ENOTARGET", t.to_string()));
                }
                let change = hotty::host::field_of(cmd).map_err(|e| ("EINVAL", e.detail))?;
                s.field(t, &change, cmd)?;
                Ok((Vec::new(), None))
            }
            // The edit commands the program takes (SPEC §10.6), where the
            // terminal takes them: the names it knows, in §10.2's order.
            "edit" if self.keys.commands => {
                let take = hotty::host::edit_of(cmd);
                let names: Vec<String> = keys::EDIT_ACTIONS
                    .iter()
                    .filter(|a| take.names.iter().any(|t| t == **a))
                    .map(|a| a.to_string())
                    .collect();
                // Paced repeats belong to the screen, as `take` does
                // (SPEC §10.6).
                self.inlet.lock().pacer.set_edit(names.clone(), take.pace);
                effects.push(Effect::Edit(names));
                Ok((Vec::new(), None))
            }
            // A program's menu (SPEC §10.7): no body leaves it none. With
            // `show`, the level its keys reach shows, or hides.
            "menu" if self.keys.menus => {
                match cmd.get("show") {
                    None => {
                        let m = hotty::host::menu_of(cmd)
                            .map_err(|e| ("EINVAL", format!("bad menu: {}", e.detail)))?;
                        self.set_menu(m);
                    }
                    Some("1") => {
                        self.menu.seq = Some(
                            hotty::host::menu_show_of(cmd)
                                .map_err(|e| ("EINVAL", format!("bad seq: {}", e.detail)))?,
                        );
                    }
                    Some("0") => self.menu.seq = None,
                    Some(other) => return Err(("EINVAL", format!("show={other} is not 0 or 1"))),
                }
                self.menu.stale = true;
                Ok((Vec::new(), None))
            }
            // Cells of the screen the program is on where a finger drags
            // as the mouse (SPEC §9.6), in place of those it sent there
            // before; no body, or an empty list, leaves none. Taken
            // whether or not the terminal takes touch.
            "touch" => {
                let areas = hotty::host::touch_of(cmd)
                    .map_err(|e| ("EINVAL", format!("bad touch areas: {}", e.detail)))?;
                self.areas[usize::from(self.menu.on_alt)] = areas;
                Ok((Vec::new(), None))
            }
            // The rectangles of the screen where the program takes a
            // swipe, a gesture or a modified wheel (SPEC §9.13), in place of
            // the last; what they no longer ask for is cut.
            "zones" => {
                effects.extend(self.zones_command(cmd)?);
                Ok((Vec::new(), None))
            }
            "" => Err(("EINVAL", "missing a=<action>".into())),
            other => Err(("EINVAL", format!("unknown action a={other}"))),
        }
    }

    /// A pointer event at pixel position `(x, y)` inside `surface`. Returns
    /// events for the program; hover and pressed styles change locally.
    /// `Down` and `Up` are the primary button's, or a tap's: a click (SPEC
    /// §10.1). A host passes no other button.
    ///
    /// A press on an element with `drag` in its `data-on` starts a drag
    /// (SPEC §9.1), and the host then holds the pointer for `surface` until
    /// the release: every move goes here, wherever it is, with `(x, y)`
    /// counted from the surface's top left even outside it (negative, or
    /// past its size). A host that loses the pointer before the release
    /// sends `Leave`, which ends the drag. Mouse and pen only: a host passes
    /// a touch, a tap too, to [`Host::touch`].
    ///
    /// A press with Alt held is the program's (SPEC §9.2): it and the rest
    /// of its gesture, to the release, reach no surface. The host reports
    /// them to the program as it would over the cells; passing them here is
    /// harmless, and gives the keyboard back as such a press does.
    pub fn pointer(
        &mut self,
        surface: &str,
        kind: PointerKind,
        x: f32,
        y: f32,
        mods: Mods,
    ) -> Vec<Effect> {
        self.pointer_routed(surface, kind, x, y, mods, 0).effects
    }

    /// [`Host::pointer`], with the platform's count of a press and its
    /// release in a run of clicks (macOS's clickCount, GTK's n_press): the
    /// clicks a release makes carry their place in their run (SPEC §9),
    /// which starts again on another element or surface. 0 is a count the
    /// embedder does not know, and reports none.
    pub fn pointer_counted(
        &mut self,
        surface: &str,
        kind: PointerKind,
        x: f32,
        y: f32,
        mods: Mods,
        count: u32,
    ) -> Vec<Effect> {
        self.pointer_routed(surface, kind, x, y, mods, count)
            .effects
    }

    /// Routes primary pointer input and reports whether the surface took it.
    pub fn pointer_routed(
        &mut self,
        surface: &str,
        kind: PointerKind,
        x: f32,
        y: f32,
        mods: Mods,
        count: u32,
    ) -> ButtonOutcome {
        // A touchpad's pinch on an element holds the pointer (SPEC §9.8).
        if kind == PointerKind::Move && self.pinching() {
            return ButtonOutcome {
                taken: true,
                effects: Vec::new(),
            };
        }
        if matches!(kind, PointerKind::Down | PointerKind::Up) {
            return self.route_button(surface, 0, kind, x, y, mods, false, count);
        }
        if let Some(hold) = self.button_hold.as_ref() {
            let surface = hold.surface.clone();
            if kind == PointerKind::Leave {
                let taken = hold.taken;
                self.button_hold = None;
                self.program_press = false;
                let effects = self.pointer_with(&surface, kind, x, y, mods, true, count);
                return ButtonOutcome { taken, effects };
            }
            if hold.taken {
                let effects = match hold.button {
                    Some(PhysicalButton::PRIMARY) => {
                        self.pointer_with(&surface, kind, x, y, mods, true, count)
                    }
                    Some(_) => {
                        let at = self.button_point(x, y, mods);
                        self.surfaces
                            .get_mut(&surface)
                            .map(|s| {
                                s.button_move(&at)
                                    .into_iter()
                                    .map(|e| Effect::Reply(e.encode(&surface)))
                                    .collect()
                            })
                            .unwrap_or_default()
                    }
                    None => Vec::new(),
                };
                return ButtonOutcome {
                    taken: true,
                    effects,
                };
            }
            return ButtonOutcome::default();
        }
        ButtonOutcome {
            taken: false,
            effects: self.pointer_with(surface, kind, x, y, mods, true, count),
        }
    }

    /// [`Host::pointer`], reporting `hover` only when `hover` is true: a
    /// touch's drag hovers nothing (SPEC §9.4).
    #[allow(clippy::too_many_arguments)]
    fn pointer_with(
        &mut self,
        surface: &str,
        kind: PointerKind,
        x: f32,
        y: f32,
        mods: Mods,
        hover: bool,
        count: u32,
    ) -> Vec<Effect> {
        enter(&mut self.working, surface);
        // The pointer whose drag and button the surface keeps (a finger's,
        // or the mouse's).
        if let Some(s) = self.surfaces.get_mut(surface) {
            s.use_slot(self.slot.0, self.slot.1);
        }
        // A backdrop takes no pointer (hotty 0.6, V6-06): the terminal hands
        // it to what is above, and what reaches one here anyway does
        // nothing. A gesture held on the surface before it became a
        // backdrop ends as it would have, and the pointer's leaving still
        // ends what it hovered.
        if kind != PointerKind::Leave
            && self
                .surfaces
                .get(surface)
                .is_some_and(|s| s.backdrop && !s.held())
        {
            return Vec::new();
        }
        // A press begins a gesture, and decides whose it is: a release the
        // host lost does not leave the next one the program's.
        if kind == PointerKind::Down {
            self.program_press = mods.alt;
            // One selection across the host (SPEC §11): a press anywhere
            // else drops it, and a press with Alt is on the cells.
            let keep = (!mods.alt).then_some(surface);
            self.clear_selection(keep);
        }
        // A press, or the pointer leaving, ends a wheel gesture.
        if matches!(kind, PointerKind::Down | PointerKind::Leave) {
            self.gesture = None;
        }
        // A press stops what coasts where it is (SPEC §5.3), and what is
        // shown past an edge is back at once: what is under the pointer
        // is what the press hits.
        if kind == PointerKind::Down {
            self.settle_scrolls(Some(surface));
            for s in self.surfaces.values_mut() {
                s.drop_bands();
            }
        }
        if self.program_press {
            return self.program_pointer(surface, kind, mods);
        }
        let m = self.config.metrics;
        if !self.surfaces.contains_key(surface) {
            return Vec::new();
        }
        let s = self.surfaces.get_mut(surface).expect("checked above");
        // The cell of the surface the pointer is in, outside it too.
        let cell = (
            (x / m.cell_w.max(1) as f32).floor() as i32,
            (y / m.cell_h.max(1) as f32).floor() as i32,
        );
        self.pointer_rounds += 1;
        let (lead, mut events) = s.pointer_input(kind, x / m.scale, y / m.scale, cell, mods);
        // Where the pointer is now, for `hover` (SPEC §9.4): not while a
        // button is held, and at the release after everything it caused.
        let hovered = match kind {
            _ if !hover => None,
            PointerKind::Up
                if self
                    .button_hold
                    .as_ref()
                    .is_some_and(|h| !h.other.is_empty()) =>
            {
                None
            }
            PointerKind::Down => None,
            PointerKind::Move if s.held() => None,
            _ => s.hovered(cell, self.passthrough),
        };
        // Where the mouse or the pen is over an element with `move` (SPEC
        // §9.4): none while a button is down, and `out` at a press, before
        // its events, and at leaving.
        let (out_first, moves) = match kind {
            _ if !hover => (None, Vec::new()),
            PointerKind::Down => (s.move_out(), Vec::new()),
            PointerKind::Leave => (None, s.move_out().into_iter().collect()),
            PointerKind::Move if !s.held() => (None, s.moved(cell, mods, self.passthrough)),
            _ => (None, Vec::new()),
        };
        // `press` comes before everything the press causes, on this
        // surface or another (SPEC §9), then a drag's events (§9.1).
        // A press on a scrollbar's thumb is not the document's.
        let mut effects: Vec<Effect> = out_first
            .into_iter()
            .chain(match kind {
                PointerKind::Down if !s.on_scrollbar() => s.pressed(mods),
                _ => None,
            })
            .chain(lead)
            .map(|e| Effect::Reply(e.encode(surface)))
            .collect();
        if kind == PointerKind::Down {
            self.moves_owed.remove(surface);
        }
        if kind == PointerKind::Up {
            count_clicks(&mut self.click_run, surface, &mut events, count);
        }
        if kind == PointerKind::Down {
            // A press on this surface is outside every other one: any other
            // that has the keyboard gives it back (SPEC §10.1).
            for (name, other) in self.surfaces.iter_mut() {
                if name != surface && other.has_focus() {
                    effects.extend(
                        other
                            .blur()
                            .into_iter()
                            .map(|e| Effect::Reply(e.encode(name))),
                    );
                }
            }
        }
        effects.extend(
            events
                .into_iter()
                .chain(hovered)
                .map(|e| Effect::Reply(e.encode(surface))),
        );
        let moves = self.frame_moves(surface, moves);
        effects.extend(moves);
        effects
    }

    /// When the `move`s waiting for the next frame are due: a frame after
    /// the first of this one went.
    fn moves_due(&self) -> Option<std::time::Instant> {
        if self.moves_owed.is_empty() {
            return None;
        }
        Some(
            self.moves_at
                .map_or_else(std::time::Instant::now, |t| t + self.frame),
        )
    }

    /// `move`s to `surface`, at most one a frame (SPEC §9.4): one when
    /// none went since the last render, else the latest waits for the next
    /// render. An `out` goes at once, and the move waiting before it with
    /// nothing.
    fn frame_moves(&mut self, surface: &str, moves: Vec<Event>) -> Vec<Effect> {
        let mut effects = Vec::new();
        for e in moves {
            if matches!(e.detail, Some(Detail::MoveOut)) {
                self.moves_owed.remove(surface);
                effects.push(Effect::Reply(e.encode(surface)));
            } else if self.moves_sent.contains(surface) {
                self.moves_owed.insert(surface.to_string(), e);
            } else {
                self.moves_sent.insert(surface.to_string());
                self.moves_at.get_or_insert_with(std::time::Instant::now);
                effects.push(Effect::Reply(e.encode(surface)));
            }
        }
        effects
    }

    /// The modifier keys held changed to `mods`, with no pointer move (a key
    /// pressed or released): the pointer over an element with `move` sends
    /// a `move` with them (SPEC §9.4).
    pub fn modifiers(&mut self, mods: Mods) -> Vec<Effect> {
        let mut effects = Vec::new();
        let names: Vec<String> = self
            .surfaces
            .iter()
            .filter(|(_, s)| s.moving.is_some() && !s.held())
            .map(|(n, _)| n.clone())
            .collect();
        for name in names {
            let Some(s) = self.surfaces.get_mut(&name) else {
                continue;
            };
            let pointer = s.moving.as_ref().map(|m| m.pointer);
            let moves: Vec<Event> = s.move_mods(mods).into_iter().collect();
            let _via = input::via(pointer);
            effects.extend(self.frame_moves(&name, moves));
        }
        effects
    }

    /// A pointer event of a gesture that a press with Alt began (SPEC §9.2):
    /// the press is one on the cells, so the surface under it is no longer
    /// hovered and a surface with the keyboard gives it back; nothing else
    /// reaches a surface until the release.
    fn program_pointer(&mut self, surface: &str, kind: PointerKind, mods: Mods) -> Vec<Effect> {
        let mut effects = Vec::new();
        match kind {
            PointerKind::Down => {
                if let Some(s) = self.surfaces.get_mut(surface) {
                    let (lead, events) =
                        s.pointer_input(PointerKind::Leave, 0.0, 0.0, (0, 0), mods);
                    // The gesture hovers nothing: the window is left (§9.4).
                    let out = s
                        .hovered((0, 0), self.passthrough)
                        .into_iter()
                        .chain(s.move_out());
                    effects.extend(
                        lead.into_iter()
                            .chain(events)
                            .chain(out)
                            .map(|e| Effect::Reply(e.encode(surface))),
                    );
                }
                for (name, s) in self.surfaces.iter_mut() {
                    if s.has_focus() {
                        effects.extend(s.blur().into_iter().map(|e| Effect::Reply(e.encode(name))));
                    }
                }
            }
            PointerKind::Up => self.program_press = false,
            PointerKind::Move | PointerKind::Leave => {}
        }
        effects
    }

    /// [`Host::input`] for the one finger with id 0 on `surface`, the
    /// one its touch began on, at device pixel (`x`, `y`) of it.
    pub fn touch(
        &mut self,
        surface: &str,
        phase: TouchPhase,
        x: f32,
        y: f32,
        mods: Mods,
    ) -> TouchOutcome {
        let o = self.input(
            Some(surface),
            &PointerInput {
                device: Device::Touch,
                phase: match phase {
                    TouchPhase::Down => Phase::Down,
                    TouchPhase::Move => Phase::Move,
                    TouchPhase::Up => Phase::Up,
                    TouchPhase::Cancel => Phase::Cancel,
                    TouchPhase::LongPress => Phase::Hold,
                },
                x,
                y,
                mods,
                ..PointerInput::default()
            },
        );
        TouchOutcome {
            touch: o.touch,
            effects: o.effects,
        }
    }

    /// A finger on the cells, at device pixel (`x`, `y`) counted from the
    /// top left of the screen's cells, even outside them. `mods` as for a
    /// pointer event. A terminal passes every phase of a touch that begins
    /// on the cells here: one outside every surface, or where a surface
    /// lets the pointer through (SPEC §9.3). A touch that begins on a
    /// surface goes to [`Host::touch`] instead, whatever lies beneath.
    ///
    /// The program names areas of the screen where a finger drags as its
    /// mouse (`a=touch`, SPEC §9.6). An area applies to a touch that begins
    /// in it without Alt held, while `reports` (the program has the
    /// terminal report the mouse's buttons, in any mode) and `at_screen`
    /// (the terminal shows the screen, not its scrollback): both are read
    /// at `Down`. hotty-blitz decides as [`Host::touch`] does, past
    /// [`TAP_SLOP`] and along the larger delta, and says whose the touch
    /// is:
    /// - `Down`: [`CellsTouch::Undecided`] in an area that applies, and the
    ///   terminal then holds the touch's moves and its tap;
    ///   [`CellsTouch::Terminal`] otherwise, and the touch is the
    ///   terminal's as any touch is.
    /// - `Move`: `Undecided` until the finger has gone past the slop. Then
    ///   [`CellsTouch::Mouse`] if it went the way the area drags: the
    ///   primary button is pressed on the cell where the touch began, with
    ///   a move to the finger's cell if that is another, and every move
    ///   after is the button's, wherever the finger goes. Or `Terminal`, a
    ///   pan: the terminal scrolls with it from where it began.
    /// - `Up`: `Mouse` with the release where the finger lifted, after a
    ///   drag; `Mouse` with a press and a release there for a tap in an
    ///   area. `Terminal` otherwise.
    /// - `Cancel` (a second finger, or the platform cancelled the touch): a
    ///   drag releases the button on the cell the finger was last on; the
    ///   rest of the gesture is the terminal's.
    /// - `LongPress`: the terminal took the touch for one before it
    ///   dragged. It never drags, nor taps.
    ///
    /// The terminal makes each of [`CellsTouchOutcome::mouse`] as it
    /// reports the mouse's, in the program's mode and encoding, and
    /// selects nothing. It leaves out of a report a modifier with which it
    /// keeps a mouse press for itself, such as Shift where Shift and a
    /// press select. Where the touch landed, on a surface or on the cells,
    /// is as the platform says. The press is a click on the cells: a
    /// surface that has the keyboard gives it back (SPEC §10.1).
    pub fn cells_touch(
        &mut self,
        phase: TouchPhase,
        x: f32,
        y: f32,
        mods: Mods,
        reports: bool,
        at_screen: bool,
    ) -> CellsTouchOutcome {
        self.leave();
        // A tap is a click of its own (SPEC §9).
        self.click_run = None;
        // What a finger held past an edge springs back as it lifts.
        if matches!(phase, TouchPhase::Up | TouchPhase::Cancel) {
            self.release_bands();
        }
        let mut out = CellsTouchOutcome::default();
        match phase {
            TouchPhase::Down => {
                // A touch stops what coasts where it is (SPEC §5.3).
                self.settle_scrolls(None);
                self.hold_bands();
                // A touch that never lifted: the program's button is
                // released.
                if let Some(f) = self.cells_finger.take()
                    && f.touch == CellsTouch::Mouse
                    && !f.zoned
                {
                    out.mouse.push(self.report(PointerKind::Up, f.at, f.mods));
                }
                let area = if mods.alt || !reports || !at_screen {
                    None
                } else {
                    self.area_at(x, y)
                };
                // An area that drags one way leaves the other to pan.
                // A finger drags the way the area does, and pans the other.
                let pans = area.map(|a| {
                    use hotty::TouchDrag::{X, Xy, Y};
                    (!matches!(a.drag, X | Xy), !matches!(a.drag, Y | Xy))
                });
                // Outside an area, a swipe zone may take the touch past
                // the slop, and a gesture zone a second finger (§9.13).
                let zone_swipe = if area.is_none() && !mods.alt {
                    self.swipe_zone(x, y, mods, reports, at_screen)
                } else {
                    None
                };
                let zone_gesture = if area.is_none() && !mods.alt {
                    self.gesture_zone(x, y, reports, at_screen)
                } else {
                    None
                };
                out.touch = if pans.is_some() || zone_swipe.is_some() {
                    CellsTouch::Undecided
                } else {
                    CellsTouch::Terminal
                };
                self.cells_finger = Some(CellsFinger {
                    id: 0,
                    start: (x, y),
                    at: (x, y),
                    mods,
                    pans,
                    touch: out.touch,
                    tap: true,
                    motion: feedback::Motion::new(
                        input::stamp(),
                        (x / self.config.metrics.scale, y / self.config.metrics.scale),
                    ),
                    zoned: false,
                    zone_swipe,
                    zone_gesture,
                });
            }
            TouchPhase::Move => {
                let scale = self.config.metrics.scale.max(f32::EPSILON);
                let Some(f) = self.cells_finger.as_mut() else {
                    return out;
                };
                f.at = (x, y);
                f.motion.moved((x / scale, y / scale));
                let (dx, dy) = ((x - f.start.0) / scale, (y - f.start.1) / scale);
                if f.tap && dx.hypot(dy) >= TAP_SLOP {
                    f.tap = false;
                }
                match f.touch {
                    CellsTouch::Terminal => {}
                    CellsTouch::Mouse if f.zoned => {
                        out.touch = CellsTouch::Mouse;
                        let start = f.start;
                        self.swipe_moved(start, (x, y));
                    }
                    CellsTouch::Mouse => {
                        out.touch = CellsTouch::Mouse;
                        out.mouse.push(self.report(PointerKind::Move, (x, y), mods));
                    }
                    CellsTouch::Undecided if f.tap => out.touch = CellsTouch::Undecided,
                    // Past the slop in a swipe zone, outside an area: a
                    // swipe, whichever way it goes (SPEC §9.13).
                    CellsTouch::Undecided if f.pans.is_none() && f.zone_swipe.is_some() => {
                        f.touch = CellsTouch::Mouse;
                        f.zoned = true;
                        out.touch = CellsTouch::Mouse;
                        let (id, start, finger) =
                            (f.zone_swipe.clone().expect("checked above"), f.start, f.id);
                        out.effects
                            .extend(self.swipe_begins(id, finger, start, (x, y)));
                    }
                    CellsTouch::Undecided => {
                        // In an area a tie pans, whichever way it drags
                        // (SPEC §9.6).
                        let tie = dx.abs() == dy.abs();
                        if tie || pans_along(dx, dy, f.pans.unwrap_or((true, true))) {
                            f.touch = CellsTouch::Terminal;
                        } else {
                            f.touch = CellsTouch::Mouse;
                            let (start, keys) = (f.start, f.mods);
                            out.touch = CellsTouch::Mouse;
                            let press = self.report(PointerKind::Down, start, keys);
                            let now = self.report(PointerKind::Move, (x, y), mods);
                            out.mouse.push(press);
                            if (now.c, now.r) != (press.c, press.r) {
                                out.mouse.push(now);
                            }
                            out.effects.extend(self.cells_press());
                        }
                    }
                }
            }
            TouchPhase::Up => {
                let Some(f) = self.cells_finger.take() else {
                    return out;
                };
                match f.touch {
                    CellsTouch::Mouse if f.zoned => {
                        out.touch = CellsTouch::Mouse;
                        self.swipe_moved(f.start, (x, y));
                        let scale = self.config.metrics.scale.max(f32::EPSILON);
                        let speed = f.motion.velocity((x / scale, y / scale));
                        out.effects.extend(self.swipe_ends(speed));
                    }
                    CellsTouch::Mouse => {
                        out.touch = CellsTouch::Mouse;
                        out.mouse.push(self.report(PointerKind::Up, (x, y), mods));
                    }
                    // A tap in an area: a press and a release where it
                    // lifted (SPEC §9.6).
                    CellsTouch::Undecided if f.tap => {
                        out.touch = CellsTouch::Mouse;
                        out.mouse.push(self.report(PointerKind::Down, (x, y), mods));
                        out.mouse.push(self.report(PointerKind::Up, (x, y), mods));
                        out.effects.extend(self.cells_press());
                    }
                    _ => {}
                }
            }
            TouchPhase::Cancel => {
                if self.cells_finger.as_ref().is_some_and(|f| f.zoned) {
                    out.touch = CellsTouch::Mouse;
                    out.effects.extend(self.cut_swipe());
                    // The finger is gone: nothing is left to drain.
                    if let Some(id) = self.cells_finger.as_ref().map(|f| f.id) {
                        self.zones.drained.retain(|d| *d != id);
                    }
                    return out;
                }
                if let Some(f) = self.cells_finger.as_mut() {
                    let dragged = f.touch == CellsTouch::Mouse;
                    let at = f.at;
                    f.touch = CellsTouch::Terminal;
                    f.tap = false;
                    if dragged {
                        out.mouse.push(self.report(PointerKind::Up, at, mods));
                    }
                }
            }
            TouchPhase::LongPress => {
                if let Some(f) = self.cells_finger.as_mut() {
                    if f.touch == CellsTouch::Mouse {
                        out.touch = CellsTouch::Mouse;
                    } else {
                        f.touch = CellsTouch::Terminal;
                        f.tap = false;
                    }
                }
            }
        }
        out
    }

    /// The screen's cell at device pixel (`x`, `y`) of the cells.
    fn screen_cell(&self, x: f32, y: f32) -> (i64, i64) {
        let m = self.config.metrics;
        (
            (x / m.cell_w.max(1) as f32).floor() as i64,
            (y / m.cell_h.max(1) as f32).floor() as i64,
        )
    }

    /// A report of the mouse's primary button at device pixel `at` of the
    /// cells.
    fn report(&self, kind: PointerKind, at: (f32, f32), mods: Mods) -> MouseReport {
        let (c, r) = self.screen_cell(at.0, at.1);
        MouseReport {
            kind,
            x: at.0,
            y: at.1,
            c,
            r,
            mods,
        }
    }

    /// The touch area of the current screen at device pixel (`x`, `y`) of
    /// the cells: where areas overlap, the last listed (SPEC §9.6).
    fn area_at(&self, x: f32, y: f32) -> Option<hotty::TouchArea> {
        let (c, r) = self.screen_cell(x, y);
        let covers = |a: &&hotty::TouchArea| {
            let inside = |at: i64, from: u32, len: u32| {
                u64::try_from(at)
                    .is_ok_and(|at| at >= u64::from(from) && at - u64::from(from) < u64::from(len))
            };
            inside(c, a.c, a.w) && inside(r, a.r, a.h)
        };
        self.areas[usize::from(self.menu.on_alt)]
            .iter()
            .rev()
            .find(covers)
            .copied()
    }

    /// A finger presses the program's mouse on the cells: a click there,
    /// which gives the keyboard back and drops the selection (SPEC §10.1,
    /// §11).
    fn cells_press(&mut self) -> Vec<Effect> {
        self.gesture = None;
        self.clear_selection(None);
        let mut effects = Vec::new();
        for (name, s) in self.surfaces.iter_mut() {
            if s.has_focus() {
                enter(&mut self.working, name);
                effects.extend(s.blur().into_iter().map(|e| Effect::Reply(e.encode(name))));
                s.set_dirty();
            }
        }
        effects
    }

    /// A tap at device pixel (`x`, `y`) of `surface`, where the finger
    /// lifted: a click there, which presses (SPEC §9.1: a tap presses at its
    /// lift) but never drags, whatever the keys held (§9.2), and hovers
    /// nothing (§9.4).
    fn tap(&mut self, surface: &str, x: f32, y: f32, mods: Mods) -> Vec<Effect> {
        let mods = Mods { alt: false, ..mods };
        if let Some(s) = self.surfaces.get_mut(surface) {
            s.tapping = true;
        }
        let mut effects = Vec::new();
        for kind in [PointerKind::Move, PointerKind::Down, PointerKind::Up] {
            effects.extend(self.pointer_with(surface, kind, x, y, mods, false, 0));
        }
        if let Some(s) = self.surfaces.get_mut(surface) {
            s.tapping = false;
        }
        effects
    }

    /// The pans a touch at device pixel (`x`, `y`) of `surface` leaves the
    /// touched element, when it may drag there (Surface::touch_pans).
    fn touch_pans(&mut self, surface: &str, x: f32, y: f32) -> Option<(bool, bool)> {
        let m = self.config.metrics;
        let s = self.surfaces.get_mut(surface).filter(|s| s.placed)?;
        let cell = (
            (x / m.cell_w.max(1) as f32).floor() as i32,
            (y / m.cell_h.max(1) as f32).floor() as i32,
        );
        s.touch_pans(x / m.scale, y / m.scale, cell)
    }

    /// A touch becomes a drag (SPEC §9.1): the press it is, at device
    /// pixel `start` where and when the finger touched with `keys` held,
    /// then the move to `now`, which is a `drag` if the finger is already
    /// over another element. `held`: a long press began it.
    fn touch_drag(
        &mut self,
        surface: &str,
        (start, down): ((f32, f32), input::Stamp),
        keys: Mods,
        now: (f32, f32),
        mods: Mods,
        held: bool,
    ) -> Vec<Effect> {
        let scale = self.config.metrics.scale.max(f32::EPSILON);
        // The document learns where the finger touched, as a pointer's
        // move would tell it; the program hears nothing of it.
        if let Some(s) = self.surfaces.get_mut(surface) {
            s.touch_drag_start(start.0 / scale, start.1 / scale, keys, held);
        }
        let mut effects = {
            let _down = input::stamped(down);
            self.pointer_with(surface, PointerKind::Down, start.0, start.1, keys, false, 0)
        };
        effects.extend(self.pointer_with(surface, PointerKind::Move, now.0, now.1, mods, false, 0));
        effects
    }

    /// [`Host::scroll`] by (`dx`, `dy`) device pixels, a wheel's (a
    /// finger's pan while a finger is down), at device pixel (`x`, `y`) of
    /// `surface`.
    pub fn wheel(
        &mut self,
        surface: &str,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        mods: Mods,
    ) -> WheelOutcome {
        let scale = self.config.metrics.scale.max(f32::EPSILON);
        let device = if self.fingers.is_empty() {
            Device::Mouse
        } else {
            Device::Touch
        };
        self.scroll(
            surface,
            &ScrollInput {
                device,
                x,
                y,
                dx: f64::from(dx / scale),
                dy: f64::from(dy / scale),
                mods,
                ..ScrollInput::default()
            },
        )
    }

    /// A scroll by (`dx`, `dy`) CSS pixels at device pixel (`x`, `y`) of
    /// `surface`, through the gesture's route (Host::scroll); `pan`: a
    /// finger's, which goes with its contact point and hovers nothing;
    /// `band`: a hand's step, a touchpad's scroll or a finger's pan under
    /// way, which shows the content past an edge where it stops (SPEC
    /// §5.3); `notch`: a wheel's, which moves smoothly where the document
    /// asks for it.
    #[allow(clippy::too_many_arguments)]
    fn wheel_css(
        &mut self,
        surface: &str,
        x: f32,
        y: f32,
        dx: f64,
        dy: f64,
        mods: Mods,
        pan: bool,
        band: bool,
        notch: bool,
    ) -> WheelOutcome {
        if dx == 0.0 && dy == 0.0 {
            return WheelOutcome::default();
        }
        enter(&mut self.working, surface);
        let (dx, dy) = if mods.shift && dx == 0.0 {
            (dy, 0.0)
        } else {
            (dx, dy)
        };
        let now = std::time::Instant::now();
        let scale = self.config.metrics.scale;
        let (cx, cy) = (x / scale, y / scale);
        let mut gesture = match self.gesture.take() {
            // A pan under way takes only more of itself.
            Some(g) if g.live(now) && (pan || !g.held) => g,
            _ => {
                for (name, s) in self.surfaces.iter_mut().filter(|(_, s)| s.wheel_owed()) {
                    enter(&mut self.working, name);
                    s.not_only_animation();
                    s.wheel_rest();
                }
                enter(&mut self.working, surface);
                Gesture::new(now)
            }
        };
        if pan {
            gesture.stepped(now, dx, dy);
        }
        let (axis, _) = scroll::main_axis(dx, dy);
        let slot = gesture.slot(axis);
        let stop_at_edge = self.menu.on_alt && !self.mouse_tracking;
        // A finger's pan keeps its route as a touchpad's scroll does, as
        // browsers latch both (SPEC §5.3): at its box's edge it goes to no
        // box further out, and the next pan does. Past the document it
        // goes on as it did, to the terminal on the main screen, for as
        // long as it is past it.
        let mut passed = false;
        let route = match slot {
            Some((_, scroll::Route::Terminal)) => scroll::Route::Terminal,
            Some((name, scroll::Route::Doc(to))) if pan && name == surface => {
                let route = match self.surfaces.get_mut(surface) {
                    Some(s) => s.pan_route(*to, dx, dy, stop_at_edge),
                    None => scroll::Route::Doc(*to),
                };
                passed = route == scroll::Route::Terminal;
                route
            }
            Some((name, route @ scroll::Route::Doc(_))) if name == surface => *route,
            _ => match self
                .surfaces
                .get_mut(surface)
                .filter(|s| s.placed && !s.backdrop)
            {
                Some(s) => s.wheel_route(cx, cy, dx, dy, stop_at_edge),
                None => scroll::Route::Terminal,
            },
        };
        if !passed {
            *slot = Some((surface.to_string(), route));
        }
        // What it scrolls there, and what shows its band there because its
        // way outward ended: the gesture's rest lets that band go, as it
        // snaps what scrolled, and no frame before it.
        if matches!(route, scroll::Route::Doc(_)) || (band && route == scroll::Route::Stop) {
            gesture.scrolled.insert(surface.to_string());
        }
        gesture.at = now;
        self.gesture = Some(gesture);
        let mut out = WheelOutcome::default();
        match route {
            scroll::Route::Terminal => {}
            scroll::Route::Stop => {
                out.taken = true;
                // Where its way outward ended, the box shows the band.
                if band && let Some(s) = self.surfaces.get_mut(surface) {
                    s.wheel_stopped(cx, cy, dx, dy);
                }
            }
            scroll::Route::Doc(scroller) => {
                out.taken = true;
                let m = self.config.metrics;
                let passthrough = self.passthrough;
                // A finger's pan scrolls through here, and hovers nothing
                // (SPEC §9.4: a touch's moves scroll, and hover nothing).
                let hover = !pan && !self.button_hold.as_ref().is_some_and(|hold| hold.taken);
                if let Some(s) = self.surfaces.get_mut(surface) {
                    if notch {
                        s.wheel_notch(scroller, (cx, cy), (dx, dy), hover);
                    } else {
                        s.wheel_scroll(scroller, cx, cy, dx, dy, hover, band);
                    }
                    // What the pointer is over changed under it (SPEC §9.4).
                    let cell = (
                        (x / m.cell_w.max(1) as f32).floor() as i32,
                        (y / m.cell_h.max(1) as f32).floor() as i32,
                    );
                    if hover && !s.held() {
                        out.effects.extend(
                            s.hovered(cell, passthrough)
                                .map(|e| Effect::Reply(e.encode(surface))),
                        );
                    }
                }
            }
        }
        out
    }

    /// The wheel gesture under way ended: the next wheel begins another.
    pub fn end_gesture(&mut self) {
        self.gesture = None;
    }

    /// Whether a scroll that ends with a speed coasts on: as the platform
    /// has it unless a test says.
    #[doc(hidden)]
    pub fn set_coasts(&mut self, on: bool) {
        self.coasts = on;
    }

    /// The user's next scroll, press or touch, on `surface` or on the
    /// cells without one: every coast stops where it is, wherever it is,
    /// as the hand's own (SPEC §5.3). A smooth scroll is on its way to a
    /// target, the program's or a key's: it stops only on `surface`, and
    /// on the others it arrives.
    pub(crate) fn settle_scrolls(&mut self, surface: Option<&str>) {
        for (name, s) in self.surfaces.iter_mut().filter(|(_, s)| s.gliding()) {
            enter(&mut self.working, name);
            if surface == Some(name.as_str()) {
                s.settle_scroll();
            } else {
                s.settle_coasts();
            }
        }
    }

    /// [`Host::settle_scrolls`] for a wheel's notch on `surface`: there
    /// the smooth scrolls of the notches before it go on, and it may add
    /// to one.
    pub(crate) fn settle_for_notch(&mut self, surface: &str) {
        for (name, s) in self.surfaces.iter_mut().filter(|(_, s)| s.gliding()) {
            enter(&mut self.working, name);
            if name == surface {
                s.settle_for_notch();
            } else {
                s.settle_coasts();
            }
        }
    }

    /// A hand landed, a finger or the fingers on the touchpad: what
    /// springs back from past an edge stays where it is, under it.
    pub(crate) fn hold_bands(&mut self) {
        for s in self.surfaces.values_mut() {
            s.hold_bands();
        }
    }

    /// The hand lifted: what it held past an edge springs back.
    pub(crate) fn release_bands(&mut self) {
        for s in self.surfaces.values_mut() {
            s.release_bands();
        }
    }

    /// The gesture under way ends with `w`, a touchpad's scroll or a
    /// finger's pan: what it scrolled coasts on with the speed the fingers
    /// lifted with (SPEC §5.3), the terminal's for a touchpad, the pan's
    /// last steps' for a finger. It is the scroller's that the speed's
    /// main axis was routed to, as each of the gesture's events was. No
    /// coast where the platform sends momentum, and none for what the
    /// gesture did not scroll here: an element's wheel, the terminal's.
    pub(crate) fn coast_on(&mut self, w: &ScrollInput) {
        let now = std::time::Instant::now();
        let Some(g) = self.gesture.as_ref().filter(|_| self.coasts) else {
            return;
        };
        let told = (
            f64::from(w.velocity.0) / 1000.0,
            f64::from(w.velocity.1) / 1000.0,
        );
        let (vx, vy) = match w.device {
            Device::Touch if told == (0.0, 0.0) => g.lift_speed(now),
            _ if w.mods.shift && told.0 == 0.0 => (told.1, 0.0),
            _ => told,
        };
        let (axis, sign) = scroll::main_axis(vx, vy);
        let route = match axis {
            scroll::Axis::X => g.route_x.clone(),
            scroll::Axis::Y => g.route_y.clone(),
        };
        if let Some((name, scroll::Route::Doc(scroller))) = route.filter(|_| sign != 0.0)
            && let Some(s) = self.surfaces.get_mut(&name).filter(|s| s.placed)
        {
            enter(&mut self.working, &name);
            s.fling(scroller, (vx, vy), now);
        }
    }

    /// A key for the focused element of `surface`. `consumed` is false when
    /// the element has no use for it; the host then forwards it to the program.
    /// After a prefix (SPEC §10.5) none is used.
    pub fn key(&mut self, surface: &str, key: &Key) -> KeyOutcome {
        self.offer(surface, key, surface::Offer::Typed)
    }

    fn offer(&mut self, surface: &str, key: &Key, offer: surface::Offer) -> KeyOutcome {
        enter(&mut self.working, surface);
        // A key ends a run of clicks: a click it makes is a first (SPEC §9).
        self.click_run = None;
        self.menu.stale = true;
        // A key the level shown does not list hides it (SPEC §10.7).
        let names = key.names();
        if names.is_empty() {
            self.hide_level();
        } else {
            self.cells_names(&names);
        }
        let Some(s) = self.surfaces.get_mut(surface) else {
            return KeyOutcome::default();
        };
        s.can_paste = self.paste;
        s.input_viewport(&self.config);
        let (consumed, events) = s.key(key, offer);
        let mut effects: Vec<Effect> = events
            .into_iter()
            .map(|e| Effect::Reply(e.encode(surface)))
            .collect();
        effects.extend(s.clipboard.take().map(Effect::Clipboard));
        if std::mem::take(&mut s.paste_wanted) {
            effects.push(Effect::Paste);
        }
        KeyOutcome { consumed, effects }
    }

    /// Whether the embedding terminal reads the clipboard for a text
    /// field's `paste` ([`Effect::Paste`]). Without it, the key bound to
    /// `paste` reaches the program (SPEC §10.2).
    pub fn set_paste(&mut self, reads: bool) {
        self.paste = reads;
    }

    /// Types `text` into the focused text field of the surface that has the
    /// keyboard, as a field's `paste` does (SPEC §10.2, §11): the clipboard
    /// read for an [`Effect::Paste`], or the terminal's own paste. `None`
    /// when no text field has the keyboard: the paste is the program's, as
    /// usual.
    pub fn paste(&mut self, text: &str) -> Option<Vec<Effect>> {
        let surface = self.focused_surface()?.to_string();
        enter(&mut self.working, &surface);
        let s = self.surfaces.get_mut(&surface)?;
        s.input_viewport(&self.config);
        let events = s.paste(text)?;
        Some(
            events
                .into_iter()
                .map(|e| Effect::Reply(e.encode(&surface)))
                .collect(),
        )
    }

    /// A key for `surface` as the user pressed it, offered before the
    /// terminal's own shortcuts and translations, with the names SPEC §10.4
    /// gives a press: the physical key (`ctrl+key_w`) and the other, the
    /// character it types (`ctrl+w`) or, for a modifier tapped alone, its
    /// modifier key (`shift`), each possibly empty. The surface uses the
    /// press if it uses either name, and where its keymap binds both, the
    /// physical binding wins. `consumed` is false, with no effects, when the
    /// surface has no use for it or neither name parses: the terminal then
    /// goes on, and offers the key again as bytes ([`Host::key_bytes`]).
    pub fn key_pressed(&mut self, surface: &str, physical: &str, other: &str) -> KeyOutcome {
        match Key::pressed(physical, other) {
            Some(key) => self.offer(surface, &key, surface::Offer::Pressed),
            None => KeyOutcome::default(),
        }
    }

    /// Keys for the focused element of `surface`, as the terminal would
    /// send them to the program (SPEC §10.4: after its bindings, in the
    /// encoding the program asked for). Each is named from its bytes. When
    /// the surface used none, `consumed` is false and the host sends the
    /// bytes itself; when it used some, the others reach the program as
    /// replies, as they came and in order with the events.
    pub fn key_bytes(&mut self, surface: &str, bytes: &[u8]) -> KeyOutcome {
        enter(&mut self.working, surface);
        enum Out {
            Effect(Effect),
            Pass(std::ops::Range<usize>),
        }
        let mut out = Vec::new();
        let mut consumed = false;
        for (span, name) in hotty::keys::decode_key_spans(bytes) {
            let used = match name.as_deref().and_then(Key::from_spec_name) {
                Some(key) => {
                    let o = self.key(surface, &key);
                    out.extend(o.effects.into_iter().map(Out::Effect));
                    o.consumed
                }
                None => false,
            };
            consumed |= used;
            if !used {
                out.push(Out::Pass(span));
            }
        }
        let effects = out
            .into_iter()
            .filter_map(|o| match o {
                Out::Effect(e) => Some(e),
                Out::Pass(span) if consumed => Some(Effect::Reply(bytes[span].to_vec())),
                Out::Pass(_) => None,
            })
            .collect();
        KeyOutcome { consumed, effects }
    }

    /// Takes the keyboard away from `surface` (the user clicked elsewhere).
    pub fn blur(&mut self, surface: &str) -> Vec<Effect> {
        enter(&mut self.working, surface);
        self.menu.stale = true;
        let Some(s) = self.surfaces.get_mut(surface) else {
            return Vec::new();
        };
        let events = s.blur();
        events
            .into_iter()
            .map(|e| Effect::Reply(e.encode(surface)))
            .collect()
    }

    /// The placement of `surface` went, and the surface stays (SPEC §5.4):
    /// the terminal removed it on its own, as when the line it was placed
    /// on left the scrollback, or the terminal left the alternate screen it
    /// was placed on and kept the surface. What `a=hide` does, which calls
    /// it, but for removing the placement, which the terminal has done: the
    /// keyboard goes back to the terminal, as with `a=blur`, a drag ends,
    /// and `view` stops until the surface is placed again. Whether it is a
    /// backdrop (hotty 0.6, V6-06) belongs to the placement and goes with
    /// it: a hidden surface is none, and its next placement decides again.
    /// The effects are the events the program hears.
    pub fn unplaced(&mut self, surface: &str) -> Vec<Effect> {
        enter(&mut self.working, surface);
        self.menu.stale = true;
        // A gesture ends with the placement (SPEC §9.8).
        let mut effects = self.end_touch_on(surface, true);
        let Some(s) = self.surfaces.get_mut(surface) else {
            return effects;
        };
        if s.has_focus() {
            for e in s.blur() {
                effects.push(Effect::Reply(e.encode(surface)));
            }
        }
        // Every drag ends with the placement, each finger's (SPEC §9.1).
        for e in s.cancel_drags() {
            effects.push(Effect::Reply(e.encode(surface)));
        }
        // What the program hears stays asked for (SPEC §5.2), and goes on
        // from what it last heard once the surface is placed again (§9).
        if s.placed {
            s.placed = false;
            s.motion = None;
            s.window = None;
            s.arrive_scroll();
            s.drop_bands();
            s.hidden();
        }
        s.backdrop = false;
        effects
    }

    /// Whether `surface` currently holds the keyboard.
    pub fn is_focused(&self, surface: &str) -> bool {
        self.surfaces.get(surface).is_some_and(|s| s.has_focus())
    }

    /// The pointer's shape over `surface` (Surface::cursor), for a host
    /// that shows the pointer: a CSS `cursor` name.
    /// The terminal embedding this host lets the pointer pass through where
    /// a surface does not take it (SPEC §9.3): the capabilities list the
    /// feature `passthrough`, and a program that asked for them hears a
    /// change as `caps`, with [`Host::take_events`].
    pub fn set_passthrough(&mut self, on: bool) {
        self.passthrough = on;
        let owed = self.caps_changed();
        self.owed.extend(owed);
    }

    /// The terminal embedding this host hands over its platform's count of
    /// each press (`pointer_counted`): the capabilities list the feature
    /// `count` (SPEC §4, §9), and a program that asked for them hears a
    /// change as `caps`, with [`Host::take_events`].
    pub fn set_counts(&mut self, on: bool) {
        self.counts = on;
        let owed = self.caps_changed();
        self.owed.extend(owed);
    }

    /// The terminal embedding this host draws backdrops (hotty 0.6, V6-06):
    /// a placement with `b=1` is then one ([`Effect::Place`]'s `backdrop`),
    /// the capabilities list the feature `backdrop`, and a program that
    /// asked for them hears a change as `caps`, with [`Host::take_events`].
    /// Without it, `b` is a key the host does not know (SPEC §15).
    pub fn set_backdrops(&mut self, on: bool) {
        self.backdrops = on;
        let owed = self.caps_changed();
        self.owed.extend(owed);
    }

    /// Whether the terminal's middle press pastes into a text field.
    pub fn set_middle_paste(&mut self, enabled: bool) {
        self.middle_paste = enabled;
    }

    /// Whether the platform opens context menus on the secondary button's release.
    pub fn set_context_menu_on_release(&mut self, on_release: bool) {
        self.context_on_release = on_release;
    }

    /// Converts a menu key that remains ordinary input after surface key
    /// routing, terminal selection shortcuts, and the program's taken edit
    /// commands.
    pub fn menu_key(&mut self, surface: &str, shift_f10: bool) -> Vec<Effect> {
        enter(&mut self.working, surface);
        self.surfaces
            .get_mut(surface)
            .and_then(|s| s.menu_key(shift_f10))
            .map(|e| Effect::Reply(e.encode(surface)))
            .into_iter()
            .collect()
    }

    /// A non-primary mouse button, by its DOM number (SPEC §9).
    /// Moves use [`Host::pointer_routed`], including moves outside the surface.
    /// Set `context_gesture` for a pen barrel button or a macOS Control-click.
    /// For a Control-click, pass the modifiers with Control removed.
    /// A middle press that focuses a field returns [`Effect::Paste`], asking
    /// the terminal to read what its middle press pastes.
    #[allow(clippy::too_many_arguments)]
    pub fn button(
        &mut self,
        surface: &str,
        button: u32,
        kind: PointerKind,
        x: f32,
        y: f32,
        mods: Mods,
        context_gesture: bool,
    ) -> ButtonOutcome {
        if button == 0
            || button == 5
            || context_gesture && button != 2
            || !matches!(kind, PointerKind::Down | PointerKind::Up)
        {
            return ButtonOutcome::default();
        }
        self.route_button(surface, button, kind, x, y, mods, context_gesture, 0)
    }

    #[allow(clippy::too_many_arguments)]
    fn route_button(
        &mut self,
        surface: &str,
        button: u32,
        kind: PointerKind,
        x: f32,
        y: f32,
        mods: Mods,
        context_gesture: bool,
        count: u32,
    ) -> ButtonOutcome {
        if let Some(s) = self.surfaces.get_mut(surface) {
            s.use_slot(self.slot.0, self.slot.1);
        }
        let physical = PhysicalButton {
            number: button,
            context_gesture,
        };
        if let Some(hold) = &mut self.button_hold {
            match kind {
                PointerKind::Down if hold.button != Some(physical) => {
                    hold.other.insert(physical);
                    return ButtonOutcome {
                        taken: hold.taken,
                        effects: Vec::new(),
                    };
                }
                PointerKind::Down if button != 0 || !hold.other.is_empty() => {
                    return ButtonOutcome {
                        taken: hold.taken,
                        effects: Vec::new(),
                    };
                }
                PointerKind::Up if hold.button != Some(physical) => {
                    let taken = hold.other.remove(&physical) && hold.taken;
                    let mut effects = Vec::new();
                    if hold.button.is_none() && hold.other.is_empty() {
                        let name = hold.surface.clone();
                        self.button_hold = None;
                        if taken && self.is_placed(&name) {
                            effects =
                                self.pointer_with(&name, PointerKind::Move, x, y, mods, true, 0);
                        }
                    }
                    return ButtonOutcome { taken, effects };
                }
                PointerKind::Up => {
                    let name = hold.surface.clone();
                    let taken = hold.taken;
                    hold.button = None;
                    let mut effects = if button == 0 {
                        if taken || self.program_press {
                            self.pointer_with(&name, kind, x, y, mods, true, count)
                        } else {
                            Vec::new()
                        }
                    } else if taken {
                        let at = self.button_point(x, y, mods);
                        self.surfaces
                            .get_mut(&name)
                            .map(|s| {
                                s.button_up(&at)
                                    .into_iter()
                                    .map(|e| Effect::Reply(e.encode(&name)))
                                    .collect()
                            })
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    if self
                        .button_hold
                        .as_ref()
                        .is_some_and(|hold| hold.other.is_empty())
                    {
                        self.button_hold = None;
                        if taken && button != 0 && self.is_placed(&name) {
                            effects.extend(self.pointer_with(
                                &name,
                                PointerKind::Move,
                                x,
                                y,
                                mods,
                                true,
                                0,
                            ));
                        }
                    }
                    return ButtonOutcome { taken, effects };
                }
                _ => {}
            }
        } else if kind == PointerKind::Up {
            return ButtonOutcome::default();
        }

        enter(&mut self.working, surface);
        self.end_gesture();
        let over = self.button_over(surface, x, y, button == 0);
        let mut out = ButtonOutcome::default();
        if button == 0 {
            out.taken = over && !mods.alt;
            if over {
                out.effects = self.pointer_with(surface, kind, x, y, mods, true, count);
            }
        } else if over && mods.alt {
            self.clear_selection(None);
            out.effects = self.program_pointer(surface, kind, mods);
        } else if over && !mods.shift {
            let at = self.button_point(x, y, mods);
            if let Some((events, paste)) = self.surfaces.get_mut(surface).and_then(|s| {
                s.button_down(
                    button,
                    &at,
                    context_gesture,
                    self.context_on_release,
                    self.middle_paste,
                )
            }) {
                out.taken = true;
                if paste {
                    self.clear_selection(Some(surface));
                    for (name, other) in &mut self.surfaces {
                        if name != surface && other.has_focus() {
                            out.effects.extend(
                                other
                                    .blur()
                                    .into_iter()
                                    .map(|e| Effect::Reply(e.encode(name))),
                            );
                        }
                    }
                    self.menu.stale = true;
                }
                out.effects
                    .extend(events.into_iter().map(|e| Effect::Reply(e.encode(surface))));
                if paste {
                    out.effects.push(Effect::Paste);
                }
            }
        }
        if let Some(s) = self.surfaces.get_mut(surface) {
            out.effects.splice(
                0..0,
                s.focus_events
                    .drain(..)
                    .map(|e| Effect::Reply(e.encode(surface))),
            );
        }
        self.button_hold = Some(ButtonHold {
            button: Some(physical),
            surface: surface.to_string(),
            taken: out.taken,
            other: Default::default(),
        });
        out
    }

    fn button_over(&mut self, surface: &str, x: f32, y: f32, primary: bool) -> bool {
        let scale = self.config.metrics.scale;
        self.surfaces.get_mut(surface).is_some_and(|s| {
            s.placed
                && !s.backdrop
                && (primary || !s.detached())
                && s.takes_pointer(x / scale, y / scale)
        })
    }

    fn button_point(&self, x: f32, y: f32, mods: Mods) -> surface::ButtonPoint {
        let m = self.config.metrics;
        surface::ButtonPoint {
            x: x / m.scale,
            y: y / m.scale,
            cell: (
                (x / m.cell_w.max(1) as f32).floor() as i32,
                (y / m.cell_h.max(1) as f32).floor() as i32,
            ),
            mods,
        }
    }

    /// A touch long press goes to the context-menu subscription.
    fn long_press_at(&mut self, surface: &str, x: f32, y: f32, mods: Mods) -> Option<Vec<Effect>> {
        enter(&mut self.working, surface);
        if self.button_hold.is_some() || !self.button_over(surface, x, y, false) {
            return None;
        }
        let at = self.button_point(x, y, mods);
        let event = self.surfaces.get_mut(surface)?.context_at(&at)?;
        Some(vec![Effect::Reply(event.encode(surface))])
    }

    /// Whether `surface` takes the pointer at device pixel (`x`, `y`) of the
    /// surface. False where only boxes with `pointer-events: none` are, on
    /// a backdrop (hotty 0.6, V6-06), and for a surface there is no such:
    /// the host then hands the pointer to what is below the surface,
    /// another placement or the cells (SPEC §9.3), or what is above a
    /// backdrop.
    pub fn takes_pointer(&mut self, surface: &str, x: f32, y: f32) -> bool {
        enter(&mut self.working, surface);
        let scale = self.config.metrics.scale;
        self.surfaces.get_mut(surface).is_some_and(|s| {
            !s.backdrop
                && match &s.motion {
                    Some(stage) => !stage.live_cell_at([x / scale, y / scale]),
                    None => s.takes_pointer(x / scale, y / scale),
                }
        })
    }

    pub fn cursor(&self, surface: &str) -> Option<&'static str> {
        self.surfaces.get(surface)?.cursor()
    }

    /// The hyperlink under the pointer on `surface` (Surface::hyperlink),
    /// for a host to treat as an OSC 8 hyperlink: its url.
    pub fn hyperlink(&self, surface: &str) -> Option<String> {
        self.surfaces.get(surface)?.hyperlink()
    }

    /// The text selected in the host, for its copy key (SPEC §11): in the
    /// surface holding the keyboard first, else in any surface. A press
    /// leaves at most one surface with a selection.
    pub fn selected_text(&self) -> Option<String> {
        let focused = self.focused_surface().and_then(|n| self.surfaces.get(n));
        focused
            .and_then(surface::Surface::selected_text)
            .or_else(|| {
                self.surfaces
                    .values()
                    .find_map(surface::Surface::selected_text)
            })
    }

    /// A key as pressed, with its names (SPEC §10.4, each possibly empty,
    /// the physical one looked up first), for the selection in a
    /// surface's document outside a text field (SPEC §11), which the
    /// terminal offers every key first, before the surface that has the
    /// keyboard and its own shortcuts, whether or not a surface has the
    /// keyboard. A focused text field's selection is its keymap's, through
    /// [`Host::key`].
    pub fn copy_key(&self, physical: &str, other: &str) -> CopyKey {
        let names = press_names(physical, other);
        if names.is_empty() {
            return CopyKey::None;
        }
        let focused = self.focused_surface().and_then(|n| self.surfaces.get(n));
        let found = focused
            .and_then(|s| s.copy_key(&names))
            .or_else(|| self.surfaces.values().find_map(|s| s.copy_key(&names)));
        match found {
            None => CopyKey::None,
            Some(Some(text)) => CopyKey::Copy(text),
            Some(None) => CopyKey::Other,
        }
    }

    /// Drops the selection of every surface but `keep`: the user pressed
    /// elsewhere, or selected on the cells (SPEC §11).
    pub fn clear_selection(&mut self, keep: Option<&str>) {
        for (name, s) in self.surfaces.iter_mut() {
            if Some(name.as_str()) != keep {
                s.clear_selection();
            }
        }
    }

    pub fn focused_surface(&self) -> Option<&str> {
        self.surfaces
            .iter()
            .find(|(_, s)| s.has_focus())
            .map(|(n, _)| n.as_str())
    }
}

/// The canonical names of a press (SPEC §10.4), the physical one first,
/// leaving out one that is empty or does not parse.
fn press_names(physical: &str, other: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for n in [physical, other] {
        if let Some(n) = keys::parse_key(n)
            && !names.contains(&n)
        {
            names.push(n);
        }
    }
    names
}

/// An event of the terminal's, of no surface (SPEC §9): `command` and
/// `caps`, with neither `s` nor `t`.
fn terminal_event(kind: &str, detail: &Detail) -> Vec<u8> {
    hotty::host::encode_event(&body::event(kind, None, "", Some(detail))).into_bytes()
}

/// Names as the capabilities list them.
fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

/// The edit shortcuts the capabilities report (SPEC §4): only where the
/// terminal takes edit commands.
fn edit_of(k: &KeySettings) -> Option<body::Edit> {
    k.commands
        .then(|| k.platform.edit_shortcuts().into_iter().collect())
}

type ReplyExtra = (Vec<(String, String)>, Option<Vec<u8>>);

/// A place command's window (SPEC §5.2): `x`, `y`, `w`, `h` in cells, by
/// default the whole surface. One that leaves the surface, or has no cells,
/// is EINVAL.
fn window(cmd: &Message, cols: u16, rows: u16) -> Result<Window, (&'static str, String)> {
    let get = |k: &str, default: u16| -> Result<u16, (&'static str, String)> {
        cmd.get(k)
            .map(|v| v.parse::<u16>().map_err(|_| ("EINVAL", format!("bad {k}"))))
            .unwrap_or(Ok(default))
    };
    let (x, y) = (get("x", 0)?, get("y", 0)?);
    let w = get("w", cols.saturating_sub(x))?;
    let h = get("h", rows.saturating_sub(y))?;
    if w == 0 || h == 0 || x as u32 + w as u32 > cols as u32 || y as u32 + h as u32 > rows as u32 {
        return Err(("EINVAL", "the window is not inside the surface".into()));
    }
    Ok(Window { x, y, w, h })
}

/// A cell's size in CSS pixels.
fn css_cell(m: &Metrics) -> (f32, f32) {
    let scale = if m.scale > 0.0 { m.scale } else { 1.0 };
    (m.cell_w as f32 / scale, m.cell_h as f32 / scale)
}

/// A cell's size in CSS pixels as the capabilities report it (SPEC §4), to
/// a thousandth: no f32 noise on the wire.
fn cellcss(m: &Metrics) -> hotty::CellCss {
    let scale = if m.scale > 0.0 {
        body::float(m.scale)
    } else {
        1.0
    };
    let px = |device: u32| (f64::from(device) / scale * 1000.0).round() / 1000.0;
    hotty::CellCss {
        w: px(m.cell_w),
        h: px(m.cell_h),
    }
}

/// Numbers the clicks a release made (SPEC §9): `count` is the platform's
/// count of the press, and a run restarts where the element or the surface
/// changes. A click from 2 on carries its place; 0, a count the embedder
/// does not know, numbers none and ends the run.
fn count_clicks(
    run: &mut Option<(String, String, Option<String>, u32)>,
    surface: &str,
    events: &mut [input::Event],
    count: u32,
) {
    for e in events.iter_mut().filter(|e| e.kind == "click") {
        if count == 0 {
            *run = None;
            continue;
        }
        let href = match &e.detail {
            Some(body::Detail::Click { href, .. }) => href.clone(),
            _ => None,
        };
        let base = match run {
            Some((s, t, h, base))
                if count > *base && s == surface && *t == e.target && *h == href =>
            {
                *base
            }
            _ => count,
        };
        *run = Some((surface.to_string(), e.target.clone(), href, base));
        let n = count - base + 1;
        if n < 2 {
            continue;
        }
        match &mut e.detail {
            Some(body::Detail::Click { count, .. }) => *count = Some(n),
            d @ None => {
                *d = Some(body::Detail::Click {
                    area: None,
                    mods: None,
                    href: None,
                    url: None,
                    value: None,
                    count: Some(n),
                    step: None,
                })
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod frame_rate_tests {
    use super::*;
    use std::time::Duration;

    fn menu(h: &mut Host, show: Option<&str>, body: serde_json::Value) {
        let mut pairs = vec![("a", "menu")];
        pairs.extend(show.map(|s| ("show", s)));
        let payload = rmp_serde::to_vec_named(&body).unwrap();
        h.handle(&Message::new(pairs.into_iter().collect(), payload));
        // The level shown follows at the next render.
        h.render_dirty(&mut |_, _, _| {});
    }

    fn shown(h: &Host) -> Duration {
        h.menu
            .shown
            .as_ref()
            .expect("a level shows")
            .1
            .frame_interval()
    }

    #[test]
    fn the_menu_shown_and_the_next_take_the_rate() {
        let mut h = Host::new(Config::default());
        h.set_keys(KeySettings {
            menus: true,
            ..KeySettings::default()
        });
        menu(
            &mut h,
            None,
            serde_json::json!({"items": [{"key": "a", "label": "G", "enabled": true,
                "items": [{"key": "b", "label": "B", "name": "b", "enabled": true}]}]}),
        );
        menu(&mut h, Some("1"), serde_json::json!({"seq": []}));
        assert_eq!(shown(&h), surface::DEFAULT_FRAME);
        // The level shown takes a new rate,
        h.set_refresh_rate(120_000);
        assert_eq!(shown(&h), Duration::from_nanos(8_333_333));
        // and so does the next one shown.
        menu(&mut h, Some("1"), serde_json::json!({"seq": ["a"]}));
        assert_eq!(shown(&h), Duration::from_nanos(8_333_333));
    }
}

#[cfg(test)]
mod away_tests {
    use super::*;
    use std::time::Duration;

    fn host() -> Host {
        Host::new(Config {
            metrics: Metrics {
                cell_w: 10,
                cell_h: 20,
                scale: 1.0,
            },
            away: Some(Duration::from_millis(3)),
            ..Config::default()
        })
    }

    /// As `hotty_host_osc` hands a command over.
    fn send(h: &mut Host, pairs: &[(&str, &str)], payload: &[u8]) {
        let m = Message::new(pairs.iter().copied().collect(), payload.to_vec());
        if !h.queue_if_away(&m) {
            h.handle(&m);
        }
    }

    fn sizes(h: &mut Host) -> Vec<(String, u32, u32)> {
        let mut out = Vec::new();
        h.render_dirty(&mut |name, f, _| out.push((name.to_string(), f.width, f.height)));
        out
    }

    #[test]
    fn a_wheel_owed_while_its_surface_paints_away_reaches_the_program() {
        let mut h = host();
        send(
            &mut h,
            &[("a", "doc"), ("s", "x")],
            b"<body style='margin:0'><div id=w data-on=wheel style='height:100px'><p id=p>a</p></div></body>",
        );
        send(
            &mut h,
            &[("a", "place"), ("s", "x"), ("c", "10"), ("r", "5")],
            b"",
        );
        assert_eq!(sizes(&mut h), vec![("x".to_string(), 100, 100)]);
        h.take_events();
        // A wheel's notch over the element: its event is owed to the next
        // frame.
        let out = h.scroll(
            "x",
            &ScrollInput {
                x: 20.0,
                y: 20.0,
                dy: 3.0,
                unit: ScrollUnit::Lines,
                ..ScrollInput::default()
            },
        );
        assert!(out.taken);
        // Slow, and changed: the frame's render sends it away to paint.
        h.costs.insert("x".into(), Duration::from_secs(1));
        let ops = rmp_serde::to_vec_named(&serde_json::json!({
            "ops": [{"op": "text", "t": "p", "v": "b"}]
        }))
        .unwrap();
        send(&mut h, &[("a", "delta"), ("s", "x")], &ops);
        assert_eq!(sizes(&mut h), vec![]);
        assert!(h.away.contains_key("x"));
        // The frame's events don't wait for the paint: the wheel waits for
        // the surface, and is not dropped.
        assert_eq!(heard(&h.take_events(), "wheel"), 0);
        assert!(
            h.away.contains_key("x"),
            "the frame's events waited for the paint"
        );
        assert!(
            !h.owed_input(),
            "a wheel waiting for its surface owes no frame"
        );
        h.home_all();
        assert_eq!(
            heard(&h.take_events(), "wheel"),
            1,
            "the owed wheel went missing while the surface was away"
        );
    }

    /// How many events `e` the effects carry.
    fn heard(effects: &[Effect], e: &str) -> usize {
        let mut s = hotty::host::Splitter::with_max(MAX_COMMAND_BYTES);
        let mut n = 0;
        for f in effects {
            if let Effect::Reply(b) = f {
                s.feed(b, &mut |out| {
                    if let hotty::host::Output::Command(c) = out
                        && c.get("e") == Some(e)
                    {
                        n += 1;
                    }
                });
            }
        }
        n
    }

    /// A paced 0.12 surface `x` whose element `c` the wheel moves (SPEC
    /// §9.11), sent away to paint.
    fn moving_away() -> Host {
        let mut h = host();
        let fx = h.handle(&Message::new(
            [("a", "q"), ("n", "1"), ("v", "0.12")]
                .into_iter()
                .collect(),
            Vec::new(),
        ));
        h.pace(fx);
        send(
            &mut h,
            &[("a", "doc"), ("s", "x")],
            b"<body style='margin:0'><div id=c data-on=wheel data-wheel=move \
              style='height:100px;translate:0 calc(var(--hotty-translate-y,0)*1px)'><p id=p>a</p></div></body>",
        );
        send(
            &mut h,
            &[
                ("a", "place"),
                ("s", "x"),
                ("c", "10"),
                ("r", "5"),
                ("pace", "1"),
            ],
            b"",
        );
        sizes(&mut h);
        let fx = h.take_events();
        h.pace(fx);
        h.costs.insert("x".into(), Duration::from_secs(1));
        h.surfaces.get_mut("x").unwrap().set_dirty();
        assert_eq!(sizes(&mut h), vec![]);
        assert!(h.away.contains_key("x"));
        h
    }

    fn touchpad(dy: f64, phase: ScrollPhase) -> ScrollInput {
        ScrollInput {
            device: Device::Touchpad,
            x: 20.0,
            y: 20.0,
            dy,
            unit: ScrollUnit::Pixels,
            precise: true,
            phase,
            ..ScrollInput::default()
        }
    }

    #[test]
    fn a_touchpads_scroll_over_a_surface_painting_away_waits_for_it_in_order() {
        let mut h = moving_away();
        // The gesture's first scroll finds its element: that needs the
        // surface.
        let out = h.scroll("x", &touchpad(4.0, ScrollPhase::Begin));
        assert!(out.taken);
        assert!(!h.away.contains_key("x"));
        let fx = h.take_events();
        h.pace(fx);
        h.costs.insert("x".into(), Duration::from_secs(1));
        h.surfaces.get_mut("x").unwrap().set_dirty();
        assert_eq!(sizes(&mut h), vec![]);
        // The next ones wait for the paint with the pointer's moves, in
        // the order they came, and the caller doesn't wait.
        let mv = PointerInput {
            phase: Phase::Move,
            x: 22.0,
            y: 20.0,
            ..Default::default()
        };
        for dy in [5.0, 6.0] {
            assert!(h.scroll("x", &touchpad(dy, ScrollPhase::Update)).taken);
            assert!(h.move_if_away("x", &mv));
        }
        assert!(h.away.contains_key("x"), "a scroll waited for the paint");
        let order: Vec<&str> = h.away["x"]
            .queued
            .iter()
            .map(|q| match q {
                Queued::Move(..) => "move",
                Queued::Wheel(_) => "wheel",
            })
            .collect();
        assert_eq!(order, ["wheel", "move", "wheel", "move"]);
        assert_eq!(heard(&h.take_events(), "wheel"), 0);
        // Back, the steps show as they would have, and their wheel goes.
        h.home_all();
        let look = h
            .look("x", "c", &["--hotty-translate-y".to_string()])
            .unwrap();
        assert_eq!(look.properties[0].as_deref(), Some("-15"));
        assert_eq!(heard(&h.take_events(), "wheel"), 1);
    }

    #[test]
    fn a_wheel_that_waited_for_its_surface_goes_before_its_wheelend() {
        let mut h = moving_away();
        // The gesture's first step reaches the surface after it went: its
        // wheel is owed when the surface comes back.
        h.home_all();
        assert!(h.scroll("x", &touchpad(4.0, ScrollPhase::None)).taken);
        h.costs.insert("x".into(), Duration::from_secs(1));
        h.surfaces.get_mut("x").unwrap().set_dirty();
        assert_eq!(sizes(&mut h), vec![]);
        assert_eq!(heard(&h.take_events(), "wheel"), 0);
        std::thread::sleep(Duration::from_millis(170));
        h.home_all();
        h.costs.insert("x".into(), Duration::ZERO);
        sizes(&mut h);
        let fx = h.take_events();
        let mut kinds = Vec::new();
        let mut s = hotty::host::Splitter::with_max(MAX_COMMAND_BYTES);
        for f in h.pace(fx) {
            if let Effect::Reply(b) = f {
                s.feed(&b, &mut |out| {
                    if let hotty::host::Output::Command(c) = out {
                        kinds.extend(c.get("e").map(str::to_string));
                    }
                });
            }
        }
        assert_eq!(kinds, ["wheel", "wheelend"]);
    }

    #[test]
    fn a_ready_for_a_surface_painting_away_waits_for_it() {
        let mut h = host();
        send(
            &mut h,
            &[("a", "doc"), ("s", "x")],
            b"<body style='margin:0;background:#123'><p id=p>a</p></body>",
        );
        send(
            &mut h,
            &[("a", "place"), ("s", "x"), ("c", "10"), ("r", "5")],
            b"",
        );
        assert_eq!(sizes(&mut h), vec![("x".to_string(), 100, 100)]);
        h.costs.insert("x".into(), Duration::from_secs(1));
        let ops = rmp_serde::to_vec_named(&serde_json::json!({
            "ops": [{"op": "text", "t": "p", "v": "b"}]
        }))
        .unwrap();
        send(&mut h, &[("a", "delta"), ("s", "x")], &ops);
        assert_eq!(sizes(&mut h), vec![]);
        assert!(h.away.contains_key("x"));
        // The program's answer queues behind the paint, as a delta does.
        send(&mut h, &[("a", "ready"), ("s", "x"), ("ack", "0")], b"");
        assert!(h.away.contains_key("x"));
        assert_eq!(h.inlet.lock().queued("x"), Some(1));
    }

    #[test]
    fn a_frame_rendered_away_before_a_new_placement_is_not_delivered() {
        let mut h = host();
        send(
            &mut h,
            &[("a", "doc"), ("s", "x")],
            b"<body style='margin:0;background:#123'><p id=p>a</p></body>",
        );
        send(
            &mut h,
            &[("a", "place"), ("s", "x"), ("c", "10"), ("r", "5")],
            b"",
        );
        assert_eq!(sizes(&mut h), vec![("x".to_string(), 100, 100)]);
        // Slow, and changed: its next render goes away, and paints.
        h.costs.insert("x".into(), Duration::from_secs(1));
        let ops = rmp_serde::to_vec_named(&serde_json::json!({
            "ops": [{"op": "text", "t": "p", "v": "b"}]
        }))
        .unwrap();
        send(&mut h, &[("a", "delta"), ("s", "x")], &ops);
        assert_eq!(sizes(&mut h), vec![]);
        assert!(h.away.contains_key("x"));
        // Placed wider while away: the place waits for it.
        send(
            &mut h,
            &[("a", "place"), ("s", "x"), ("c", "20"), ("r", "5")],
            b"",
        );
        assert!(!h.away.contains_key("x"));
        // As hottyterm does for a placement it can't show from its image.
        h.redeliver("x");
        // Still slow, the frame of the new placement comes in this render,
        // the one the embedder places it from; the old one never goes out.
        assert_eq!(sizes(&mut h), vec![("x".to_string(), 200, 100)]);
        assert!(!h.away.contains_key("x"));
    }

    #[test]
    fn a_frame_rendered_away_and_back_while_hidden_goes_out_when_placed_again() {
        // Piped or not (a surface with a CSS animation never pipes).
        for never in [true, false] {
            let mut h = host();
            send(
                &mut h,
                &[("a", "doc"), ("s", "x")],
                b"<body style='margin:0;background:#123'><p id=p>a</p></body>",
            );
            let place = [("a", "place"), ("s", "x"), ("c", "10"), ("r", "5")];
            send(&mut h, &place, b"");
            assert_eq!(sizes(&mut h), vec![("x".to_string(), 100, 100)]);
            h.surfaces.get_mut("x").unwrap().pipe_never = never;
            // Slow, and changed: its next render goes away, and paints.
            h.costs.insert("x".into(), Duration::from_secs(1));
            let ops = rmp_serde::to_vec_named(&serde_json::json!({
                "ops": [{"op": "text", "t": "p", "v": "b"}]
            }))
            .unwrap();
            send(&mut h, &[("a", "delta"), ("s", "x")], &ops);
            assert_eq!(sizes(&mut h), vec![]);
            assert!(h.away.contains_key("x"));
            // Hidden while away: the hide waits for it, and its frame, of
            // the change, comes back to a surface no longer placed.
            send(&mut h, &[("a", "hide"), ("s", "x")], b"");
            assert!(!h.away.contains_key("x"));
            assert_eq!(sizes(&mut h), vec![]);
            // Placed again at its size, the embedder shows the image it
            // kept (hottyterm's `show`), which never had the change: the
            // change goes out now.
            h.costs.insert("x".into(), Duration::ZERO);
            send(&mut h, &place, b"");
            let mut out = Vec::new();
            for _ in 0..3 {
                h.render_dirty(&mut |name, f, d| {
                    let painted = match d {
                        Damage::Full => true,
                        Damage::Rects(r) => !r.is_empty(),
                    };
                    out.push((name.to_string(), f.width, f.height, painted))
                });
                h.home_all();
            }
            assert_eq!(
                out,
                vec![("x".to_string(), 100, 100, true)],
                "piped: {}",
                !never
            );
        }
    }

    #[test]
    fn loops_that_can_never_be_kept_are_not_painted_inline_to_find_out() {
        // Two orbits over each other whose periods never line up: the loop
        // cache can keep neither, which the document alone says. A surface
        // that renders away then pipes every frame, rather than painting
        // one on the frame's thread each time the cache would try again.
        let mut h = host();
        h.set_refresh_rate(60_000);
        send(
            &mut h,
            &[("a", "doc"), ("s", "x")],
            b"<style>body{margin:0;background:#123}\
              @keyframes r{to{transform:rotate(360deg)}}\
              b{position:absolute;left:20px;top:20px;width:30px;height:8px;background:#6c6}</style>\
              <b style='animation:r 997ms linear infinite'></b>\
              <b style='animation:r 1009ms linear infinite'></b>",
        );
        send(
            &mut h,
            &[("a", "place"), ("s", "x"), ("c", "10"), ("r", "4")],
            b"",
        );
        sizes(&mut h);
        let fi = h.frame_interval();
        let mut t = std::time::Instant::now() + Duration::from_secs(3600);
        // Ten seconds, slow: every frame renders away. Without knowing,
        // the cache would try at 0, 1, 3 and 7 s.
        for _ in 0..600 {
            t += fi;
            h.costs.insert("x".into(), Duration::from_secs(1));
            h.animate(t);
            sizes(&mut h);
            h.home_all();
        }
        let s = &h.surfaces["x"];
        assert!(s.pipes_sent() > 500, "{} piped", s.pipes_sent());
        assert_eq!(s.inline_paints, 0);
    }

    /// The embedder may need the frame of a new placement while the
    /// synchronized update that has it is open. The rest of the update
    /// comes when it is over, as one.
    #[test]
    fn an_open_update_draws_only_what_has_no_frame() {
        let mut h = host();
        h.config.away = None;
        let doc = |h: &mut Host, name: &str| {
            let html = b"<body style='margin:0;background:#123'><p id=p>a</p></body>";
            send(h, &[("a", "doc"), ("s", name)], html);
        };
        let place = |h: &mut Host, name: &str, rows: &str| {
            send(
                h,
                &[("a", "place"), ("s", name), ("c", "10"), ("r", rows)],
                b"",
            );
        };
        let names = |h: &mut Host| -> Vec<String> {
            let mut out: Vec<_> = sizes(h).into_iter().map(|(n, ..)| n).collect();
            out.sort();
            out
        };
        for (name, rows) in [("x", "5"), ("y", "5")] {
            doc(&mut h, name);
            place(&mut h, name, rows);
        }
        assert_eq!(names(&mut h), ["x", "y"]);
        h.set_updating(true);
        let ops = serde_json::json!({"ops": [{"op": "text", "t": "p", "v": "b"}]});
        let ops = rmp_serde::to_vec_named(&ops).unwrap();
        send(&mut h, &[("a", "delta"), ("s", "x")], &ops);
        doc(&mut h, "z");
        place(&mut h, "z", "5");
        place(&mut h, "y", "4");
        assert_eq!(names(&mut h), ["y", "z"]);
        assert_eq!(names(&mut h), [""; 0]);
        assert!(h.has_dirty(), "the update left something to draw");
        h.set_updating(false);
        assert_eq!(names(&mut h), ["x"]);
    }

    /// As the stream hands a command over: through the inlet, which notes
    /// the surfaces that an open update names.
    fn feed(h: &mut Host, pairs: &[(&str, &str)], payload: &[u8]) {
        let control: hotty::Control = pairs.iter().copied().collect();
        let framed = hotty::encode(&control, payload);
        for body in framed.split("\x1b\\").filter(|b| !b.is_empty()) {
            let body = body.strip_prefix("\x1b]7279;").unwrap().as_bytes();
            let m = h.inlet.lock().feed(body);
            if let Some(m) = m
                && !h.queue_if_away(&m)
            {
                h.handle(&m);
            }
        }
    }

    /// Three surfaces placed and drawn, `x` slow: it renders away, piped.
    fn three() -> Host {
        let mut h = host();
        for name in ["x", "y", "z"] {
            let pairs = [("a", "doc"), ("s", name)];
            send(
                &mut h,
                &pairs,
                b"<body style='margin:0'><p id=p>a</p></body>",
            );
            let pairs = [("a", "place"), ("s", name), ("c", "20"), ("r", "5")];
            send(&mut h, &pairs, b"");
        }
        sizes(&mut h);
        h.surfaces.get_mut("x").unwrap().pipe_always = true;
        h.costs.insert("x".into(), Duration::from_secs(1));
        h
    }

    /// `x`'s next render goes away.
    fn slow(h: &mut Host) {
        h.costs.insert("x".into(), Duration::from_secs(1));
    }

    fn text(h: &mut Host, name: &str, v: &str) {
        let ops = serde_json::json!({"ops": [{"op": "text", "t": "p", "v": v}]});
        let ops = rmp_serde::to_vec_named(&ops).unwrap();
        feed(h, &[("a", "delta"), ("s", name)], &ops);
    }

    fn owed(h: &mut Host) -> Option<u64> {
        h.update_owed(0).map(|(n, _)| n)
    }

    /// An update begins that changes a layout: noted as the host notes it
    /// when it handles a command that moves a surface (`Inlet::moved`).
    /// What follows is waited for with it.
    fn layout_update(h: &mut Host) {
        let mut inlet = h.inlet.lock();
        inlet.set_updating(true);
        inlet.moved();
    }

    /// Whether a frame of `x` is still to reach the embedder: one to
    /// draw, one on the way, or one that is home and not handed over.
    fn to_come(h: &Host) -> bool {
        let Some(s) = h.surfaces.get("x") else {
            return true;
        };
        s.dirty
            || s.pipe_pending()
            || h.inlet.lock().holds("x")
            || h.ready.iter().any(|(n, d)| n == "x" && d.is_some())
    }

    /// Renders until `x`'s frame is whole: what `update_owed` said before
    /// each render, a value once, with the frames of `x` that the
    /// embedder had by then. `whole`: only updates change `x`, so nothing
    /// is owed only when nothing is to come.
    fn settle_frames(h: &mut Host, whole: bool) -> Vec<(Option<u64>, usize)> {
        let (mut said, mut frames) = (Vec::new(), 0);
        for _ in 0..4000 {
            h.home_all();
            let now = (owed(h), frames);
            if said.last().map(|(o, _)| o) != Some(&now.0) {
                said.push(now);
            }
            if whole && now.0.is_none() {
                assert!(!to_come(h), "nothing is owed, and a frame is to come");
            }
            if !to_come(h) {
                return said;
            }
            // One frame at a time: the next is asked for when the last
            // is in. Each render measures the cost anew.
            let s = &h.surfaces["x"];
            if s.pipe_pending() && !s.pipe_done() && h.ready.is_empty() {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            slow(h);
            frames += sizes(h).iter().filter(|(n, ..)| n == "x").count();
        }
        panic!("x's frame never came");
    }

    fn settle(h: &mut Host) -> Vec<Option<u64>> {
        let said = settle_frames(h, false);
        said.into_iter().map(|(o, _)| o).collect()
    }

    /// SPEC §6.3: no state from inside an update is shown, so the terminal
    /// holds its picture from the update's end until the surfaces it
    /// changed have drawn. `update_owed` tells it how long that is: for a
    /// surface whose frame comes later from the raster thread, until that
    /// frame is in, not until the render that asked for it returns.
    #[test]
    fn an_update_is_owed_until_its_surfaces_frames_are_in() {
        let mut h = three();
        assert_eq!(owed(&mut h), None);
        // A surface nobody sees is not waited for, and nor is one that is
        // dirty for a reason of its own.
        h.set_seen("z", false);
        layout_update(&mut h);
        text(&mut h, "z", "b");
        assert_eq!(owed(&mut h), None, "the update is still open");
        assert_eq!(h.inlet.lock().set_updating(false), 1);
        h.surfaces.get_mut("y").unwrap().set_dirty();
        assert!(h.surfaces["z"].dirty && h.surfaces["y"].dirty);
        assert_eq!(owed(&mut h), None);
        // A delta outside an update is not waited for either.
        text(&mut h, "x", "b");
        assert_eq!(owed(&mut h), None);
        assert_eq!(settle(&mut h), [None]);

        layout_update(&mut h);
        text(&mut h, "x", "c");
        assert_eq!(h.inlet.lock().set_updating(false), 2);
        assert_eq!(owed(&mut h), Some(2));
        // The render that asks for the frame returns without it.
        slow(&mut h);
        sizes(&mut h);
        assert_eq!(owed(&mut h), Some(2), "x's frame is not in yet");
        assert_eq!(settle(&mut h), [Some(2), None]);
        // An update that the terminal stopped waiting for is not owed.
        layout_update(&mut h);
        text(&mut h, "x", "d");
        assert_eq!(h.inlet.lock().set_updating(false), 3);
        assert_eq!(owed(&mut h), Some(3));
        assert_eq!(h.update_owed(3), None);
        assert_eq!(owed(&mut h), None);
    }

    /// A program may end the next update before the last one's frame is
    /// in. Each is owed until a frame of its own state came: the first
    /// one's frame is not held back for the second, so the screen goes on
    /// changing.
    #[test]
    fn updates_that_follow_one_another_come_in_one_by_one() {
        let mut h = three();
        layout_update(&mut h);
        text(&mut h, "x", "b");
        assert_eq!(h.inlet.lock().set_updating(false), 1);
        sizes(&mut h);
        assert!(h.away.contains_key("x"), "x renders away");
        // The next update's delta waits in the inlet for it.
        layout_update(&mut h);
        text(&mut h, "x", "c");
        assert_eq!(h.inlet.lock().set_updating(false), 2);
        assert_eq!(owed(&mut h), Some(1));
        // The first one's frame comes home with the second's render, and
        // is owed until the embedder has it. Whether the second is then
        // seen owed alone depends on how soon its own frame is in.
        let said = settle_frames(&mut h, true);
        assert_eq!(said.first(), Some(&(Some(1), 0)), "{said:?}");
        assert_eq!(said.last(), Some(&(None, 2)), "{said:?}");
        assert!(
            said.iter().all(|(o, f)| *o != Some(2) || *f == 1),
            "{said:?}"
        );
    }

    /// A surface that renders on its own thread and paints there, as one
    /// with a CSS animation does, comes home with its frame, which goes
    /// out with the next render. An input may bring it home before. The
    /// update is owed until the embedder has the frame, as `has_dirty`
    /// says there is something to render until then.
    #[test]
    fn an_update_is_owed_until_the_frame_that_came_home_is_handed_over() {
        let mut h = three();
        let x = h.surfaces.get_mut("x").unwrap();
        (x.pipe_always, x.pipe_never) = (false, true);
        layout_update(&mut h);
        text(&mut h, "x", "b");
        assert_eq!(h.inlet.lock().set_updating(false), 1);
        slow(&mut h);
        assert!(sizes(&mut h).is_empty());
        assert!(h.away.contains_key("x"), "x renders away");
        assert_eq!(owed(&mut h), Some(1));
        h.home("x");
        let x = &h.surfaces["x"];
        assert!(!x.dirty && !x.pipe_pending() && h.has_dirty());
        assert_eq!(owed(&mut h), Some(1), "the frame is home, not handed over");
        let out = sizes(&mut h);
        assert_eq!(out.iter().filter(|(n, ..)| n == "x").count(), 1);
        assert_eq!(owed(&mut h), None);
    }

    /// An update that changes a layout, with one delta for `name`: its
    /// number.
    fn update(h: &mut Host, name: &str, v: &str) -> u64 {
        layout_update(h);
        text(h, name, v);
        h.inlet.lock().set_updating(false)
    }

    /// `x` paints where it renders, away: it comes home with its frame.
    fn three_unpiped() -> Host {
        let mut h = three();
        let x = h.surfaces.get_mut("x").unwrap();
        (x.pipe_always, x.pipe_never) = (false, true);
        h
    }

    /// The first update's frame is with the embedder, and `x` is away
    /// again with the second one's delta: how many frames of `x` went
    /// out. Nothing asked what is owed meanwhile, so both updates are
    /// still noted.
    fn first_out_second_away(h: &mut Host) {
        assert_eq!(update(h, "x", "b"), 1);
        slow(h);
        assert!(sizes(h).is_empty());
        assert!(h.away.contains_key("x"), "x renders away");
        // The second one ends while the first one's frame is made: its
        // delta waits at the inlet for `x`.
        assert_eq!(update(h, "x", "c"), 2);
        assert!(h.inlet.lock().holds("x"));
        h.home("x");
        slow(h);
        let out = sizes(h);
        assert_eq!(out.iter().filter(|(n, ..)| n == "x").count(), 1);
        assert!(h.away.contains_key("x"), "x renders away again");
    }

    /// A surface that is slow to draw renders on a thread of its own, and
    /// a program that changes it with every frame has it away again as
    /// soon as its last frame is out. The update whose frame the embedder
    /// has is over then: only the next one, whose frame is under way, is
    /// owed. Otherwise an update is let go only when its surface is home
    /// with nothing to do, which under a steady stream never comes.
    #[test]
    fn an_update_whose_frame_is_out_is_not_owed_while_its_surface_is_away_again() {
        let mut h = three_unpiped();
        first_out_second_away(&mut h);
        assert_eq!(owed(&mut h), Some(2));
        h.home("x");
        assert_eq!(owed(&mut h), Some(2), "the frame is home, not handed over");
        assert_eq!(sizes(&mut h).iter().filter(|(n, ..)| n == "x").count(), 1);
        assert_eq!(owed(&mut h), None);
    }

    /// The next update's frame is home and waits for the render that
    /// hands it over: that update is owed, the one before it is not.
    #[test]
    fn a_frame_that_is_home_keeps_its_own_update_owed_and_no_older_one() {
        let mut h = three_unpiped();
        first_out_second_away(&mut h);
        h.home("x");
        assert!(h.ready.iter().any(|(n, d)| n == "x" && d.is_some()));
        assert_eq!(owed(&mut h), Some(2));
    }

    /// A delta of the next update that waits at the inlet for the host's
    /// next call keeps no older update owed, and is waited for once its
    /// own update ends.
    #[test]
    fn deltas_held_for_the_next_update_keep_no_older_one_owed() {
        let mut h = three_unpiped();
        assert_eq!(update(&mut h, "x", "b"), 1);
        slow(&mut h);
        assert!(sizes(&mut h).is_empty());
        h.home("x");
        assert_eq!(sizes(&mut h).iter().filter(|(n, ..)| n == "x").count(), 1);
        // The stream thread takes the next update's delta meanwhile.
        let ops = serde_json::json!({"ops": [{"op": "text", "t": "p", "v": "c"}]});
        let ops = rmp_serde::to_vec_named(&ops).unwrap();
        let control: hotty::Control = [("a", "delta"), ("s", "x")].into_iter().collect();
        let framed = hotty::encode(&control, &ops);
        layout_update(&mut h);
        for body in framed.split("\x1b\\").filter(|b| !b.is_empty()) {
            let body = body.strip_prefix("\x1b]7279;").unwrap().as_bytes();
            assert!(h.inlet.lock().take(body));
        }
        assert!(h.inlet.lock().holds("x"));
        assert_eq!(owed(&mut h), None, "the first one's frame is out");
        assert_eq!(h.inlet.lock().set_updating(false), 2);
        assert_eq!(owed(&mut h), Some(2));
        assert_eq!(settle(&mut h), [Some(2), None]);
    }

    /// Updates that end faster than their surface draws, one with every
    /// frame it gives: each is let go with the frame that shows it, and
    /// only the one whose frame is under way is owed.
    #[test]
    fn a_stream_of_updates_faster_than_the_render_lets_each_go_with_its_frame() {
        let mut h = three_unpiped();
        assert_eq!(update(&mut h, "x", "1"), 1);
        slow(&mut h);
        assert!(sizes(&mut h).is_empty());
        let mut frames = 0;
        for k in 2..=12 {
            assert!(h.away.contains_key("x"), "x renders away");
            assert_eq!(update(&mut h, "x", &k.to_string()), k);
            h.home("x");
            slow(&mut h);
            frames += sizes(&mut h).iter().filter(|(n, ..)| n == "x").count();
            assert_eq!(frames as u64, k - 1);
            assert_eq!(owed(&mut h), Some(k), "after {frames} frame(s)");
        }
        h.home("x");
        assert_eq!(sizes(&mut h).iter().filter(|(n, ..)| n == "x").count(), 1);
        assert_eq!(owed(&mut h), None);
    }

    /// Only an update that changes a layout is waited for. A program
    /// that types sends its cells in an update with whatever else it
    /// changed, and they must not wait for a slow surface's paint: what
    /// changed content alone is shown as it comes.
    #[test]
    fn an_update_of_content_alone_is_never_owed() {
        let mut h = three();
        h.inlet.lock().set_updating(true);
        text(&mut h, "x", "b");
        text(&mut h, "y", "b");
        assert_eq!(h.inlet.lock().set_updating(false), 1);
        assert!(h.surfaces["x"].dirty && h.surfaces["y"].dirty);
        // Nor does it raise the cells' mark: only an update that is
        // waited for does, and a stage's plan raises its own.
        let mark = h.cells_mark;
        assert_eq!(owed(&mut h), None);
        assert_eq!(h.cells_mark, mark);
        slow(&mut h);
        sizes(&mut h);
        assert!(h.away.contains_key("x"), "x renders away");
        assert_eq!(owed(&mut h), None);
        // A document sent again changes no layout either.
        h.home_all();
        h.inlet.lock().set_updating(true);
        let doc = [("a", "doc"), ("s", "y")];
        feed(&mut h, &doc, b"<body style='margin:0'><p id=p>c</p></body>");
        assert_eq!(h.inlet.lock().set_updating(false), 2);
        assert_eq!(owed(&mut h), None);
        // Nor does a detach: the surface stays where it is, and what
        // `:disabled` restyles is content.
        h.inlet.lock().set_updating(true);
        feed(&mut h, &[("a", "detach"), ("s", "y")], b"");
        assert_eq!(h.inlet.lock().set_updating(false), 3);
        assert_eq!(owed(&mut h), None);
    }

    /// A program may place all that it shows again with every frame. A
    /// placement that says what the surface has already changes no
    /// layout, and the update is not waited for.
    #[test]
    fn a_placement_that_changes_nothing_holds_no_update() {
        let mut h = three();
        h.inlet.lock().set_updating(true);
        let same = [("a", "place"), ("s", "x"), ("c", "20"), ("r", "5")];
        feed(&mut h, &same, b"");
        text(&mut h, "x", "b");
        assert_eq!(h.inlet.lock().set_updating(false), 1);
        assert!(h.surfaces["x"].dirty);
        assert_eq!(owed(&mut h), None);
        // At another cell it moves the surface.
        h.inlet.lock().set_updating(true);
        h.set_cursor(3, 1);
        feed(&mut h, &same, b"");
        assert_eq!(h.inlet.lock().set_updating(false), 2);
        assert_eq!(owed(&mut h), Some(2));
    }

    /// An update that places a surface is one picture with all that it
    /// changed: the delta for another surface in it is waited for too,
    /// or that one would show its old content beside the new layout.
    #[test]
    fn a_placement_holds_its_update_until_every_surface_in_it_is_out() {
        let mut h = three_unpiped();
        h.inlet.lock().set_updating(true);
        let wider = [("a", "place"), ("s", "y"), ("c", "21"), ("r", "5")];
        feed(&mut h, &wider, b"");
        text(&mut h, "x", "b");
        assert_eq!(h.inlet.lock().set_updating(false), 1);
        assert_eq!(owed(&mut h), Some(1));
        slow(&mut h);
        let out = sizes(&mut h);
        assert!(out.iter().any(|(n, w, _)| n == "y" && *w == 210), "{out:?}");
        assert!(h.away.contains_key("x"), "x renders away");
        assert_eq!(owed(&mut h), Some(1), "y is out, x is not");
        h.home("x");
        assert_eq!(sizes(&mut h).iter().filter(|(n, ..)| n == "x").count(), 1);
        assert_eq!(owed(&mut h), None);
    }

    /// A surface that goes is a change of layout as well: hidden or
    /// deleted, if it was placed.
    #[test]
    fn a_surface_that_goes_holds_its_update_for_the_others_in_it() {
        for gone in ["hide", "del"] {
            let mut h = three_unpiped();
            h.inlet.lock().set_updating(true);
            feed(&mut h, &[("a", gone), ("s", "z")], b"");
            text(&mut h, "x", "b");
            assert_eq!(h.inlet.lock().set_updating(false), 1);
            assert_eq!(owed(&mut h), Some(1), "{gone}");
            slow(&mut h);
            sizes(&mut h);
            assert_eq!(owed(&mut h), Some(1), "{gone}: x is away");
            assert_eq!(settle(&mut h).first(), Some(&Some(1)), "{gone}");
            assert_eq!(owed(&mut h), None, "{gone}");
            // Hidden already, it changes nothing a second time.
            if gone == "hide" {
                h.inlet.lock().set_updating(true);
                feed(&mut h, &[("a", gone), ("s", "z")], b"");
                text(&mut h, "x", "c");
                assert_eq!(h.inlet.lock().set_updating(false), 2);
                assert_eq!(owed(&mut h), None, "{gone} again");
            }
        }
    }

    /// Each update is judged by itself: content first, then a layout.
    #[test]
    fn an_update_of_content_before_one_of_layout_is_not_owed_with_it() {
        let mut h = three_unpiped();
        h.inlet.lock().set_updating(true);
        text(&mut h, "x", "b");
        assert_eq!(h.inlet.lock().set_updating(false), 1);
        h.inlet.lock().set_updating(true);
        let wider = [("a", "place"), ("s", "y"), ("c", "21"), ("r", "5")];
        feed(&mut h, &wider, b"");
        text(&mut h, "x", "c");
        assert_eq!(h.inlet.lock().set_updating(false), 2);
        assert_eq!(owed(&mut h), Some(2));
        assert_eq!(settle(&mut h), [Some(2), None]);
    }

    /// The embedder's stream thread feeds the inlet while a render has
    /// the host. A delta and its update's end may come between the
    /// render's two looks at the inlet, for the deltas and for the
    /// updates that ended. The update is then owed until a frame with
    /// that delta is in: not until the frame that the same render asked
    /// for without it.
    #[test]
    fn an_update_that_ends_while_a_render_reads_the_inlet_waits_for_its_delta() {
        let mut h = three();
        // `x` is to draw already, so this render asks for a frame of it.
        text(&mut h, "x", "b");
        let ops = serde_json::json!({"ops": [{"op": "text", "t": "p", "v": "c"}]});
        let ops = rmp_serde::to_vec_named(&ops).unwrap();
        let control: hotty::Control = [("a", "delta"), ("s", "x")].into_iter().collect();
        let framed = hotty::encode(&control, &ops);
        h.meanwhile = Some(Box::new(move |inlet| {
            inlet.set_updating(true);
            inlet.moved();
            for body in framed.split("\x1b\\").filter(|b| !b.is_empty()) {
                assert!(inlet.take(body.strip_prefix("\x1b]7279;").unwrap().as_bytes()));
            }
            assert_eq!(inlet.set_updating(false), 1);
        }));
        slow(&mut h);
        sizes(&mut h);
        assert!(h.away.contains_key("x"), "x renders away");
        assert_eq!(owed(&mut h), Some(1));
        let said = settle_frames(&mut h, true);
        assert_eq!(said.first().map(|(o, _)| *o), Some(Some(1)));
        assert_eq!(said.last().map(|(o, _)| *o), Some(None));
    }

    #[test]
    fn a_piped_surface_draws_what_a_plain_one_does() {
        let doc: &[u8] = b"<body style='margin:0;background:#123'>\
            <p id=p style='color:#fff;font:20px sans-serif;margin:0'>a</p>\
            <div id=d style='width:40px;height:30px;background:#f80;border-radius:8px;\
            box-shadow:0 0 6px #0f0'></div></body>";
        let (mut a, mut b) = (host(), host());
        // The reference: every frame drawn where it is asked for.
        a.config.away = None;
        for h in [&mut a, &mut b] {
            send(h, &[("a", "doc"), ("s", "x")], doc);
            send(
                h,
                &[("a", "place"), ("s", "x"), ("c", "20"), ("r", "5")],
                b"",
            );
            sizes(h);
        }
        // Slow: it renders away, piped.
        b.surfaces.get_mut("x").unwrap().pipe_always = true;
        for (text, width) in [("b", 60), ("cc dd", 90), ("e", 20), ("f", 20)] {
            let ops = rmp_serde::to_vec_named(&serde_json::json!({"ops": [
                {"op": "text", "t": "p", "v": text},
                {"op": "attr", "t": "d", "k": "style", "v": format!(
                    "width:{width}px;height:30px;background:#f80;border-radius:8px;box-shadow:0 0 6px #0f0")},
            ]}))
            .unwrap();
            b.costs.insert("x".into(), Duration::from_secs(1));
            for h in [&mut a, &mut b] {
                send(h, &[("a", "delta"), ("s", "x")], &ops);
                sizes(h);
            }
            b.home_all();
        }
        // Home and fast again: the frame the raster thread has is taken,
        // and nothing is left to draw.
        b.costs.insert("x".into(), Duration::ZERO);
        b.home_all();
        assert!(b.surfaces["x"].pipes_sent() > 0, "nothing piped");
        for _ in 0..1000 {
            let s = &b.surfaces["x"];
            if !s.pipe_pending() && !s.dirty {
                break;
            }
            if s.dirty || s.pipe_done() {
                sizes(&mut b);
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        assert!(!b.surfaces["x"].pipe_pending());
        let (fa, fb) = (a.frame("x").unwrap(), b.frame("x").unwrap());
        assert_eq!((fa.width, fa.height), (fb.width, fb.height));
        assert!(fa.rgba == fb.rgba, "the piped frame differs");
    }

    #[test]
    fn many_sprites_piped_draw_what_a_plain_surface_does() {
        // Glowing sprites, moved a little each frame: many rectangles,
        // drawn from one recording, a render each or one for all.
        let mut doc = String::from(
            "<style>body{margin:0;background:#123}\
             .s{position:absolute;left:0;top:0;width:12px;height:12px;border-radius:50%;\
             background:#fc6;box-shadow:0 0 6px #fc6;transform:var(--t,translate(-40px,-40px))}\
             </style>",
        );
        for i in 0..16 {
            doc.push_str(&format!("<b id=s{i} class=s></b>"));
        }
        for union in [false, true] {
            let (mut a, mut b) = (host(), host());
            // The reference: every frame drawn where it is asked for.
            a.config.away = None;
            for h in [&mut a, &mut b] {
                send(h, &[("a", "doc"), ("s", "x")], doc.as_bytes());
                send(
                    h,
                    &[("a", "place"), ("s", "x"), ("c", "120"), ("r", "20")],
                    b"",
                );
                sizes(h);
                h.surfaces.get_mut("x").unwrap().union = Some(union);
            }
            // Slow: it renders away, piped.
            b.surfaces.get_mut("x").unwrap().pipe_always = true;
            for f in 0..6 {
                let ops: Vec<_> = (0..16)
                    .map(|i| {
                        let a = i as f64 + f as f64 * 0.6;
                        let (x, y) = (
                            20.0 + i as f64 * 36.0 + 8.0 * a.cos(),
                            100.0 + 60.0 * a.sin(),
                        );
                        serde_json::json!({"op": "var", "t": format!("s{i}"), "k": "t",
                            "v": format!("translate({x:.1}px, {y:.1}px)")})
                    })
                    .collect();
                let ops = rmp_serde::to_vec_named(&serde_json::json!({ "ops": ops })).unwrap();
                b.costs.insert("x".into(), Duration::from_secs(1));
                for h in [&mut a, &mut b] {
                    send(h, &[("a", "delta"), ("s", "x")], &ops);
                    sizes(h);
                }
                b.home_all();
                b.costs.insert("x".into(), Duration::ZERO);
                b.home_all();
                for _ in 0..1000 {
                    let s = &b.surfaces["x"];
                    if !s.pipe_pending() && !s.dirty {
                        break;
                    }
                    if s.dirty || s.pipe_done() {
                        sizes(&mut b);
                    } else {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                assert!(!b.surfaces["x"].pipe_pending());
                let (fa, fb) = (a.frame("x").unwrap(), b.frame("x").unwrap());
                assert_eq!((fa.width, fa.height), (fb.width, fb.height));
                assert!(
                    fa.rgba == fb.rgba,
                    "union {union}, frame {f}: the piped frame differs"
                );
            }
            let s = &b.surfaces["x"];
            assert!(s.pipes_sent() > 0, "nothing piped");
            assert_eq!(
                s.union_paints > 0,
                union,
                "union {union}: drawn in one render"
            );
            assert!(
                s.shared_paints > 0,
                "union {union}: not drawn from one recording"
            );
        }
    }

    #[test]
    fn a_delta_waits_for_a_surface_away_and_applies_when_it_is_back() {
        let mut h = host();
        send(
            &mut h,
            &[("a", "doc"), ("s", "x")],
            b"<body style='margin:0'><p id=p>a</p></body>",
        );
        send(
            &mut h,
            &[("a", "place"), ("s", "x"), ("c", "10"), ("r", "5")],
            b"",
        );
        sizes(&mut h);
        h.costs.insert("x".into(), Duration::from_secs(1));
        h.surfaces.get_mut("x").unwrap().set_dirty();
        sizes(&mut h);
        assert!(h.away.contains_key("x"));
        let ops = rmp_serde::to_vec_named(&serde_json::json!({
            "ops": [{"op": "text", "t": "p", "v": "b"}]
        }))
        .unwrap();
        send(&mut h, &[("a", "delta"), ("s", "x")], &ops);
        assert_eq!(h.inlet.lock().queued("x"), Some(1));
        h.home_all();
        assert_eq!(h.text_rows("x").concat().trim(), "b");
    }

    /// A paced surface rendering away keeps every move of a precise drag,
    /// with its device time, and sends them all once it is back.
    #[test]
    fn a_paced_surface_away_keeps_every_move_of_a_precise_drag() {
        let mut h = host();
        send(
            &mut h,
            &[("a", "doc"), ("s", "x"), ("q", "2")],
            b"<body style='margin:0'><div id=c data-on='drag path' data-steps='200 80' style='width:200px;height:80px'></div></body>",
        );
        send(
            &mut h,
            &[
                ("a", "place"),
                ("s", "x"),
                ("c", "20"),
                ("r", "4"),
                ("pace", "1"),
                ("q", "2"),
            ],
            b"",
        );
        sizes(&mut h);
        let at = |h: &mut Host, phase, x: f32, time: u32| {
            let p = PointerInput {
                phase,
                x,
                y: 40.0,
                time: Some(time),
                ..Default::default()
            };
            let fx = h.input(Some("x"), &p).effects;
            h.pace(fx)
        };
        at(&mut h, Phase::Move, 10.0, 1000);
        at(&mut h, Phase::Down, 10.0, 1000);
        at(&mut h, Phase::Move, 20.0, 1001);
        h.costs.insert("x".into(), Duration::from_secs(1));
        h.surfaces.get_mut("x").unwrap().set_dirty();
        sizes(&mut h);
        assert!(h.away.contains_key("x"));
        for k in 0..20u32 {
            let p = PointerInput {
                phase: Phase::Move,
                x: 21.0 + k as f32,
                y: 40.0,
                time: Some(1002 + k),
                ..Default::default()
            };
            assert!(h.move_if_away("x", &p));
        }
        h.home_all();
        // The program answers its dragstart: what was held goes out, every
        // point in it.
        let fx = h.handle(&Message::new(
            [("a", "ready"), ("s", "x"), ("ack", "1"), ("q", "2")]
                .into_iter()
                .collect(),
            Vec::new(),
        ));
        let out = h.pace(fx);
        let mut pts = Vec::new();
        let mut sp = hotty::host::Splitter::with_max(MAX_COMMAND_BYTES);
        for e in &out {
            if let Effect::Reply(b) = e {
                sp.feed(b, &mut |o| {
                    if let hotty::host::Output::Command(c) = o
                        && c.get("e") == Some("drag")
                    {
                        let v: serde_json::Value = rmp_serde::from_slice(&c.payload).unwrap();
                        pts.extend(v["pts"].as_array().cloned().unwrap_or_default());
                    }
                });
            }
        }
        let ts: Vec<i64> = pts.iter().map(|p| p[2].as_i64().unwrap()).collect();
        // The step before it went away, then the twenty while it was.
        assert_eq!(ts, (1..22).collect::<Vec<i64>>());
    }

    /// A finger dragging on a surface rendering away waits for it there,
    /// as the mouse does: its latest move is kept and goes once it is
    /// back. A finger the surface doesn't drag isn't kept.
    #[test]
    fn a_dragging_finger_waits_for_a_surface_away() {
        let mut h = host();
        send(
            &mut h,
            &[("a", "doc"), ("s", "x"), ("q", "2")],
            b"<body style='margin:0'><div id=c data-on='drag' style='touch-action:none;width:200px;height:80px'></div></body>",
        );
        send(
            &mut h,
            &[
                ("a", "place"),
                ("s", "x"),
                ("c", "20"),
                ("r", "4"),
                ("q", "2"),
            ],
            b"",
        );
        sizes(&mut h);
        let finger = |id: u64, phase: Phase, x: f32| PointerInput {
            device: Device::Touch,
            id,
            phase,
            x,
            y: 40.0,
            ..Default::default()
        };
        h.input(Some("x"), &finger(7, Phase::Down, 10.0));
        let o = h.input(Some("x"), &finger(7, Phase::Move, 60.0));
        assert_eq!(o.touch, Touch::Surface);
        h.costs.insert("x".into(), Duration::from_secs(1));
        h.surfaces.get_mut("x").unwrap().set_dirty();
        sizes(&mut h);
        assert!(h.away.contains_key("x"));
        for x in [70.0, 80.0, 90.0] {
            assert!(h.move_if_away("x", &finger(7, Phase::Move, x)));
        }
        assert!(!h.move_if_away("x", &finger(8, Phase::Move, 50.0)));
        let mouse = PointerInput {
            phase: Phase::Move,
            x: 30.0,
            y: 40.0,
            ..Default::default()
        };
        assert!(h.move_if_away("x", &mouse));
        let kept: Vec<(u64, f32)> = h.away["x"]
            .queued
            .iter()
            .filter_map(|q| match q {
                Queued::Move(p, ..) => Some((p.id, p.x)),
                Queued::Wheel(_) => None,
            })
            .collect();
        assert_eq!(kept, [(7, 90.0), (0, 30.0)]);
        h.home_all();
        let f = h.fingers.iter().find(|f| f.id == 7).unwrap();
        assert_eq!(f.at, (90.0, 40.0));
    }

    /// A delta of `var` ops: (element, property, value), with `q`.
    fn vars(q: Option<&str>, sets: &[(&str, &str, &str)]) -> Message {
        let ops: Vec<_> = sets
            .iter()
            .map(|(t, k, v)| serde_json::json!({"op": "var", "t": t, "k": k, "v": v}))
            .collect();
        let body = rmp_serde::to_vec_named(&serde_json::json!({ "ops": ops })).unwrap();
        let mut pairs = vec![("a", "delta"), ("s", "x")];
        if let Some(q) = q {
            pairs.push(("q", q));
        }
        Message::new(pairs.into_iter().collect(), body)
    }

    /// Element `id`'s size, after a render, as a multiple of a pixel.
    fn size_of(h: &mut Host, id: &str) -> (f32, f32) {
        h.render_dirty(&mut |_, _, _| {});
        // A slow render (a debug build) goes away: its surface with it.
        h.home_all();
        let (w, hh) = h.surfaces["x"].size_of(id);
        let px = h.surfaces["x"].size_of("px").0;
        (w / px, hh / px)
    }

    fn two_dots() -> Host {
        let mut h = host();
        send(
            &mut h,
            &[("a", "doc"), ("s", "x")],
            b"<style>b { display: block; width: calc(var(--t, 0) * 1px); \
              height: calc(var(--w, 0) * 1px) }</style>\
              <body style='margin:0'><b id=a></b><b id=b></b><i id=px \
              style='display:block;width:1px'></i></body>",
        );
        send(
            &mut h,
            &[("a", "place"), ("s", "x"), ("c", "10"), ("r", "5")],
            b"",
        );
        sizes(&mut h);
        h.home_all();
        h
    }

    #[test]
    fn deltas_that_only_set_properties_apply_once_each_to_its_last_value() {
        let mut h = two_dots();
        let fx = h.commands(vec![
            vars(Some("2"), &[("a", "t", "1"), ("b", "t", "1")]),
            vars(None, &[("a", "t", "2")]),
            vars(Some("1"), &[("a", "t", "3"), ("a", "w", "9")]),
        ]);
        assert!(fx.is_empty());
        assert_eq!(size_of(&mut h, "a"), (3.0, 9.0));
        assert_eq!(size_of(&mut h, "b"), (1.0, 0.0));
    }

    #[test]
    fn a_delta_that_can_answer_is_not_joined() {
        let mut h = two_dots();
        // A missing element: its error still goes out, after the delta
        // before it applied.
        let fx = h.commands(vec![
            vars(None, &[("a", "t", "1")]),
            vars(None, &[("gone", "t", "2")]),
            vars(Some("0"), &[("a", "t", "3")]),
        ]);
        let replies: Vec<String> = fx
            .iter()
            .filter_map(|e| match e {
                Effect::Reply(r) => Some(String::from_utf8_lossy(r).into_owned()),
                _ => None,
            })
            .collect();
        assert_eq!(replies.len(), 2, "{replies:?}");
        assert!(
            replies[0].contains("a=err") && replies[0].contains("re=delta:i=0"),
            "{replies:?}"
        );
        assert!(replies[1].contains("a=ok"), "{replies:?}");
        assert_eq!(size_of(&mut h, "a").0, 3.0);
    }

    #[test]
    fn a_delta_held_by_the_inlet_applies_at_the_next_render() {
        let mut h = host();
        send(
            &mut h,
            &[("a", "doc"), ("s", "x")],
            b"<body style='margin:0'><p id=p>a</p></body>",
        );
        send(
            &mut h,
            &[("a", "place"), ("s", "x"), ("c", "10"), ("r", "5")],
            b"",
        );
        sizes(&mut h);
        assert!(!h.has_dirty());
        let ops = rmp_serde::to_vec_named(&serde_json::json!({
            "ops": [{"op": "text", "t": "p", "v": "b"}]
        }))
        .unwrap();
        let control: hotty::Control = [("a", "delta"), ("s", "x")].into_iter().collect();
        let seq = hotty::encode(&control, &ops);
        let body = seq
            .strip_prefix("\x1b]7279;")
            .and_then(|s| s.strip_suffix("\x1b\\"))
            .unwrap();
        assert!(h.inlet.lock().take(body.as_bytes()));
        assert!(h.has_dirty());
        sizes(&mut h);
        h.home_all();
        assert_eq!(h.text_rows("x").concat().trim(), "b");
    }

    /// The program answers while a paint has the host: the inlet takes the
    /// answer, and what it released goes out from there, once.
    #[test]
    fn an_answer_the_inlet_takes_releases_what_was_held_once() {
        let mut h = host();
        send(
            &mut h,
            &[("a", "doc"), ("s", "x"), ("q", "2")],
            b"<body style='margin:0'><div id=c data-on=drag data-steps='200 80' style='width:200px;height:80px'></div></body>",
        );
        send(
            &mut h,
            &[
                ("a", "place"),
                ("s", "x"),
                ("c", "20"),
                ("r", "4"),
                ("pace", "1"),
                ("q", "2"),
            ],
            b"",
        );
        sizes(&mut h);
        let drags = |fx: &[Effect]| {
            let mut xs = Vec::new();
            let mut sp = hotty::host::Splitter::with_max(MAX_COMMAND_BYTES);
            for e in fx {
                if let Effect::Reply(b) = e {
                    sp.feed(b, &mut |o| {
                        if let hotty::host::Output::Command(c) = o
                            && c.get("e") == Some("drag")
                        {
                            let v: serde_json::Value = rmp_serde::from_slice(&c.payload).unwrap();
                            xs.push(v["x"].as_i64().unwrap());
                        }
                    });
                }
            }
            xs
        };
        for (kind, x) in [
            (PointerKind::Move, 10.0),
            (PointerKind::Down, 10.0),
            (PointerKind::Move, 20.0),
            (PointerKind::Move, 30.0),
            (PointerKind::Move, 40.0),
        ] {
            let fx = h.pointer("x", kind, x, 40.0, Mods::default());
            h.pace(fx);
        }
        assert!(
            h.inlet
                .lock()
                .take(&body(&[("a", "ready"), ("s", "x"), ("ack", "1")], b""))
        );
        let out = h.inlet.lock().replies();
        assert_eq!(drags(&out), [40]);
        assert!(drags(&h.pace(Vec::new())).is_empty());
    }

    /// The OSC body of a command, as the inlet is fed it.
    fn body(pairs: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
        let control: hotty::Control = pairs.iter().copied().collect();
        let seq = hotty::encode(&control, payload);
        seq.strip_prefix("\x1b]7279;")
            .and_then(|s| s.strip_suffix("\x1b\\"))
            .unwrap()
            .as_bytes()
            .to_vec()
    }

    #[test]
    fn a_hide_held_by_the_inlet_waits_for_the_stream_thread() {
        let mut h = host();
        send(
            &mut h,
            &[("a", "doc"), ("s", "x")],
            b"<body style='margin:0'><p id=p>a</p></body>",
        );
        send(
            &mut h,
            &[("a", "place"), ("s", "x"), ("c", "10"), ("r", "5")],
            b"",
        );
        sizes(&mut h);
        h.take_events();
        let ops = rmp_serde::to_vec_named(&serde_json::json!({
            "ops": [{"op": "text", "t": "p", "v": "b"}]
        }))
        .unwrap();
        assert!(
            h.inlet
                .lock()
                .take(&body(&[("a", "delta"), ("s", "x")], &ops))
        );
        // Held, for the thread that fed it: it hands it over at once.
        assert!(
            !h.inlet
                .lock()
                .take(&body(&[("a", "hide"), ("s", "x")], b""))
        );
        // A render meanwhile applies the delta before it, and leaves it:
        // its effect is the terminal's, not the frame's events'.
        sizes(&mut h);
        h.home_all();
        assert_eq!(h.text_rows("x").concat().trim(), "b");
        assert!(
            !h.take_events()
                .iter()
                .any(|e| matches!(e, Effect::Hide { .. })),
            "the hide went out with the events"
        );
        assert!(!h.inlet.lock().has_deltas());
        // As `hotty_host_osc` with no body: the hide, with its effect.
        let held: Vec<Message> = h.inlet.lock().held.drain(..).collect();
        let fx = h.commands(held);
        assert!(
            fx.iter()
                .any(|e| matches!(e, Effect::Hide { surface } if surface == "x")),
            "{fx:?}"
        );
    }
}

/// Boxes a program moves with CSS transitions (transform, width, colour,
/// radius, opacity, box-shadow) repaint where they were and where they
/// are, their shadows included: every frame matches a full repaint.
#[cfg(test)]
mod transition_damage_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn cmd(pairs: &[(&str, &str)], payload: &str) -> Message {
        Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
    }

    const CARDS: usize = 8;

    const DOC: &str = "<style>
    body { margin: 0; background: #0e1119; }
    .card { position: absolute; left: 0; top: 0; padding: 14px 16px; border-radius: 8px; color: #fff;
      font: 600 14px sans-serif; box-shadow: 0 6px 20px rgba(0, 0, 0, .4);
      transition: transform .7s cubic-bezier(.2, .8, .2, 1), width .7s ease, background-color .7s ease,
        border-radius .7s ease, opacity .7s ease, box-shadow .7s ease; }
    .look0 { background-color: #3653d8; }
    .look1 { background-color: #d8365f; border-radius: 22px; }
    .look2 { background-color: #1f9e74; opacity: .7; }
    .look3 { background-color: #c98a12; border-radius: 2px; box-shadow: 0 0 30px rgba(255, 190, 40, .5); }
    .big { z-index: 2; }
    </style>";

    /// A small generator, so every run moves the cards the same way.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % 10_000) as f64 / 10_000.0
        }
    }

    fn card(r: &mut Rng) -> (String, String) {
        let big = r.next() < 0.33;
        let style = format!(
            "transform: translate({:.1}px, {:.1}px) scale({}); width: {:.0}px",
            20.0 + 640.0 * r.next(),
            20.0 + 360.0 * r.next(),
            if big { "1.25" } else { "1.00" },
            60.0 + 120.0 * r.next(),
        );
        let class = format!(
            "card look{}{}",
            (r.next() * 4.0) as u32 % 4,
            if big { " big" } else { "" }
        );
        (style, class)
    }

    /// Channels that differ between `fa` and `fb`; with `DUMP`
    /// set, both frames go there as PNGs when they differ.
    fn off(fa: &Frame, fb: &Frame) -> usize {
        let n = fa
            .rgba
            .iter()
            .zip(&fb.rgba)
            .filter(|(x, y)| x.abs_diff(**y) > 2)
            .count();
        if n > 0
            && let Ok(dir) = std::env::var("DUMP")
        {
            let k = std::fs::read_dir(&dir).map(|d| d.count()).unwrap_or(0);
            for (f, what) in [(fa, "partial"), (fb, "full")] {
                image::RgbaImage::from_raw(f.width, f.height, f.rgba.clone())
                    .unwrap()
                    .save(format!("{dir}/{k:03}-{what}.png"))
                    .unwrap();
            }
        }
        n
    }

    fn delta(id: &str, k: &str, v: &str) -> Message {
        let ops = rmp_serde::to_vec_named(
            &serde_json::json!({"ops": [{"op": "attr", "t": id, "k": k, "v": v}]}),
        )
        .unwrap();
        Message::new([("a", "delta"), ("s", "x")].into_iter().collect(), ops)
    }

    fn render(h: &mut Host) {
        h.render_dirty(&mut |_, _, _| {});
    }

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

    /// The pixels that each frame handed out says changed.
    fn handed(h: &mut Host) -> Vec<u64> {
        let mut px = Vec::new();
        h.render_dirty(&mut |_, f, d| {
            px.push(match d {
                Damage::Full => f.width as u64 * f.height as u64,
                Damage::Rects(rs) => rs.iter().map(|r| r.w as u64 * r.h as u64).sum(),
            })
        });
        px
    }

    fn ops(ops: serde_json::Value) -> Message {
        let body = rmp_serde::to_vec_named(&serde_json::json!({"ops": ops})).unwrap();
        Message::new([("a", "delta"), ("s", "x")].into_iter().collect(), body)
    }

    /// `x` with `html`, placed and drawn.
    fn shown(html: &str, scroll: &str) -> Host {
        let mut h = host();
        h.handle(&cmd(&[("a", "doc"), ("s", "x"), ("scroll", scroll)], html));
        h.handle(&cmd(
            &[("a", "place"), ("s", "x"), ("c", "90"), ("r", "26")],
            "",
        ));
        render(&mut h);
        render(&mut h);
        h
    }

    /// What `command` makes of `x`: how often it is resolved, whether it
    /// then waits for a frame, and the pixels of the frames handed out.
    fn costs(h: &mut Host, command: &Message) -> (u64, bool, Vec<u64>) {
        let before = h.surfaces["x"].asked().0;
        h.handle(command);
        let dirty = h.surfaces["x"].asked().1;
        let px = handed(h);
        (h.surfaces["x"].asked().0 - before, dirty, px)
    }

    const STILL: &str = "<style>body{margin:0} #big{height:400px;background:#234} \
        #dot{width:20px;height:20px;background:#f00} .on{outline:1px solid #fff}</style>\
        <div id=big class=on data-k=1 title=t><div id=dot></div><p id=p>a text</p>\
        <input id=i value=v><textarea id=ta>v</textarea></div>";

    /// An op that sets what is there already changes nothing: its surface
    /// is not resolved for it, waits for no frame and hands none out.
    #[test]
    fn a_delta_that_sets_what_is_there_asks_for_no_frame() {
        let mut h = shown(STILL, "0");
        let attr =
            |t: &str, k: &str, v: &str| serde_json::json!({"op": "attr", "t": t, "k": k, "v": v});
        let same = [
            ops(serde_json::json!([attr("big", "class", "on")])),
            ops(serde_json::json!([attr("big", "data-k", "1")])),
            ops(serde_json::json!([{"op": "unattr", "t": "big", "k": "data-none"}])),
            ops(serde_json::json!([{"op": "text", "t": "p", "v": "a text"}])),
            ops(serde_json::json!([
                attr("big", "class", "on"),
                attr("dot", "id", "dot"),
                {"op": "text", "t": "p", "v": "a text"},
                {"op": "unattr", "t": "dot", "k": "class"},
            ])),
            ops(serde_json::json!([])),
        ];
        for (i, command) in same.iter().enumerate() {
            assert_eq!(costs(&mut h, command), (0, false, vec![]), "delta {i}");
        }
        // The control: each of them with another value is a change.
        let other = [
            ops(serde_json::json!([attr("big", "class", "off")])),
            ops(serde_json::json!([attr("big", "data-k", "2")])),
            ops(serde_json::json!([{"op": "unattr", "t": "big", "k": "title"}])),
            ops(serde_json::json!([{"op": "text", "t": "p", "v": "another text"}])),
        ];
        for (i, command) in other.iter().enumerate() {
            let (resolves, dirty, _) = costs(&mut h, command);
            assert!(dirty && resolves > 0, "control {i}: {resolves} {dirty}");
        }
        // A control's state is set again by the value it was set to (SPEC
        // §6.2): the user may have made another of it since.
        for command in [
            ops(serde_json::json!([attr("i", "value", "v")])),
            ops(serde_json::json!([{"op": "text", "t": "ta", "v": "v"}])),
        ] {
            assert!(costs(&mut h, &command).1);
        }
        // An op that fails is told, among ops that change nothing too.
        let failing = ops(serde_json::json!([
            attr("big", "class", "off"),
            attr("gone", "class", "x")
        ]));
        assert!(costs(&mut h, &failing).1);
    }

    /// An attribute that Blitz acts on whenever it is set is carried out
    /// though it sets the value that is there, and its surface is resolved
    /// for it: Blitz then loads an image again, or puts a range input back
    /// to its value.
    #[test]
    fn an_attribute_that_loads_is_set_again_by_the_value_it_has() {
        let html = "<style>body{margin:0}</style><img id=m src=a.png srcset='a.png 1x' sizes=10px>\
            <picture><source id=so srcset=b.png media='(min-width:1px)' type=image/png><img></picture>\
            <a id=a href=x rel=next>a</a><input id=r type=range min=0 max=10 value=5>";
        let mut h = shown(html, "0");
        let attr =
            |t: &str, k: &str, v: &str| serde_json::json!({"op": "attr", "t": t, "k": k, "v": v});
        let again = [
            attr("m", "src", "a.png"),
            attr("m", "srcset", "a.png 1x"),
            attr("m", "sizes", "10px"),
            attr("so", "srcset", "b.png"),
            attr("so", "media", "(min-width:1px)"),
            attr("so", "type", "image/png"),
            attr("a", "href", "x"),
            attr("a", "rel", "next"),
            attr("r", "min", "0"),
            attr("r", "max", "10"),
        ];
        for op in again {
            let (resolves, dirty, _) = costs(&mut h, &ops(serde_json::json!([op.clone()])));
            assert!(dirty && resolves > 0, "{op}: {resolves} {dirty}");
        }
        // The control: an attribute that only a selector reads.
        let same = ops(serde_json::json!([attr("m", "id", "m")]));
        assert_eq!(costs(&mut h, &same), (0, false, vec![]));
    }

    /// In a delta that changes something, an op that sets what is there
    /// touches nothing: the frame is the one the other ops alone make.
    #[test]
    fn an_op_that_sets_what_is_there_adds_nothing_to_its_deltas_frame() {
        let attr =
            |t: &str, k: &str, v: &str| serde_json::json!({"op": "attr", "t": t, "k": k, "v": v});
        let dot = attr("dot", "style", "background:#0f0");
        let mut h = shown(STILL, "0");
        let alone = costs(&mut h, &ops(serde_json::json!([dot.clone()]))).2;
        let mut h = shown(STILL, "0");
        let with = costs(
            &mut h,
            &ops(serde_json::json!([
                attr("big", "class", "on"),
                dot,
                attr("big", "data-k", "1")
            ])),
        )
        .2;
        assert_eq!(with, alone);
        assert!(alone.iter().sum::<u64>() < 4000, "{alone:?}");
        let partial = h.frame("x").unwrap().rgba.clone();
        h.repaint();
        render(&mut h);
        assert!(
            partial == h.frame("x").unwrap().rgba,
            "the frame is a full repaint's"
        );
    }

    /// A `reveal` of what is in view scrolls nothing: no frame. One that
    /// scrolls is the control.
    #[test]
    fn a_reveal_that_scrolls_nowhere_asks_for_no_frame() {
        let rows: String = (0..60)
            .map(|i| format!("<p id=r{i} style='height:30px;margin:0'>row {i}</p>"))
            .collect();
        for (html, scroll) in [
            // The root scrolls.
            (format!("<style>body{{margin:0}}</style>{rows}"), "1"),
            // A box in it scrolls.
            (
                format!(
                    "<style>body{{margin:0}} #list{{height:400px;overflow-y:auto}}</style>\
                     <div id=list>{rows}</div>"
                ),
                "1",
            ),
        ] {
            let mut h = shown(&html, scroll);
            // As a client sends it: with no value for the nearest edge.
            let reveal = |t: &str, v: &str| {
                ops(match v {
                    "" => serde_json::json!([{"op": "reveal", "t": t}]),
                    _ => serde_json::json!([{"op": "reveal", "t": t, "v": v}]),
                })
            };
            for (t, v) in [("r2", ""), ("r0", "start"), ("r5", "")] {
                let (_, dirty, px) = costs(&mut h, &reveal(t, v));
                assert!(!dirty && px.is_empty(), "{t} {v:?}: {dirty} {px:?}");
            }
            let (_, dirty, px) = costs(&mut h, &reveal("r40", ""));
            assert!(dirty && !px.is_empty(), "the control: {dirty} {px:?}");
            // And where that put it, the same again is nothing. The
            // scrollbar that the scroll showed fades by the clock: its
            // frames are not this reveal's.
            h.surfaces.get_mut("x").unwrap().bars_rest();
            let (_, dirty, px) = costs(&mut h, &reveal("r40", ""));
            assert!(!dirty && px.is_empty(), "again: {dirty} {px:?}");
        }
    }

    /// The focus set where it is, on the surface that has the keyboard,
    /// shows as it did: no frame. The focus set elsewhere is the control.
    #[test]
    fn a_focus_that_is_there_asks_for_no_frame() {
        let mut h = shown(
            "<style>body{margin:0} input:focus{outline:2px solid #0f0}</style>\
             <input id=i value=one><input id=j value=two>",
            "0",
        );
        let focus = |t: &str| cmd(&[("a", "focus"), ("s", "x"), ("t", t)], "");
        let (_, dirty, px) = costs(&mut h, &focus("i"));
        assert!(dirty && !px.is_empty(), "the first: {dirty} {px:?}");
        for _ in 0..3 {
            let (_, dirty, px) = costs(&mut h, &focus("i"));
            assert!(!dirty && px.is_empty(), "again: {dirty} {px:?}");
        }
        let (_, dirty, px) = costs(&mut h, &focus("j"));
        assert!(dirty && !px.is_empty(), "the control: {dirty} {px:?}");
        // With no target the focus stays where it is.
        let (_, dirty, px) = costs(&mut h, &cmd(&[("a", "focus"), ("s", "x")], ""));
        assert!(!dirty && px.is_empty(), "no target: {dirty} {px:?}");
    }

    /// How many channels of the frame `x` shows differ from a full
    /// repaint's.
    fn off_a_full_repaint(h: &mut Host) -> usize {
        let f = h.frame("x").unwrap();
        let partial = Frame {
            width: f.width,
            height: f.height,
            rgba: f.rgba.clone(),
            generation: 0,
            timings: f.timings,
        };
        h.repaint();
        render(h);
        off(&partial, h.frame("x").unwrap())
    }

    fn heard(effects: &[Effect], e: &str) -> usize {
        let mut s = hotty::host::Splitter::with_max(MAX_COMMAND_BYTES);
        let mut n = 0;
        for f in effects {
            if let Effect::Reply(b) = f {
                s.feed(b, &mut |out| {
                    if let hotty::host::Output::Command(c) = out
                        && c.get("e") == Some(e)
                    {
                        n += 1;
                    }
                });
            }
        }
        n
    }

    /// An attribute the host itself reads acts when a delta changes it,
    /// though no rule reads it and nothing is painted for it: a `view`
    /// asked for is told (SPEC §9.5), and told again when its margin
    /// changes what it has to say. The control hears the same. (Each such
    /// attribute is read from the document when it is needed; the list of
    /// the elements that ask for `view` is the one thing kept, and every
    /// delta but a `var` forgets it.)
    #[test]
    fn an_attribute_the_host_reads_acts_though_nothing_is_painted() {
        let html = "<style>body{margin:0} div{height:100px}</style>\
            <div id=a>a</div><div id=w>w</div>";
        let attr = |t: &str, k: &str, v: &str| {
            ops(serde_json::json!([{"op": "attr", "t": t, "k": k, "v": v}]))
        };
        let mut outcomes = Vec::new();
        for by_touch in [false, true] {
            let mut h = shown(html, "0");
            h.surfaces.get_mut("x").unwrap().by_touch = by_touch;
            h.take_events();
            let mut px = Vec::new();
            let mut said = Vec::new();
            px.push(costs(&mut h, &attr("a", "data-on", "view")).2);
            said.push(heard(&h.take_events(), "view"));
            px.push(costs(&mut h, &attr("a", "data-view-margin", "0px 50px")).2);
            said.push(heard(&h.take_events(), "view"));
            px.push(costs(&mut h, &attr("w", "data-on", "view")).2);
            said.push(heard(&h.take_events(), "view"));
            let gone = serde_json::json!([{"op": "unattr", "t": "a", "k": "data-on"}]);
            px.push(costs(&mut h, &ops(gone)).2);
            said.push(heard(&h.take_events(), "view"));
            if !by_touch {
                assert!(px.iter().all(|p| p.is_empty()), "{px:?}");
            }
            outcomes.push(said);
        }
        assert_eq!(outcomes[0], outcomes[1]);
        let said = &outcomes[0];
        // Asked for by one element, then by a second, then by one less.
        assert_eq!((said[0], said[2], said[3]), (1, 1, 1), "{said:?}");
    }

    /// An attribute paints what its rules change: nothing where no rule
    /// reads it, however large its element, and the element a rule
    /// reaches through it where one does. The control is the damage taken
    /// from the element the attribute is set on: all of its box.
    #[test]
    fn an_attribute_paints_what_its_rules_change() {
        let html = "<style>body{margin:0} #big{height:480px;background:#234} \
            #dot{width:20px;height:20px;margin:50px;background:#f00} \
            #big[data-on='1'] #dot{background:#0f0}</style>\
            <div id=big data-k=1 data-on=0><div id=dot></div></div>";
        let attr =
            |k: &str, v: &str| ops(serde_json::json!([{"op": "attr", "t": "big", "k": k, "v": v}]));
        for by_touch in [false, true] {
            let mut h = shown(html, "0");
            h.surfaces.get_mut("x").unwrap().by_touch = by_touch;
            // No rule reads these.
            for (k, v) in [("data-k", "2"), ("class", "any"), ("title", "a title")] {
                let (_, dirty, px) = costs(&mut h, &attr(k, v));
                assert!(dirty, "{k}");
                if by_touch {
                    assert!(px.iter().sum::<u64>() >= 900 * 480, "{k}: {px:?}");
                } else {
                    assert!(px.is_empty(), "{k}: {px:?}");
                }
            }
            // A rule reads this one, for the dot.
            for v in ["1", "0"] {
                let px: u64 = costs(&mut h, &attr("data-on", v)).2.iter().sum();
                if by_touch {
                    assert!(px >= 900 * 480, "data-on {v}: {px}");
                } else {
                    assert!(px > 0 && px < 4000, "data-on {v}: {px}");
                }
                assert_eq!(off_a_full_repaint(&mut h), 0, "data-on {v}");
            }
        }
    }

    /// A focus paints the field it comes to and the one it leaves, and
    /// what `:focus-within` changes over them: not every box up to the
    /// root, nor the root where nothing had the focus. The control is
    /// the damage of both chains, which is the surface.
    #[test]
    fn a_focus_paints_its_field_not_the_surface() {
        let html = "<style>body{margin:0} #page{height:500px;background:#234} \
            #box{margin:40px;padding:10px;width:300px} #box:focus-within{background:#456} \
            input{width:100px}</style>\
            <div id=page><div id=box><input id=i value=one><input id=j value=two></div></div>";
        let focus = |t: &str| cmd(&[("a", "focus"), ("s", "x"), ("t", t)], "");
        for by_touch in [false, true] {
            let mut h = shown(html, "0");
            h.surfaces.get_mut("x").unwrap().by_touch = by_touch;
            let t = Instant::now() + Duration::from_secs(1000);
            // From nothing focused, from one field to the other, and off.
            let commands = [
                focus("i"),
                focus("j"),
                cmd(&[("a", "blur"), ("s", "x")], ""),
            ];
            for (i, command) in commands.iter().enumerate() {
                h.handle(command);
                h.animate(t);
                let px: u64 = handed(&mut h).iter().sum();
                if by_touch && i != 1 {
                    // From nothing and to nothing: every box to the root.
                    assert!(px >= 900 * 500, "{px}");
                } else {
                    // The box with its fields, 320 px by about 40.
                    assert!(px > 0 && px < 30_000, "{px}");
                }
                h.animate(t);
                let differ = off_a_full_repaint(&mut h);
                assert_eq!(differ, 0, "by touch {by_touch}, step {i}");
            }
        }
    }

    /// The text an element generates beside a change stays: a `text` op on
    /// an item of a flex or grid row, which keeps its size, leaves the row's
    /// `::before` and `::after` as a document built from scratch in that
    /// state shows them, in the frame handed out and in a full repaint. (A
    /// row constructed again constructs these again, each a box of its own
    /// there, and nothing laid them out: a full repaint lost a row's
    /// counter, and the frame kept it only where it did not paint.)
    #[test]
    fn a_text_set_keeps_the_generated_text_beside_it() {
        let rows = [
            ("display:flex;", ".row::after{content:counter(n)}"),
            ("display:flex;", ".row::after{content:'7'}"),
            ("display:flex;", ".row::before{content:counter(n)}"),
            (
                "display:grid;grid-template-columns:90px 40px 40px;",
                ".row::after{content:counter(n)} .row::before{content:'b'}",
            ),
            (
                "display:flex;position:relative;",
                ".row::after{content:counter(n);position:absolute;right:4px;top:4px}",
            ),
            ("", ".row::after{content:counter(n);display:block}"),
        ];
        let doc = |row: &str, generated: &str, text: &str| {
            let mut html = format!(
                "<style>body{{margin:0;background:#101418;color:#ccc;font:13px sans-serif}} \
                 #list{{counter-reset:n}} .row{{{row}padding:4px;counter-increment:n}} \
                 {generated} .lab{{width:80px;margin:2px}}</style><div id=list>"
            );
            for r in 0..3 {
                let t = if r == 1 { text } else { "row" };
                html.push_str(&format!(
                    "<div class=row id=r{r}><p class=lab id=l{r}>{t}</p></div>"
                ));
            }
            html.push_str("</div>");
            html
        };
        let keep = |h: &Host| {
            let f = h.frame("x").unwrap();
            Frame {
                width: f.width,
                height: f.height,
                rgba: f.rgba.clone(),
                generation: 0,
                timings: f.timings,
            }
        };
        for (row, generated) in rows {
            for by_touch in [false, true] {
                let scratch = shown(&doc(row, generated, "a row"), "0");
                let want = keep(&scratch);
                let mut h = shown(&doc(row, generated, "row"), "0");
                h.surfaces.get_mut("x").unwrap().by_touch = by_touch;
                h.handle(&ops(
                    serde_json::json!([{"op": "text", "t": "l1", "v": "a row"}]),
                ));
                // The label's box alone: the text beside it is not painted.
                let px: u64 = handed(&mut h).iter().sum();
                assert!(px > 0 && px < 8_000, "{row} {generated}: {px}");
                let case = format!("{row} {generated}, by touch {by_touch}");
                assert_eq!(off(&keep(&h), &want), 0, "the frame, {case}");
                h.repaint();
                render(&mut h);
                assert_eq!(off(&keep(&h), &want), 0, "a full repaint, {case}");
            }
        }
    }

    /// An element whose opacity or filter changes paints what is in it
    /// otherwise, past its own box too: Blitz paints the element and its
    /// subtree as one layer then, no larger than its extent and the
    /// filter's reach, which cuts a child's shadow and outline where they
    /// go further, and a blur or a drop shadow paints past the box. The
    /// change reaches the element by a sibling's rule, by `:has()` and by
    /// its own class, coming and going: the frame handed out is the one of
    /// a document sent anew in that state, and not the whole surface for
    /// an opacity. The control is the damage of the touched nodes, as it
    /// was before a resolve said what it restyled: it paints everything
    /// for `:has()`, nothing of the element for a sibling's rule, and for
    /// the element's own class its extent, without the child's shadow.
    #[test]
    fn an_opacity_or_a_filter_paints_the_ink_of_what_is_in_it() {
        // n at (100,100), 200x60. Its child's shadow reaches 40 px past
        // the child and its outline 56 px: past n on the left, top and
        // bottom.
        let effects = [
            "opacity:.5",
            "filter:blur(6px)",
            "filter:drop-shadow(30px 30px 0 #00f)",
            "filter:opacity(.5)",
        ];
        let reaches = [
            ("t", "#t.on + #n"),
            ("in", "#n:has(#in.on)"),
            ("n", "#n.on"),
        ];
        let doc = |rule: &str, on: Option<&str>| {
            let class = |id: &str| if on == Some(id) { " class=on" } else { "" };
            format!(
                "<style>body{{margin:0;background:#101418}} #t{{height:100px}} \
                 #n{{margin-left:100px;width:200px;height:60px;background:#345}} \
                 #kid{{width:100px;height:30px;background:#a33;box-shadow:0 0 0 40px #f00;\
                 outline:6px solid #0f0;outline-offset:50px}} #in{{width:10px;height:10px}} \
                 {rule}</style>\
                 <div id=t{}></div><div id=n{}><div id=kid><div id=in{}></div></div></div>",
                class("t"),
                class("n"),
                class("in")
            )
        };
        let keep = |h: &Host| {
            let f = h.frame("x").unwrap();
            Frame {
                width: f.width,
                height: f.height,
                rgba: f.rgba.clone(),
                generation: 0,
                timings: f.timings,
            }
        };
        let mut wrong = Vec::new();
        for e in effects {
            for (id, selector) in reaches {
                let rule = format!("{selector}{{{e}}}");
                let with = keep(&shown(&doc(&rule, Some(id)), "0"));
                let without = keep(&shown(&doc(&rule, None), "0"));
                assert!(off(&with, &without) > 0, "{rule} paints otherwise");
                for by_touch in [false, true] {
                    let mut h = shown(&doc(&rule, None), "0");
                    h.surfaces.get_mut("x").unwrap().by_touch = by_touch;
                    let on = serde_json::json!([{"op": "attr", "t": id, "k": "class", "v": "on"}]);
                    let off_again = serde_json::json!([{"op": "unattr", "t": id, "k": "class"}]);
                    for (step, op, want) in [("on", on, &with), ("off", off_again, &without)] {
                        h.handle(&ops(op));
                        let px: u64 = handed(&mut h).iter().sum();
                        let case = format!("{rule}, {step}, by touch {by_touch}");
                        let differ = off(&keep(&h), want);
                        h.repaint();
                        render(&mut h);
                        let full = off(&keep(&h), want);
                        assert_eq!(full, 0, "a full repaint, {case}");
                        if by_touch {
                            // The damage of the touched nodes alone: right
                            // only where `:has()` made it everything.
                            assert_eq!(differ == 0, id == "in", "the control, {case}");
                            assert!(id != "in" || px == 900 * 520, "{case}: {px}");
                        } else if differ > 0 || (e == "opacity:.5" && px >= 100_000) {
                            wrong.push((case, px, differ));
                        }
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// [`shown`], on a display of `scale` device pixels to a CSS pixel:
    /// the same 900 by 520 CSS pixels.
    fn shown_scaled(html: &str, scroll: &str, scale: f32) -> Host {
        let mut h = Host::new(Config {
            metrics: Metrics {
                cell_w: (10.0 * scale) as u32,
                cell_h: (20.0 * scale) as u32,
                scale,
            },
            ..Config::default()
        });
        h.handle(&cmd(&[("a", "doc"), ("s", "x"), ("scroll", scroll)], html));
        h.handle(&cmd(
            &[("a", "place"), ("s", "x"), ("c", "90"), ("r", "26")],
            "",
        ));
        render(&mut h);
        render(&mut h);
        h
    }

    /// A box of 300 by 200 px that scrolls, 20 px from the surface's corner,
    /// with `css` and, around it or beside it, `more`.
    fn scroller(css: &str, more: &str) -> String {
        let more = if more.contains("{sc}") {
            more.to_string()
        } else {
            format!("{{sc}}{more}")
        };
        let sc = "<div id=sc><div id=tall><p id=mark>a mark</p></div></div>";
        format!(
            "<style>body{{margin:0;background:#111}} \
             #sc{{width:300px;height:200px;margin:20px;overflow:auto;background:#234}} \
             #tall{{height:900px;background:repeating-linear-gradient(90deg,#a44 0 3px,#46a 3px 7px)}} \
             #mark{{margin:0;padding-top:400px;color:#fff}} {css}</style>{}",
            more.replace("{sc}", sc)
        )
    }

    /// One step of a fade: the pixels handed out for it, and the channels
    /// of the frame that differ from a full repaint at the same time.
    type FadeStep = (u64, usize);

    /// The scrollbars of `html`'s elements, shown by `scrolls` and then
    /// fading, from 400 to 800 ms after: before the fade, at half a
    /// second, where they are still whole, at three opacities, at the
    /// fade's end and after it. With `whole`, the
    /// damage as it was: each element's extent. After `between`, which a
    /// test may change the document with before the fade begins.
    fn fade_of(
        html: &str,
        scale: f32,
        scrolls: serde_json::Value,
        whole: bool,
        between: Option<serde_json::Value>,
    ) -> Vec<FadeStep> {
        let mut h = shown_scaled(html, "3", scale);
        // Far from the clock: only the steps below fade them.
        let shown = Instant::now() + Duration::from_secs(1000);
        let at = |h: &mut Host, t: Instant, shown: Option<Instant>| {
            h.surfaces.get_mut("x").unwrap().bars_time(t, shown);
        };
        h.surfaces.get_mut("x").unwrap().bars_by_touch = whole;
        at(&mut h, shown, None);
        h.handle(&ops(scrolls));
        at(&mut h, shown, Some(shown));
        render(&mut h);
        if let Some(between) = between {
            h.handle(&ops(between));
            at(&mut h, shown, Some(shown));
            render(&mut h);
        }
        let mut steps = Vec::new();
        for ms in [400, 500, 550, 600, 650, 700, 800] {
            let t = shown + Duration::from_millis(ms);
            at(&mut h, t, None);
            h.animate(t);
            let px: u64 = handed(&mut h).iter().sum();
            let kept = {
                let f = h.frame("x").unwrap();
                Frame {
                    width: f.width,
                    height: f.height,
                    rgba: f.rgba.clone(),
                    generation: f.generation,
                    timings: f.timings,
                }
            };
            h.repaint();
            render(&mut h);
            steps.push((px, off(&kept, h.frame("x").unwrap())));
        }
        steps
    }

    /// An element's scrollbars that fade paint again the strips they are
    /// in and nothing else of it, and every frame of the fade is the one a
    /// full repaint paints at that time: with rounded corners, along both
    /// axes, in another scroller, under a box painted over them, on a
    /// scaled display and turned. The control is the damage as it was, the
    /// element's whole extent: it paints the same, and far more.
    #[test]
    fn a_fading_scrollbar_paints_its_strip() {
        let down = || serde_json::json!([{"op": "scroll", "t": "sc", "v": "scroll-down"}]);
        let both = || {
            serde_json::json!([
                {"op": "scroll", "t": "sc", "v": "scroll-down"},
                {"op": "scroll", "t": "sc", "v": "scroll-right"}
            ])
        };
        let nested = || {
            serde_json::json!([
                {"op": "scroll", "t": "sc", "v": "scroll-down"},
                {"op": "scroll", "t": "out", "v": "scroll-down"}
            ])
        };
        let out = "<div id=out>{sc}<div style='height:900px'></div></div>";
        let out_css = "#out{height:150px;overflow:auto;background:#321}";
        let cases: Vec<(&str, String, f32, serde_json::Value)> = vec![
            ("plain", scroller("", ""), 1.0, down()),
            (
                "shown by a reveal",
                scroller("", ""),
                1.0,
                serde_json::json!([{"op": "reveal", "t": "mark", "v": "end"}]),
            ),
            (
                "rounded corners and a border",
                scroller("#sc{border-radius:24px;border:3px solid #888}", ""),
                1.0,
                down(),
            ),
            ("both axes", scroller("#tall{width:900px}", ""), 1.0, both()),
            (
                "thin, with its own colours",
                scroller("#sc{scrollbar-width:thin;scrollbar-color:#f0f #040}", ""),
                1.0,
                down(),
            ),
            ("in another scroller", scroller(out_css, out), 1.0, nested()),
            (
                "a sticky box in it and a box over it",
                scroller(
                    "#st{position:sticky;top:0;height:30px;background:rgba(255,255,0,.5)} \
                     #over{position:absolute;left:280px;top:60px;width:80px;height:60px;\
                     background:rgba(0,255,0,.5)}",
                    "<div id=over></div>",
                )
                .replace("<div id=tall>", "<div id=st></div><div id=tall>"),
                1.0,
                down(),
            ),
            (
                "twice the pixels",
                scroller("#sc{border-radius:24px;border:3px solid #888}", ""),
                2.0,
                down(),
            ),
            (
                "one and a half times the pixels, both axes",
                scroller("#tall{width:900px} #sc{margin:21px 19px}", ""),
                1.5,
                both(),
            ),
            (
                "turned",
                scroller("#sc{transform:rotate(8deg)}", ""),
                1.0,
                down(),
            ),
            (
                "moved and made larger",
                scroller("#sc{transform:translate(40px,30px) scale(1.25)}", ""),
                1.0,
                down(),
            ),
            (
                "lifted out of its scroller by a z-index",
                scroller(
                    &format!("{out_css} #sc{{position:relative;z-index:2}}"),
                    out,
                ),
                1.0,
                nested(),
            ),
            (
                "under a filter",
                scroller("#wrap{filter:blur(1px)}", "<div id=wrap>{sc}</div>"),
                1.0,
                down(),
            ),
        ];
        let mut wrong = Vec::new();
        for (name, html, scale, scrolls) in cases {
            let strips = fade_of(&html, scale, scrolls.clone(), false, None);
            let whole = fade_of(&html, scale, scrolls, true, None);
            eprintln!("BAR {name}: strips {strips:?} whole {whole:?}");
            // Nothing before the fade; whole still at half a second, three
            // steps of the fade and its end; nothing after it.
            let fades = |steps: &[FadeStep]| {
                steps[0] == (0, 0)
                    && steps[1..6].iter().all(|s| s.0 > 0 && s.1 == 0)
                    && steps[6] == (0, 0)
            };
            if !fades(&strips) || !fades(&whole) {
                wrong.push((name, strips, whole));
                continue;
            }
            let (a, b): (u64, u64) = (
                strips.iter().map(|s| s.0).sum(),
                whole.iter().map(|s| s.0).sum(),
            );
            if name == "under a filter" {
                // Not told apart there: the element's extent, as it was.
                assert_eq!(a, b, "{name}");
            } else {
                assert!(a * 4 < b, "{name}: {a} of {b}");
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// A step of a fade that changes no pixel asks for no frame: the
    /// scroller is out of view in the box that clips it, it has nothing to
    /// scroll any more, or it shows no scrollbar (`scrollbar-width: none`).
    /// The control paints the element at every step of all three.
    #[test]
    fn a_fade_that_shows_nowhere_asks_for_no_frame() {
        // The outer box scrolls and shows no scrollbar; `far` brought into
        // view takes the scroller out of it.
        let html = scroller(
            "#out{height:150px;overflow:auto;scrollbar-width:none;background:#321} \
             #far{height:40px}",
            "<div id=out>{sc}<div style='height:900px'></div><div id=far></div></div>",
        );
        let scrolls = serde_json::json!([
            {"op": "scroll", "t": "sc", "v": "scroll-down"},
            {"op": "reveal", "t": "far", "v": "end"}
        ]);
        let steps = fade_of(&html, 1.0, scrolls.clone(), false, None);
        let whole = fade_of(&html, 1.0, scrolls, true, None);
        eprintln!("BAR out of view: strips {steps:?} whole {whole:?}");
        assert!(steps.iter().all(|s| *s == (0, 0)), "{steps:?}");
        assert!(whole.iter().all(|s| s.1 == 0), "{whole:?}");

        let scrolls = serde_json::json!([{"op": "scroll", "t": "sc", "v": "scroll-down"}]);
        let gone = serde_json::json!([{"op": "remove", "t": "tall"}]);
        let steps = fade_of(
            &scroller("", ""),
            1.0,
            scrolls.clone(),
            false,
            Some(gone.clone()),
        );
        let whole = fade_of(&scroller("", ""), 1.0, scrolls, true, Some(gone));
        eprintln!("BAR nothing to scroll: strips {steps:?} whole {whole:?}");
        assert!(steps.iter().all(|s| *s == (0, 0)), "{steps:?}");
        assert!(whole.iter().all(|s| s.1 == 0), "{whole:?}");

        let html = scroller("#sc{scrollbar-width:none}", "");
        let reveal = serde_json::json!([{"op": "reveal", "t": "mark", "v": "end"}]);
        let steps = fade_of(&html, 1.0, reveal.clone(), false, None);
        let whole = fade_of(&html, 1.0, reveal, true, None);
        eprintln!("BAR no scrollbar: strips {steps:?} whole {whole:?}");
        assert!(steps.iter().all(|s| *s == (0, 0)), "{steps:?}");
        assert!(whole.iter().all(|s| s.1 == 0), "{whole:?}");
        assert!(whole[1..6].iter().all(|s| s.0 > 0), "{whole:?}");
    }

    /// The pointer coming over a thumb and leaving it paints the strip
    /// again, in the thumb's other colour, and a program's scroll to where
    /// the document is already paints nothing.
    #[test]
    fn a_thumb_under_the_pointer_paints_its_strip() {
        for whole in [false, true] {
            let mut h = shown(&scroller("", ""), "3");
            h.surfaces.get_mut("x").unwrap().bars_by_touch = whole;
            let shown_at = Instant::now() + Duration::from_secs(1000);
            let hold = |h: &mut Host| {
                h.surfaces
                    .get_mut("x")
                    .unwrap()
                    .bars_time(shown_at, Some(shown_at));
            };
            hold(&mut h);
            let end = || ops(serde_json::json!([{"op": "scroll", "t": "sc", "v": "scroll-end"}]));
            h.handle(&end());
            hold(&mut h);
            render(&mut h);
            // At its end already: nothing is painted for it.
            let (resolves, dirty, px) = costs(&mut h, &end());
            eprintln!("BAR a scroll to where it is: resolves {resolves} dirty {dirty} px {px:?}");
            assert_eq!(px, Vec::<u64>::new(), "whole {whole}");
            // The thumb is at the foot of the box's right edge.
            for (x, y) in [(313.0, 200.0), (150.0, 100.0)] {
                h.pointer("x", PointerKind::Move, x, y, Mods::default());
                hold(&mut h);
                let px: u64 = handed(&mut h).iter().sum();
                let kept = h.frame("x").unwrap().rgba.clone();
                h.repaint();
                render(&mut h);
                let differ = kept
                    .iter()
                    .zip(&h.frame("x").unwrap().rgba)
                    .filter(|(a, b)| a.abs_diff(**b) > 2)
                    .count();
                eprintln!("BAR pointer at {x},{y}, whole {whole}: px {px} off {differ}");
                assert_eq!(differ, 0, "at {x},{y}, whole {whole}");
                assert!(px > 0, "at {x},{y}, whole {whole}");
                assert_eq!(px < 10_000, !whole, "at {x},{y}, whole {whole}: {px}");
            }
        }
    }

    /// A scrollbar that fades under a box with a `backdrop-filter`, and
    /// beside one whose blur reaches it, paints its strip, and every frame
    /// of the fade is the one a full repaint paints at that time. The
    /// control is the element's whole extent.
    ///
    /// Nothing paints a `backdrop-filter` yet: the renderer is handed one
    /// and drops it, so such a box is its own background and no more, and
    /// a strip under it is right for that reason. The last check says so.
    /// The day it fails, a change under such a box shows as far as its
    /// filter reaches, and the damage of a strip, and of anything else
    /// that changes under one, has to grow by that.
    #[test]
    fn a_scrollbar_that_fades_under_a_frosted_box_paints_its_strip() {
        let end = || serde_json::json!([{"op": "scroll", "t": "sc", "v": "scroll-end"}]);
        let frost = |at: &str, filter: &str| {
            scroller(
                &format!("#frost{{position:absolute;{at};{filter}background:#fff3}}"),
                "<div id=frost></div>",
            )
        };
        // The scroller is 300 by 200 px, 20 px from the corner: its bar
        // ends near (318, 218).
        let over = "left:290px;top:180px;width:90px;height:90px";
        let beside = "left:324px;top:150px;width:60px;height:90px";
        for (name, at, filter) in [
            ("over the bar's end", over, "backdrop-filter:blur(6px);"),
            (
                "its blur reaching the bar",
                beside,
                "backdrop-filter:blur(8px);",
            ),
        ] {
            let html = frost(at, filter);
            let strips = fade_of(&html, 1.0, end(), false, None);
            let whole = fade_of(&html, 1.0, end(), true, None);
            for (k, (s, w)) in strips.iter().zip(&whole).enumerate() {
                assert_eq!((s.1, w.1), (0, 0), "{name}, step {k}: not a full repaint");
                assert_eq!(s.0 == 0, w.0 == 0, "{name}, step {k}: {s:?} {w:?}");
                assert!(s.0 == 0 || s.0 * 4 < w.0, "{name}, step {k}: {s:?} {w:?}");
            }
            assert!(
                strips.iter().filter(|s| s.0 > 0).count() >= 5,
                "{name}: {strips:?}"
            );
            // With the filter and without it, the same picture.
            let with = shown(&html, "3");
            let without = shown(&frost(at, ""), "3");
            assert_eq!(
                off(with.frame("x").unwrap(), without.frame("x").unwrap()),
                0,
                "{name}: a backdrop-filter is painted now, see this test's comment"
            );
        }
    }

    /// A surface hidden and placed again as it was keeps its frame, as the
    /// host keeps the picture it took (SPEC §5.4): the first frame of the
    /// new placement says what changed meanwhile and no more, there is no
    /// frame when nothing did, and what the surface holds then is what a
    /// full repaint paints. What changes every pixel goes out whole: a
    /// theme, another size, and a host that asks for the frame again.
    #[test]
    fn a_surface_placed_again_delivers_what_changed_while_it_was_hidden() {
        #[derive(Clone, Copy, Debug)]
        enum Out {
            Nothing,
            Part,
            Whole,
        }
        let html = "<style>body{margin:0} #page{height:520px;background:#234} \
            #a{margin:20px;width:200px;height:30px;background:#456} #a.on{background:#a33} \
            #box{margin:20px;padding:10px;width:300px} #box:focus-within{background:#456} \
            input{width:100px}</style>\
            <div id=page><div id=a>a</div><p id=p>text</p>\
            <div id=box><input id=i value=one></div></div>";
        let hide = cmd(&[("a", "hide"), ("s", "x")], "");
        let place = |c: &str| cmd(&[("a", "place"), ("s", "x"), ("c", c), ("r", "26")], "");
        let focus = cmd(&[("a", "focus"), ("s", "x"), ("t", "i")], "");
        let class =
            |v: &str| ops(serde_json::json!([{"op": "attr", "t": "a", "k": "class", "v": v}]));
        let text = |v: &str| ops(serde_json::json!([{"op": "text", "t": "p", "v": v}]));
        let light = Config {
            theme: Theme {
                dark: false,
                ..Theme::default()
            },
            ..host().config.clone()
        };
        // What goes before the hide, what while it is hidden, the columns
        // it is placed at again, and what that placement's frame is.
        #[allow(clippy::type_complexity)]
        let cases: [(&str, Vec<Message>, Vec<Message>, bool, bool, &str, Out); 9] = [
            ("nothing", vec![], vec![], false, false, "90", Out::Nothing),
            (
                "what is there",
                vec![],
                vec![text("text")],
                false,
                false,
                "90",
                Out::Nothing,
            ),
            (
                "a delta",
                vec![],
                vec![class("on"), text("other")],
                false,
                false,
                "90",
                Out::Part,
            ),
            (
                "two deltas, back",
                vec![],
                vec![class(""), class("on")],
                false,
                false,
                "90",
                Out::Nothing,
            ),
            (
                "the focus it had",
                vec![focus.clone()],
                vec![],
                false,
                false,
                "90",
                Out::Part,
            ),
            (
                "a focus",
                vec![],
                vec![focus.clone()],
                false,
                false,
                "90",
                Out::Part,
            ),
            ("a theme", vec![], vec![], true, false, "90", Out::Whole),
            (
                "asked for again",
                vec![],
                vec![],
                false,
                true,
                "90",
                Out::Whole,
            ),
            (
                "another size",
                vec![],
                vec![],
                false,
                false,
                "80",
                Out::Whole,
            ),
        ];
        let mut h = shown(html, "0");
        let t = Instant::now() + Duration::from_secs(1000);
        for (name, before, hidden, theme, again, cols, want) in cases {
            for m in &before {
                h.handle(m);
            }
            h.animate(t);
            render(&mut h);
            h.handle(&hide);
            for m in &hidden {
                h.handle(m);
            }
            if theme {
                h.set_config(light.clone());
            }
            h.animate(t);
            assert_eq!(
                handed(&mut h),
                Vec::<u64>::new(),
                "{name}: hidden, no frame"
            );
            let effects = h.handle(&place(cols));
            assert!(
                effects.iter().any(|e| matches!(e, Effect::Place { .. })),
                "{name}: placed"
            );
            if again {
                h.redeliver("x");
            }
            h.animate(t);
            let px = handed(&mut h);
            let whole = cols.parse::<u64>().unwrap() * 10 * 520;
            match want {
                Out::Nothing => assert!(px.is_empty(), "{name}: {px:?}"),
                Out::Part => assert!(
                    px.len() == 1 && px[0] > 0 && px[0] < whole / 4,
                    "{name}: {px:?}"
                ),
                Out::Whole => assert_eq!(px, vec![whole], "{name}"),
            }
            h.animate(t);
            assert_eq!(off_a_full_repaint(&mut h), 0, "{name}");
        }
    }

    /// An animation goes on while its surface is hidden: placed again, the
    /// frame paints where the last frame the host took showed it and where
    /// it is now, and no more.
    #[test]
    fn an_animation_that_went_on_while_hidden_paints_where_it_was_and_is() {
        let html = "<style>body{margin:0} #page{height:520px;background:#234} \
            @keyframes go{from{transform:none}to{transform:translateX(600px)}} \
            #m{width:20px;height:20px;background:#fff;animation:go 20s linear forwards}</style>\
            <div id=page><div id=m></div></div>";
        let base = Instant::now();
        let mut h = shown(html, "0");
        // Five seconds in, drawn there, and hidden.
        h.animate(base + Duration::from_secs(5));
        render(&mut h);
        h.handle(&cmd(&[("a", "hide"), ("s", "x")], ""));
        h.handle(&cmd(
            &[("a", "place"), ("s", "x"), ("c", "90"), ("r", "26")],
            "",
        ));
        // Over by the time it is placed again.
        let t = base + Duration::from_secs(1000);
        h.animate(t);
        let px = handed(&mut h);
        assert!(
            px.len() == 1 && px[0] > 0 && px[0] < 900 * 520 / 4,
            "{px:?}"
        );
        h.animate(t);
        assert_eq!(off_a_full_repaint(&mut h), 0);
    }

    /// Rules that read a change far from the element it is made on: the
    /// next sibling and the later ones, an ancestor through `:has()` and
    /// `:focus-within`, the descendants of an attribute's element, a
    /// custom property read further down, generated text of an attribute
    /// and of a counter, a transform and a size that move boxes.
    const WALK: &str = "<style>
    body { margin: 0; background: #101418; color: #ccc; font: 13px sans-serif; }
    #list { counter-reset: n; }
    .row { display: flex; gap: 6px; padding: 4px; margin: 3px; border: 1px solid #333;
      counter-increment: n; }
    .row::after { content: counter(n); }
    .cell { width: 60px; height: 22px; background: #345; border-bottom: 3px solid var(--c, #000); }
    .on { background: #a33; }
    .on + .cell { background: #3a3; box-shadow: 0 0 0 4px #0f0; }
    .on ~ .far { outline: 2px solid #ff0; outline-offset: 2px; }
    .on + .mv { transform: translateY(5px); }
    .big { transform: translateX(12px) scale(1.1); }
    .row[data-k='1'] .cell { opacity: .5; }
    .row[data-k='2'] { --c: #06f; }
    .row.wide .cell { width: 80px; }
    .row.tall { padding: 9px; }
    .cell[data-t]::before { content: attr(data-t); }
    .cell:last-child { background: #909; }
    .lab + .row { border-style: dashed; }
    .row > :nth-child(3) { opacity: .8; }
    .lab { width: 80px; margin: 2px; }
    .hid { display: none; }
    input { width: 80px; }
    input:focus { outline: 2px solid #0ff; }
    .row:focus-within { background: #223; }
    #list:focus-within { border-left: 4px solid #0ff; }
    </style>";

    const ROWS: usize = 6;
    const CELLS: usize = 5;

    /// What the walk has made of its document: the attributes and texts
    /// its ops set, as they stand. `html` writes the document that a
    /// program would send to show this state from nothing.
    struct WalkState {
        rows: Vec<WalkRow>,
        focus: Option<String>,
    }

    struct WalkRow {
        class: String,
        k: Option<String>,
        c: Option<String>,
        label: String,
        /// Whether it has the cell that is appended at its end: one
        /// appended again is the one that is there (an `append` morphs a
        /// child with the same id in place).
        more: bool,
        /// Each cell's class, `data-t` and `style`.
        cells: Vec<(String, Option<String>, Option<String>)>,
    }

    impl WalkState {
        fn new() -> WalkState {
            let row = || WalkRow {
                class: "row".into(),
                k: None,
                c: None,
                label: "row".into(),
                more: false,
                cells: (0..CELLS).map(|c| (walk_class(c, 0), None, None)).collect(),
            };
            WalkState {
                rows: (0..ROWS).map(|_| row()).collect(),
                focus: None,
            }
        }

        /// With `has`, rules that read a change through `:has()`: a row's
        /// paint and a row's layout from its cells, a label's colour from
        /// the row after it. The control paints everything for a change
        /// that such a rule may read, as the host did.
        fn html(&self, has: bool) -> String {
            let mut html = String::from(WALK);
            if has {
                // An ancestor's paint, an ancestor's layout, and an earlier
                // sibling, each through `:has()`.
                html.push_str(
                    "<style>.row:has(.on) { border-color: #fff; } \
                     .row:has(.far) { padding-left: 6px; } \
                     .lab:has(+ .row .mv) { color: #f33; }</style>",
                );
            }
            let attr = |k: &str, v: &Option<String>| {
                v.as_ref().map_or(String::new(), |v| format!(" {k}='{v}'"))
            };
            html.push_str("<div id=list>");
            for (r, row) in self.rows.iter().enumerate() {
                // Its label stands before the row, not in it.
                html.push_str(&format!(
                    "<p class=lab id=l{r}>{}</p><div class='{}' id=r{r}{}{}>",
                    row.label,
                    row.class,
                    attr("data-k", &row.k),
                    attr("style", &row.c.as_ref().map(|c| format!("--c:{c}"))),
                ));
                for (c, (class, t, style)) in row.cells.iter().enumerate() {
                    html.push_str(&format!(
                        "<div class='{class}' id=c{r}{c}{}{}></div>",
                        attr("data-t", t),
                        attr("style", style),
                    ));
                }
                if r % 2 == 1 {
                    html.push_str(&format!("<input id=i{r} value=v{r}>"));
                }
                if row.more {
                    html.push_str(&format!("<div class=cell id=x{r}></div>"));
                }
                html.push_str("</div>");
            }
            html.push_str("</div>");
            html
        }

        /// Takes a step of the walk as `walk_step` said it: a focus, or a
        /// delta's ops, each carried out alone (one whose target is not
        /// there changes nothing).
        fn take(&mut self, said: &str) {
            if let Some(t) = said.strip_prefix("focus ") {
                self.focus = Some(t.to_string());
                return;
            }
            let ops: Vec<serde_json::Value> = serde_json::from_str(said).unwrap();
            for op in ops {
                let text = |k: &str| op[k].as_str().map(str::to_string);
                let (name, t) = (text("op").unwrap(), text("t").unwrap());
                let digit = |i: usize| (t.as_bytes()[i] - b'0') as usize;
                let row = &mut self.rows[digit(1)];
                match (name.as_str(), &t[..1], text("k").as_deref()) {
                    ("attr", "c", Some("class")) => row.cells[digit(2)].0 = text("v").unwrap(),
                    ("attr", "c", Some("data-t")) => row.cells[digit(2)].1 = text("v"),
                    ("attr", "c", Some("style")) => row.cells[digit(2)].2 = text("v"),
                    ("attr", "r", Some("class")) => row.class = text("v").unwrap(),
                    ("attr", "r", Some("data-k")) => row.k = text("v"),
                    ("unattr", "r", Some("data-k")) => row.k = None,
                    ("var", "r", Some("c")) => row.c = text("v"),
                    ("text", "l", _) => row.label = text("v").unwrap(),
                    ("append", "r", _) => row.more = true,
                    ("remove", "x", _) => row.more = false,
                    other => panic!("the walk has no {other:?}"),
                }
            }
        }
    }

    /// A cell's class: what its place gives it, and `on`, `big`, `hid`
    /// as the bits of `pick` say.
    fn walk_class(c: usize, pick: u32) -> String {
        let mut class = String::from("cell");
        for (bit, name) in [(1, " on"), (2, " big"), (4, " hid")] {
            if pick & bit != 0 {
                class.push_str(name);
            }
        }
        if c >= 3 {
            class.push_str(" far");
        }
        if c % 2 == 1 {
            class.push_str(" mv");
        }
        class
    }

    /// One step of the walk: a delta of one to three ops, or a focus.
    fn walk_step(r: &mut Rng) -> (Message, String) {
        let pick = |r: &mut Rng, n: usize| (r.next() * n as f64) as usize % n;
        if r.next() < 0.12 {
            let row = 1 + 2 * pick(r, ROWS / 2);
            let t = format!("i{row}");
            return (
                cmd(&[("a", "focus"), ("s", "x"), ("t", &t)], ""),
                format!("focus {t}"),
            );
        }
        let mut list = Vec::new();
        for _ in 0..1 + pick(r, 3) {
            let (row, cell) = (pick(r, ROWS), pick(r, CELLS));
            let (row_id, cell_id) = (format!("r{row}"), format!("c{row}{cell}"));
            let attr = |t: &str, k: &str, v: &str| serde_json::json!({"op": "attr", "t": t, "k": k, "v": v});
            list.push(match pick(r, 12) {
                // `hid` is rare: most of the walk has every box.
                0 | 1 | 2 => {
                    let bits = [0, 1, 1, 2, 3, 0, 1, 4][pick(r, 8)];
                    attr(&cell_id, "class", &walk_class(cell, bits))
                }
                3 => attr(&row_id, "data-k", ["0", "1", "2"][pick(r, 3)]),
                4 => serde_json::json!({"op": "unattr", "t": row_id, "k": "data-k"}),
                5 => attr(&cell_id, "data-t", ["a", "bb", "ccc"][pick(r, 3)]),
                6 => attr(
                    &row_id,
                    "class",
                    ["row", "row wide", "row tall"][pick(r, 3)],
                ),
                7 => {
                    let colour = ["#f0f", "#0ff", "#000"][pick(r, 3)];
                    serde_json::json!({"op": "var", "t": row_id, "k": "c", "v": colour})
                }
                8 => attr(
                    &cell_id,
                    "style",
                    ["", "background:#963", "margin-left:9px"][pick(r, 3)],
                ),
                // A row's text, a cell more at its end, and that cell gone
                // (an op whose target is not there changes nothing).
                9 => {
                    let text = ["row", "a row", "a longer row, of two lines"][pick(r, 3)];
                    serde_json::json!({"op": "text", "t": format!("l{row}"), "v": text})
                }
                10 => {
                    let cell = format!("<div class=cell id=x{row}></div>");
                    serde_json::json!({"op": "append", "t": row_id, "v": cell})
                }
                _ => serde_json::json!({"op": "remove", "t": format!("x{row}")}),
            });
        }
        let list = serde_json::Value::Array(list);
        let said = list.to_string();
        (ops(list), said)
    }

    /// Whatever a delta or a focus changes, on its element or elsewhere,
    /// the frame handed out for it is the one a full repaint paints.
    /// The walk, and what it came to.
    fn walk(by_touch: bool, has: bool) -> Walked {
        let mut state = WalkState::new();
        let mut h = shown(&state.html(has), "0");
        h.surfaces.get_mut("x").unwrap().by_touch = by_touch;
        let mut r = Rng(0x2545_f491_4f6c_dd1d);
        let (mut wrong, mut px, mut whole) = (Vec::new(), 0u64, 0u32);
        let mut stale = Vec::new();
        let all = 900 * 520;
        // Ahead of the real clock: a caret has blinked its last and stays
        // on, in the frame handed out and in the full repaint alike.
        let t = Instant::now() + Duration::from_secs(1000);
        for step in 0..300 {
            let (command, said) = walk_step(&mut r);
            h.handle(&command);
            h.animate(t);
            let handed: u64 = handed(&mut h).iter().sum();
            px += handed;
            whole += u32::from(handed >= all);
            let f = h.frame("x").unwrap();
            let partial = Frame {
                width: f.width,
                height: f.height,
                rgba: f.rgba.clone(),
                generation: 0,
                timings: f.timings,
            };
            h.repaint();
            h.animate(t);
            render(&mut h);
            let differ = off(&partial, h.frame("x").unwrap());
            state.take(&said);
            if differ > 0 {
                wrong.push((step, differ, said));
            }
            // Now and then against the same state built from nothing: a
            // full repaint of the walked document may be stale with it.
            if step % 10 == 9 {
                let mut scratch = shown(&state.html(has), "0");
                if let Some(t) = &state.focus {
                    scratch.handle(&cmd(&[("a", "focus"), ("s", "x"), ("t", t)], ""));
                }
                scratch.animate(t);
                render(&mut scratch);
                let differ = off(scratch.frame("x").unwrap(), h.frame("x").unwrap());
                if differ > 0 {
                    stale.push((step, differ));
                }
            }
        }
        Walked {
            px,
            whole,
            wrong,
            stale,
        }
    }

    /// What a walk came to: the pixels handed out, how many frames were
    /// the whole surface, the steps whose frame was not a full repaint's
    /// (with what differed and the step), and the steps after which a full
    /// repaint was not the frame of the same state built from nothing.
    struct Walked {
        px: u64,
        whole: u32,
        wrong: Vec<(usize, usize, String)>,
        stale: Vec<(usize, usize)>,
    }

    /// [`walk`], with what it found printed, and the frames of documents
    /// sent anew that it must equal checked.
    fn walk_checked(by_touch: bool, has: bool) -> Walked {
        let walked = walk(by_touch, has);
        eprintln!(
            "WALK has {has} by touch {by_touch}: px {} whole {} wrong {} {:?} stale {:?}",
            walked.px,
            walked.whole,
            walked.wrong.len(),
            walked
                .wrong
                .iter()
                .map(|w| (w.0, w.1))
                .take(12)
                .collect::<Vec<_>>(),
            walked.stale
        );
        assert!(walked.stale.is_empty(), "{:?}", walked.stale);
        walked
    }

    /// Whatever a delta or a focus changes, on its element or elsewhere,
    /// the frame handed out for it is the one a full repaint paints, and
    /// every tenth step that is the frame of a document sent anew in the
    /// state the walk has reached. Four walks of the same steps, each a
    /// test, so that they run beside each other: this one without a rule
    /// through `:has()`,
    #[test]
    fn a_walk_of_changes_paints_what_a_full_repaint_paints() {
        let wrong = walk_checked(false, false).wrong;
        assert!(wrong.is_empty(), "{:?}", &wrong[..wrong.len().min(6)]);
    }

    /// and this one with one.
    #[test]
    fn a_walk_of_changes_under_has_paints_what_a_full_repaint_paints() {
        let wrong = walk_checked(false, true).wrong;
        assert!(wrong.is_empty(), "{:?}", &wrong[..wrong.len().min(6)]);
    }

    /// The control is the damage taken from the nodes the change was made
    /// on: it leaves what a sibling's rule changed unpainted,
    #[test]
    fn a_walk_by_touch_leaves_what_a_siblings_rule_changed() {
        assert!(!walk_checked(true, false).wrong.is_empty());
    }

    /// except where a rule through `:has()` makes it repaint everything.
    #[test]
    fn a_walk_by_touch_under_has_paints_what_a_full_repaint_paints() {
        let wrong = walk_checked(true, true).wrong;
        assert!(wrong.is_empty(), "{:?}", &wrong[..wrong.len().min(6)]);
    }

    /// A list as large as the surface with `animation` on it, shown for
    /// three quarters of a second in steps of a frame. Then a square of 20 px in it
    /// changes colour, twice: the pixels handed out for each change, and
    /// how many channels of the last frame differ from a full repaint.
    fn changes_after(animation: &str) -> ([Vec<u64>; 2], usize) {
        let mut h = host();
        h.set_refresh_rate(120_000);
        let html = format!(
            "<style>body{{margin:0}} @keyframes fade{{from{{opacity:0}}}} \
             @keyframes slide{{from{{transform:translateX(300px)}}}} \
             @keyframes stay{{to{{transform:translateX(300px)}}}} \
             #list{{height:520px;background:#234;animation:{animation}}} \
             #dot{{width:20px;height:20px;background:#f00}}</style>\
             <div id=list>a list<div id=dot></div></div>"
        );
        h.handle(&cmd(&[("a", "doc"), ("s", "x")], &html));
        h.handle(&cmd(
            &[("a", "place"), ("s", "x"), ("c", "90"), ("r", "26")],
            "",
        ));
        // Ahead of the real clock, so that only this test moves time.
        let mut t = Instant::now() + Duration::from_secs(1000);
        for _ in 0..90 {
            h.animate(t);
            render(&mut h);
            t += Duration::from_micros(8333);
        }
        let mut px = [Vec::new(), Vec::new()];
        for (px, colour) in px.iter_mut().zip(["#0f0", "#00f"]) {
            h.handle(&delta("dot", "style", &format!("background:{colour}")));
            h.animate(t);
            *px = handed(&mut h);
            t += Duration::from_micros(8333);
        }
        let f = h.frame("x").unwrap();
        let partial = Frame {
            width: f.width,
            height: f.height,
            rgba: f.rgba.clone(),
            generation: 0,
            timings: f.timings,
        };
        h.repaint();
        render(&mut h);
        (px, off(&partial, h.frame("x").unwrap()))
    }

    /// An animation that is over moves nothing: the first change after it
    /// paints what changed, as every later one does and about what it
    /// would with no animation, not the animated element again.
    #[test]
    fn a_change_after_an_animation_is_over_paints_what_changed() {
        let (control, differ) = changes_after("none");
        assert_eq!(differ, 0, "no animation");
        assert_eq!(control[0], control[1], "no animation");
        assert!(control[0].iter().sum::<u64>() < 4000, "{control:?}");
        for animation in [
            "fade 250ms step-end",
            "fade 250ms linear",
            "fade 250ms step-end both",
            "slide 250ms ease-out",
            "slide 250ms ease-out 2 alternate",
            // Its end is not where the element rests without it.
            "stay 250ms ease-out forwards",
            "stay 250ms ease-out both",
            "stay 250ms ease-out",
        ] {
            let (px, differ) = changes_after(animation);
            assert_eq!(differ, 0, "{animation}: channels off a full repaint");
            // Where the list rests moved, the square's rectangle is cut
            // elsewhere: small as the control's, and the same both times.
            assert_eq!(px[0], px[1], "{animation}");
            assert!(px[0].iter().sum::<u64>() < 4000, "{animation}: {px:?}");
        }
    }

    /// An animation taken off its element mid-way moves it once more, to
    /// where it rests without it: each frame from there on is the one a
    /// full repaint paints, and so is the one after an animation has
    /// played to an end that is not the element's rest.
    #[test]
    fn an_animation_that_ends_or_is_taken_off_gets_its_last_repaint() {
        for (animation, frames, off_by) in [
            ("slide 30s linear", 20, Some("animation:none")),
            ("stay 30s linear forwards", 20, Some("animation:none")),
            (
                "stay 30s linear",
                20,
                Some("animation:stay 1s linear reverse"),
            ),
            ("stay 250ms ease-out forwards", 27, None),
            ("stay 250ms ease-out", 27, None),
            ("fade 250ms linear", 27, None),
        ] {
            // The frames around its end (the 30th, where it plays out), each in a run
            // of its own: only partial paints lead up to the one compared.
            for after in 1..=6 {
                let mut h = host();
                h.set_refresh_rate(120_000);
                let html = format!(
                    "<style>body{{margin:0}} @keyframes fade{{from{{opacity:0}}}} \
                     @keyframes slide{{from{{transform:translateX(300px)}}}} \
                     @keyframes stay{{to{{transform:translateX(300px)}}}} \
                     #list{{width:400px;height:300px;background:#234;animation:{animation}}}</style>\
                     <div id=list>a list</div>"
                );
                h.handle(&cmd(&[("a", "doc"), ("s", "x")], &html));
                h.handle(&cmd(
                    &[("a", "place"), ("s", "x"), ("c", "90"), ("r", "26")],
                    "",
                ));
                let mut t = Instant::now() + Duration::from_secs(1000);
                let mut step = |h: &mut Host| {
                    h.animate(t);
                    render(h);
                    t += Duration::from_micros(8333);
                };
                for _ in 0..frames {
                    step(&mut h);
                }
                if let Some(style) = off_by {
                    h.handle(&delta("list", "style", style));
                }
                for _ in 0..after {
                    step(&mut h);
                }
                let f = h.frame("x").unwrap();
                let partial = Frame {
                    width: f.width,
                    height: f.height,
                    rgba: f.rgba.clone(),
                    generation: 0,
                    timings: f.timings,
                };
                h.repaint();
                render(&mut h);
                let n = off(&partial, h.frame("x").unwrap());
                assert_eq!(n, 0, "{animation}, {off_by:?}, frame {after} after");
            }
        }
    }

    /// A delta starts an animation that moves a resting box on a large
    /// surface. How many channels differ from a full repaint: a frame and
    /// three frames after the delta, when the animation is over, and after
    /// a small change elsewhere then. (An animation's second frame keeps
    /// its first pose, a document's own as well, and a repaint then shows
    /// the next: that is the time of the two pictures, and not compared.)
    fn left_behind(animation: &str) -> [usize; 4] {
        let run = |frames: usize, change: bool| {
            let mut h = host();
            h.set_refresh_rate(120_000);
            let html = "<style>body{margin:0} \
                 @keyframes slide{from{transform:translateX(300px)}} \
                 @keyframes stay{to{transform:translateX(300px)}} \
                 #list{height:520px;background:#234} \
                 #box{width:100px;height:100px;background:#fc0} \
                 #dot{margin-top:200px;width:20px;height:20px;background:#f00}</style>\
                 <div id=list><div id=box>a box</div><div id=dot></div></div>";
            h.handle(&cmd(&[("a", "doc"), ("s", "x")], html));
            h.handle(&cmd(
                &[("a", "place"), ("s", "x"), ("c", "90"), ("r", "26")],
                "",
            ));
            let mut t = Instant::now() + Duration::from_secs(1000);
            let mut step = |h: &mut Host| {
                h.animate(t);
                render(h);
                t += Duration::from_micros(8333);
            };
            for _ in 0..5 {
                step(&mut h);
            }
            h.handle(&delta("box", "style", &format!("animation:{animation}")));
            for _ in 0..frames {
                step(&mut h);
            }
            if change {
                h.handle(&delta("dot", "style", "background:#0f0"));
                step(&mut h);
            }
            let f = h.frame("x").unwrap();
            let partial = Frame {
                width: f.width,
                height: f.height,
                rgba: f.rgba.clone(),
                generation: 0,
                timings: f.timings,
            };
            h.repaint();
            render(&mut h);
            off(&partial, h.frame("x").unwrap())
        };
        [run(1, false), run(3, false), run(45, false), run(45, true)]
    }

    /// An animation that a delta starts leaves nothing behind: not while
    /// it plays, not when it is over, and not after the next change,
    /// which paints only what changed and has nothing of it to wipe.
    #[test]
    fn an_animation_that_a_delta_starts_leaves_nothing_behind() {
        let all: Vec<_> = [
            "slide 250ms linear",
            "stay 250ms linear",
            "stay 250ms linear forwards",
        ]
        .into_iter()
        .map(|a| (a, left_behind(a)))
        .collect();
        for (animation, left) in &all {
            assert_eq!(*left, [0; 4], "{animation}; all: {all:?}");
        }
    }

    enum Step {
        /// A delta that sets an attribute: target, name, value.
        Attr(&'static str, &'static str, &'static str),
        /// The stylesheet resource, sent again with this text.
        Sheet(&'static str),
        /// Frames with nothing sent.
        Frames(u32),
    }

    /// A box that a paused animation holds, in a parent it is larger than
    /// and moves out of, stepped as `steps` say, a frame after each. For each number of steps from the first, in a run
    /// of its own: how many channels of the last frame differ from a full
    /// repaint, and where the box's left edge is.
    fn stepped(css: &str, own: &str, steps: &[Step]) -> Vec<(usize, i64)> {
        (1..=steps.len())
            .map(|n| {
                let mut h = host();
                h.set_refresh_rate(120_000);
                let sheet =
                    |text: &str| cmd(&[("a", "res"), ("id", "own"), ("type", "text/css")], text);
                h.handle(&sheet(own));
                let html = format!(
                    "<link rel=\"stylesheet\" href=\"cid:own\"/>\
                     <style>body{{margin:0}} \
                     @keyframes stay{{to{{transform:translateX(300px)}}}} \
                     #list{{height:520px;background:#234}} #wrap{{width:10px;height:10px}} \
                     #box{{width:100px;height:100px;background:#fc0}} {css}</style>\
                     <div id=list><div id=wrap><div id=box>a box</div></div></div>"
                );
                h.handle(&cmd(&[("a", "doc"), ("s", "x")], &html));
                h.handle(&cmd(
                    &[("a", "place"), ("s", "x"), ("c", "90"), ("r", "26")],
                    "",
                ));
                let mut t = Instant::now() + Duration::from_secs(1000);
                let mut step = |h: &mut Host| {
                    h.animate(t);
                    render(h);
                    t += Duration::from_micros(8333);
                };
                for _ in 0..5 {
                    step(&mut h);
                }
                for s in &steps[..n] {
                    match s {
                        Step::Attr(id, k, v) => {
                            h.handle(&delta(id, k, v));
                            step(&mut h);
                        }
                        Step::Sheet(text) => {
                            h.handle(&sheet(text));
                            step(&mut h);
                        }
                        Step::Frames(n) => (0..*n).for_each(|_| step(&mut h)),
                    }
                }
                let f = h.frame("x").unwrap();
                let partial = Frame {
                    width: f.width,
                    height: f.height,
                    rgba: f.rgba.clone(),
                    generation: 0,
                    timings: f.timings,
                };
                h.repaint();
                render(&mut h);
                let f = h.frame("x").unwrap();
                let row = 50 * f.width as usize * 4;
                let edge = (0..f.width as usize)
                    .find(|x| f.rgba[row + x * 4..row + x * 4 + 3] == [0xff, 0xcc, 0x00])
                    .map_or(-1, |x| x as i64);
                (off(&partial, f), edge)
            })
            .collect()
    }

    /// A paused animation that the program steps itself moves its box in
    /// the resolve like one that plays: by its delay in the box's own
    /// style, by a custom property of a parent's, by its stylesheet sent
    /// again, and when it was paused in the middle of playing, stepped,
    /// and set running again. Each frame is the one a full repaint paints.
    #[test]
    fn a_paused_animation_that_is_stepped_is_painted_where_it_was_and_is() {
        use Step::{Attr, Frames, Sheet};
        let paused = "animation:stay 1s linear paused both";
        let none = "#none{color:red}";
        let cases: [(&str, String, &str, Vec<Step>); 4] = [
            (
                "its own delay",
                format!("#box{{{paused}}}"),
                none,
                vec![
                    Attr("box", "style", "animation-delay:-0.1s"),
                    Attr("box", "style", "animation-delay:-0.2s"),
                    Attr("box", "style", "animation-delay:-0.3s"),
                    Attr("box", "style", "animation-delay:-0.4s"),
                    Attr("box", "style", "animation-delay:-0.5s"),
                    Attr("box", "style", "animation-delay:-0.4s"),
                    Attr("box", "style", "animation-delay:-0.3s"),
                    Attr("box", "style", "animation-delay:-0.2s"),
                    Attr("box", "style", "animation-delay:-0.1s"),
                    Attr("box", "style", "animation-delay:0s"),
                ],
            ),
            (
                "a parent's custom property",
                format!("#wrap{{--p:0}} #box{{{paused};animation-delay:calc(var(--p) * -1s)}}"),
                none,
                vec![
                    Attr("wrap", "style", "--p:0.1"),
                    Attr("wrap", "style", "--p:0.2"),
                    Attr("wrap", "style", "--p:0.3"),
                    Attr("wrap", "style", "--p:0.4"),
                    Attr("wrap", "style", "--p:0.5"),
                    Attr("wrap", "style", "--p:0.4"),
                    Attr("wrap", "style", "--p:0.3"),
                    Attr("wrap", "style", "--p:0.2"),
                    Attr("wrap", "style", "--p:0.1"),
                    Attr("wrap", "style", "--p:0"),
                ],
            ),
            (
                "its stylesheet sent again",
                String::new(),
                "#box{animation:stay 1s linear paused both}",
                vec![
                    Sheet("#box{animation:stay 1s linear paused both;animation-delay:-0.1s}"),
                    Sheet("#box{animation:stay 1s linear paused both;animation-delay:-0.2s}"),
                    Sheet("#box{animation:stay 1s linear paused both;animation-delay:-0.3s}"),
                    Sheet("#box{animation:stay 1s linear paused both;animation-delay:-0.4s}"),
                    Sheet("#box{animation:stay 1s linear paused both;animation-delay:-0.5s}"),
                    Sheet("#box{animation:stay 1s linear paused both;animation-delay:-0.4s}"),
                    Sheet("#box{animation:stay 1s linear paused both;animation-delay:-0.3s}"),
                    Sheet("#box{animation:stay 1s linear paused both;animation-delay:-0.2s}"),
                    Sheet("#box{animation:stay 1s linear paused both;animation-delay:-0.1s}"),
                    Sheet("#box{animation:stay 1s linear paused both;animation-delay:0s}"),
                ],
            ),
            (
                "paused in the middle of playing",
                "#box{animation:stay 1s linear both}".to_string(),
                none,
                vec![
                    Frames(10),
                    Attr("box", "style", "animation-play-state:paused"),
                    Frames(2),
                    Attr(
                        "box",
                        "style",
                        "animation-play-state:paused;animation-delay:-0.3s",
                    ),
                    Attr(
                        "box",
                        "style",
                        "animation-play-state:paused;animation-delay:-0.5s",
                    ),
                    Attr(
                        "box",
                        "style",
                        "animation-play-state:paused;animation-delay:-0.2s",
                    ),
                    Attr(
                        "box",
                        "style",
                        "animation-play-state:paused;animation-delay:-0.4s",
                    ),
                    Attr(
                        "box",
                        "style",
                        "animation-play-state:paused;animation-delay:-0.1s",
                    ),
                    Attr("box", "style", "animation-play-state:running"),
                    Frames(3),
                    Frames(3),
                ],
            ),
        ];
        let all: Vec<_> = cases
            .iter()
            .map(|(name, css, own, steps)| (*name, stepped(css, own, steps)))
            .collect();
        for (name, got) in &all {
            let mut places: Vec<_> = got.iter().map(|g| g.1).collect();
            places.sort_unstable();
            places.dedup();
            assert!(places.len() >= 4, "{name}: the box is moved: {got:?}");
            let differ: Vec<_> = got.iter().map(|g| g.0).collect();
            assert!(differ.iter().all(|n| *n == 0), "{name}: {got:?}");
        }
    }

    /// The control of the count above: while an animation plays, a change
    /// in what it moves is painted where the element was and where it is.
    #[test]
    fn a_change_while_an_animation_plays_is_painted_with_it() {
        let (px, differ) = changes_after("slide 30s linear");
        assert_eq!(differ, 0);
        assert!(px[0].iter().sum::<u64>() > 100_000, "{px:?}");
    }

    #[test]
    fn transitioning_cards_repaint_where_they_were() {
        let mut h = host();
        let mut r = Rng(0x9e37_79b9_7f4a_7c15);
        let mut html = String::from(DOC);
        for i in 0..CARDS {
            let (style, class) = card(&mut r);
            html.push_str(&format!(
                "<div id=c{i} class='{class}' style='{style}'>card {i}</div>"
            ));
        }
        h.handle(&cmd(&[("a", "doc"), ("s", "x")], &html));
        h.handle(&cmd(
            &[("a", "place"), ("s", "x"), ("c", "90"), ("r", "26")],
            "",
        ));
        // Ahead of the real clock, so that only this test moves time.
        let mut t = Instant::now() + Duration::from_secs(1000);
        h.animate(t);
        render(&mut h);
        let mut worst = (0, String::new());
        for shuffle in 0..6 {
            for i in 0..CARDS {
                if r.next() < 0.5 {
                    let (style, class) = card(&mut r);
                    let id = format!("c{i}");
                    h.handle(&delta(&id, "style", &style));
                    h.handle(&delta(&id, "class", &class));
                }
            }
            // A second at 144 Hz: the .7 s transitions run out.
            for _ in 0..144 {
                t += Duration::from_micros(6944);
                h.animate(t);
                render(&mut h);
            }
            let f = h.frame("x").unwrap();
            let partial = Frame {
                width: f.width,
                height: f.height,
                rgba: f.rgba.clone(),
                generation: 0,
                timings: f.timings,
            };
            h.repaint();
            render(&mut h);
            let n = off(&partial, h.frame("x").unwrap());
            if n > worst.0 {
                worst = (n, format!("shuffle {shuffle}"));
            }
        }
        assert_eq!(
            worst.0, 0,
            "{}: {} channels differ from a full repaint",
            worst.1, worst.0
        );
    }
}
