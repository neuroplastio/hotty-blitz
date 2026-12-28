//! Input from the host and events for the program (SPEC §9, §10).
//!
//! The host hands pointer positions and keys to a surface. The surface's
//! document runs HTML's default actions locally (hover, focus, typing into
//! inputs, toggling checkboxes and `<details>`), and what the program must
//! hear about comes back as [`Event`]s encoded for its stdin.

use crate::Effect;
use crate::body::{self, Detail};
use hotty::keys;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerKind {
    Move,
    Down,
    Up,
    /// Pointer left the surface.
    Leave,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub super_: bool,
}

impl Mods {
    /// The modifier keys held as an event's `mods` carries them (SPEC §9):
    /// 1 shift, 2 alt, 4 ctrl, 8 super; `None` when none is held, as the
    /// field is then left out.
    pub fn bits(&self) -> Option<u8> {
        let bits = u8::from(self.shift)
            | u8::from(self.alt) << 1
            | u8::from(self.ctrl) << 2
            | u8::from(self.super_) << 3;
        (bits != 0).then_some(bits)
    }
}

/// A key, decoded by the host from whatever the terminal sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyName {
    /// Text to insert (a printable key, already shifted).
    Char(String),
    Enter,
    Tab,
    Backspace,
    Delete,
    Escape,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Space,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub name: KeyName,
    pub mods: Mods,
    /// The names the press has (SPEC §10.4), canonical, the physical one
    /// first; empty for the one name [`Key::spec_name`] gives.
    pub names: Vec<String>,
}

impl Key {
    /// A key with the one name its [`KeyName`] and modifiers give.
    pub fn new(name: KeyName, mods: Mods) -> Key {
        Key {
            name,
            mods,
            names: Vec::new(),
        }
    }

    /// The key as hotty SPEC §10.4 names it, the name a keymap looks up
    /// (`ctrl+a`, `alt+arrow_left`, `shift+a`): a character, or the physical
    /// key where it has none. `None` for a key with no name here.
    pub fn spec_name(&self) -> Option<String> {
        let m = self.mods;
        let bits = keys::KeyParts::new(m.super_, m.ctrl, m.alt, m.shift, "").mods;
        let value = match &self.name {
            KeyName::Char(s) => return Some(keys::char_key(bits, s)),
            KeyName::Space => "space",
            KeyName::Enter => "enter",
            KeyName::Tab => "tab",
            KeyName::Backspace => "backspace",
            KeyName::Delete => "delete",
            KeyName::Escape => "escape",
            KeyName::Left => "arrow_left",
            KeyName::Right => "arrow_right",
            KeyName::Up => "arrow_up",
            KeyName::Down => "arrow_down",
            KeyName::Home => "home",
            KeyName::End => "end",
            KeyName::PageUp => "page_up",
            KeyName::PageDown => "page_down",
            KeyName::Other => return None,
        };
        Some(
            keys::KeyParts {
                mods: bits,
                value: value.into(),
            }
            .name(),
        )
    }

    /// The names a keymap looks up for the press (SPEC §10.4), the physical
    /// one first: those it has, else the one [`Key::spec_name`] gives.
    pub fn names(&self) -> Vec<String> {
        if self.names.is_empty() {
            self.spec_name().into_iter().collect()
        } else {
            self.names.clone()
        }
    }

    /// The key a name of hotty SPEC §10.4 names (as [`keys::decode_keys`]
    /// reads it from what the terminal sent); `None` for a name that does
    /// not parse.
    pub fn from_spec_name(name: &str) -> Option<Key> {
        Key::pressed(name, "")
    }

    /// The key a press is, as the user pressed it (SPEC §10.4): its physical
    /// name (`ctrl+key_w`) and the other, the character it types (`ctrl+w`)
    /// or, for a modifier tapped alone, its modifier key (`shift`), each
    /// possibly empty. `None` when neither parses.
    pub fn pressed(physical: &str, other: &str) -> Option<Key> {
        let (p, o) = (keys::parse_key(physical), keys::parse_key(other));
        let mut names: Vec<String> = Vec::new();
        for n in [&p, &o].into_iter().flatten() {
            if !names.contains(n) {
                names.push(n.clone());
            }
        }
        // The key is what the character is, else what the place is.
        let parts = |n: &Option<String>| n.as_deref().map(keys::KeyParts::split);
        let k = parts(&o)
            .filter(|k| k.kind() != keys::Kind::Modifier)
            .or_else(|| parts(&p))
            .or_else(|| parts(&o))?;
        let name = match (k.kind(), k.value.as_str()) {
            (keys::Kind::Modifier, _) => KeyName::Other,
            (_, "space") => KeyName::Space,
            (_, "enter" | "numpad_enter") => KeyName::Enter,
            (_, "tab") => KeyName::Tab,
            (_, "backspace") => KeyName::Backspace,
            (_, "delete") => KeyName::Delete,
            (_, "escape") => KeyName::Escape,
            (_, "arrow_left") => KeyName::Left,
            (_, "arrow_right") => KeyName::Right,
            (_, "arrow_up") => KeyName::Up,
            (_, "arrow_down") => KeyName::Down,
            (_, "home") => KeyName::Home,
            (_, "end") => KeyName::End,
            (_, "page_up") => KeyName::PageUp,
            (_, "page_down") => KeyName::PageDown,
            (keys::Kind::Character, v) => {
                KeyName::Char(keys::key_text(&k.name()).unwrap_or_else(|| v.to_string()))
            }
            _ => KeyName::Other,
        };
        let mut key = Key::new(
            name,
            Mods {
                shift: k.shift(),
                ctrl: k.ctrl(),
                alt: k.alt(),
                super_: k.super_(),
            },
        );
        // The one name a key has is what `spec_name` gives.
        if key.names() != names {
            key.names = names;
        }
        Some(key)
    }
}

#[derive(Debug, Default)]
pub struct KeyOutcome {
    /// The focused element used the key. If false, forward it to the program.
    pub consumed: bool,
    pub effects: Vec<Effect>,
}

/// What became of a wheel ([`crate::Host::wheel`]).
#[derive(Debug, Default)]
pub struct WheelOutcome {
    /// The surface took it. If false, the host handles it as over the cells.
    pub taken: bool,
    pub effects: Vec<Effect>,
}

/// What became of a mouse button ([`crate::Host::button`]).
#[derive(Debug, Default)]
pub struct ButtonOutcome {
    /// True for a button the surface took, including swallowed presses
    /// and releases during a surface gesture.
    pub taken: bool,
    pub effects: Vec<Effect>,
}

/// A finger's phase, as the terminal reports a touch ([`crate::Host::touch`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchPhase {
    /// The first finger touched: a touch begins.
    Down,
    /// It moved.
    Move,
    /// It lifted.
    Up,
    /// A second finger touched, or the platform cancelled the touch: the
    /// rest of the gesture is the terminal's, until the next `Down`.
    Cancel,
    /// The terminal took the touch for a long press: it never drags.
    LongPress,
}

/// Whose a touch is, so far ([`crate::Host::touch`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Touch {
    /// The terminal's: it scrolls with the touch, or taps or long-presses
    /// with it, as with any touch.
    #[default]
    Terminal,
    /// Not decided yet: it may still drag. The terminal holds it, neither
    /// scrolling with it nor taking it for a long press's moves.
    Undecided,
    /// The surface's: it drags (SPEC §9.1). The terminal does nothing with
    /// it.
    Surface,
}

/// What became of a touch's phase ([`crate::Host::touch`]).
#[derive(Debug, Default)]
pub struct TouchOutcome {
    pub touch: Touch,
    pub effects: Vec<Effect>,
}

/// Whose a touch on the cells is, so far ([`crate::Host::cells_touch`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CellsTouch {
    /// The terminal's: it scrolls with the touch, or taps or long-presses
    /// with it, as with any touch.
    #[default]
    Terminal,
    /// It began in an area of the program's (SPEC §9.6) and may still
    /// drag: the terminal holds it, neither scrolling with it nor taking
    /// it for a tap.
    Undecided,
    /// The program's mouse (SPEC §9.6): the terminal makes the reports
    /// that come with it, and does nothing else with the touch.
    Mouse,
}

/// A report of the mouse's primary button that the terminal makes for a
/// finger in the cells (SPEC §9.6), as it reports the mouse's: in the
/// program's mode and encoding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MouseReport {
    /// `Down`, `Move` (with the button held) or `Up`.
    pub kind: PointerKind,
    /// Where, in device pixels from the top left of the screen's cells, as
    /// the touch was given: for the press, where the touch began.
    pub x: f32,
    pub y: f32,
    /// The cell that is, counted from 0 at the screen's top left: negative,
    /// or past the screen, where the finger is off it.
    pub c: i64,
    pub r: i64,
    /// The keys held, as the touch was given: the terminal leaves out one
    /// with which it keeps a mouse press for itself, such as Shift where
    /// Shift and a press select (SPEC §9.6).
    pub mods: Mods,
}

/// What became of a phase of a touch on the cells
/// ([`crate::Host::cells_touch`]).
#[derive(Debug, Default)]
pub struct CellsTouchOutcome {
    pub touch: CellsTouch,
    /// The reports to make of the mouse, in order.
    pub mouse: Vec<MouseReport>,
    /// Events for the program: a press on the cells gives the keyboard
    /// back (SPEC §10.1), and a touch on a surface that never lifted ends
    /// its drag when this one begins.
    pub effects: Vec<Effect>,
}

/// Something the program should hear about.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub kind: &'static str,
    /// The id of the element it names; empty where none is meant.
    pub target: String,
    /// Its body, a msgpack map (SPEC §9); none for a kind that has none.
    pub detail: Option<Detail>,
}

impl Event {
    pub fn encode(&self, surface: &str) -> Vec<u8> {
        // `t` names an element, and is absent where none is meant (SPEC §9).
        let mut e = body::event(self.kind, Some(surface), &self.target, self.detail.as_ref());
        // The kind of pointer the input under way is of (SPEC §9), which
        // the hotty crate writes on the kinds that carry it.
        if e.pointer.is_empty()
            && let Some(kind) = VIA.get()
        {
            e.pointer = kind.to_string();
        }
        let version = match self.detail {
            Some(body::Detail::Gesture { angle: true, .. }) => "0.11",
            _ => hotty::VERSION,
        };
        hotty::host::encode_event_in(&e, version).into_bytes()
    }
}

thread_local! {
    /// The kind of pointer of the input the host is handling (SPEC §9:
    /// `pointer`): none from the keyboard, and outside
    /// an input.
    static VIA: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// The input under way is of the kind of pointer `kind` until it is
/// dropped ([`Event::encode`]).
pub(crate) struct Via(Option<&'static str>);

/// The kind of pointer of the input under way.
pub(crate) fn pointer_kind() -> Option<&'static str> {
    VIA.get()
}

pub(crate) fn via(kind: Option<&'static str>) -> Via {
    Via(VIA.replace(kind))
}

impl Drop for Via {
    fn drop(&mut self) {
        VIA.set(self.0);
    }
}

/// When the pointer input under way happened, on the host's clock and on
/// the device's where it times its input, and a pen's pressure: what a
/// precise drag's points carry (SPEC §9.1).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stamp {
    pub at: std::time::Instant,
    pub time: Option<u32>,
    pub pressure: Option<f32>,
}

impl Stamp {
    /// Now, with what `p`'s device said of it: a pressure only from a pen.
    pub fn of(p: &PointerInput) -> Stamp {
        Stamp {
            at: std::time::Instant::now(),
            time: p.time,
            pressure: p.pressure.filter(|_| p.device == Device::Pen),
        }
    }

    /// The milliseconds from `press` to this: on the device's clock where
    /// it timed both, else on the host's.
    pub fn ms_since(&self, press: &Stamp) -> i64 {
        match (press.time, self.time) {
            (Some(t0), Some(t)) => i64::from(t.wrapping_sub(t0)),
            _ => self.at.saturating_duration_since(press.at).as_millis() as i64,
        }
    }
}

thread_local! {
    /// The stamp of the pointer input the host is handling.
    static STAMP: std::cell::Cell<Option<Stamp>> = const { std::cell::Cell::new(None) };
}

/// The input under way has the stamp `s` until it is dropped.
pub(crate) struct Stamped(Option<Stamp>);

pub(crate) fn stamped(s: Stamp) -> Stamped {
    Stamped(STAMP.replace(Some(s)))
}

impl Drop for Stamped {
    fn drop(&mut self) {
        STAMP.set(self.0);
    }
}

/// The stamp of the input under way: now, with nothing from a device,
/// outside one.
pub(crate) fn stamp() -> Stamp {
    STAMP.get().unwrap_or(Stamp {
        at: std::time::Instant::now(),
        time: None,
        pressure: None,
    })
}

/// What made a pointer's input (SPEC §9: the kind of pointer).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Device {
    /// A mouse, a trackpoint: `"mouse"`.
    #[default]
    Mouse,
    /// A pen or a stylus: `"pen"`.
    Pen,
    /// A finger on a touchscreen: `"touch"`.
    Touch,
    /// A touchpad's pointer, its buttons, its scroll and its pinch:
    /// `"mouse"`, as the DOM has it.
    Touchpad,
}

impl Device {
    /// The kind of pointer a program hears (SPEC §9).
    pub fn kind(self) -> &'static str {
        match self {
            Device::Mouse | Device::Touchpad => hotty::POINTER_MOUSE,
            Device::Pen => hotty::POINTER_PEN,
            Device::Touch => hotty::POINTER_TOUCH,
        }
    }
}

/// A pointer's phase, as the platform reports it ([`crate::Host::input`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// A button pressed, or a finger touched.
    Down,
    /// It moved.
    #[default]
    Move,
    /// The button released, or the finger lifted.
    Up,
    /// The platform cancelled the finger, or the host lost the pointer.
    Cancel,
    /// The mouse or the pen left the surface (onto the cells, another
    /// surface, a part it lets through, or out of the window).
    Leave,
    /// The terminal took a finger for a long press.
    Hold,
}

/// One pointer input ([`crate::Host::input`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PointerInput {
    pub device: Device,
    /// A finger's id, which the platform gives it from its touch to its
    /// lift (GDK's event sequence, AppKit's touch identity); 0 for the
    /// mouse and the pen.
    pub id: u64,
    pub phase: Phase,
    /// Device pixels from the top left of the surface (of the one a touch
    /// began on, or the screen's cells for one that began there), even
    /// outside it.
    pub x: f32,
    pub y: f32,
    /// The button pressed or released, as the DOM numbers it: 0 the
    /// primary, 1 the middle, 2 the secondary, 3 back, 4 forward, 6 on.
    pub button: u32,
    pub mods: Mods,
    /// The platform's count of a press and its release in a run of
    /// clicks; 0 when it does not know.
    pub count: u32,
    /// A secondary press is the platform's context gesture rather than a
    /// button: a pen's barrel, or Control with the primary on macOS.
    pub context: bool,
    /// A touch on the cells: the program has the terminal report the
    /// mouse's buttons, and the terminal shows the screen, not its
    /// scrollback (SPEC §9.6). Read at the touch.
    pub reports: bool,
    pub at_screen: bool,
    /// The platform's time of the event, in ms on a clock of its own,
    /// where it gives one: a precise drag's points count from the press on
    /// it (SPEC §9.1).
    pub time: Option<u32>,
    /// A pen's pressure, from 0 to 1, where the platform reads it.
    pub pressure: Option<f32>,
}

/// What became of a pointer input ([`crate::Host::input`]).
#[derive(Debug, Default)]
pub struct InputOutcome {
    /// Whose a finger is, so far; [`Touch::Terminal`] for the mouse and
    /// the pen.
    pub touch: Touch,
    /// The mouse or the pen: a surface took the button, or swallowed it.
    pub taken: bool,
    /// The reports the terminal makes of its mouse for a finger in the
    /// cells (SPEC §9.6), in order.
    pub mouse: Vec<MouseReport>,
    pub effects: Vec<Effect>,
}

/// What a scroll's deltas count ([`ScrollInput`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollUnit {
    /// CSS pixels.
    #[default]
    Pixels,
    /// Lines: a cell's height down and its width across (SPEC §9.9).
    Lines,
    /// Pages: the height or the width of what the wheel is over.
    Pages,
}

/// A scroll's phase, where the platform has one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollPhase {
    /// None: a wheel's notch. Scrolls within 150 ms of each other are one
    /// gesture.
    #[default]
    None,
    /// The fingers touched the touchpad: a gesture begins.
    Begin,
    Update,
    /// The fingers lifted: the gesture ends, with their velocity.
    End,
    /// What the platform sends after a fling (AppKit's momentum phase): a
    /// scroll like an update.
    Momentum,
    /// The platform's momentum is over, or was cancelled (AppKit's momentum
    /// phase ended or cancelled). No scroll: a stage's camera is at rest
    /// (SPEC §9.12). An embedder that never says so is taken to have
    /// stopped 100 ms after its last momentum.
    MomentumEnd,
}

/// A wheel's turn, a touchpad's scroll, or a finger's pan the terminal
/// scrolls with ([`crate::Host::scroll`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollInput {
    /// The mouse for a wheel, the touchpad for its scroll, a touch for a
    /// finger's pan.
    pub device: Device,
    /// Where the pointer or the finger is, in device pixels of the surface.
    pub x: f32,
    pub y: f32,
    /// Positive towards the content's end: right and down.
    pub dx: f64,
    pub dy: f64,
    pub unit: ScrollUnit,
    /// The device scrolls by pixels (a touchpad, a free-spinning wheel),
    /// not by a wheel's notches.
    pub precise: bool,
    pub phase: ScrollPhase,
    /// At [`ScrollPhase::End`], the fingers' velocity as they lifted, in
    /// CSS pixels a second; zero otherwise.
    pub velocity: (f32, f32),
    pub mods: Mods,
}

/// What the terminal tells of a scroll or a pinch for the input over
/// cells (SPEC §9.13), beyond [`ScrollInput`] and [`PinchInput`]
/// ([`crate::Host::scroll_cells`], [`crate::Host::pinch_cells`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CellsInput {
    /// A touchpad's direct scroll whose `Begin` and `End` the platform
    /// tells, never guessed from a pause: one that may swipe over cells
    /// (`padswipe`).
    pub direct: bool,
    /// The platform cancelled the scroll or the pinch: a swipe or a
    /// gesture over cells ends with `cut`. With [`ScrollPhase::End`].
    pub cancel: bool,
    /// The terminal shows its scrollback, not the screen: no zone takes it.
    pub scrollback: bool,
    /// Over a surface, where the pointer is in device pixels of the
    /// screen's cells, for the zones beneath; none where the terminal does
    /// not say. Over the cells, the input's `x` and `y` are that.
    pub screen: Option<(f32, f32)>,
}

/// A touchpad's pinch's phase ([`PinchInput`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PinchPhase {
    #[default]
    Begin,
    Update,
    End,
    Cancel,
}

/// A touchpad's pinch or rotation ([`crate::Host::pinch`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PinchInput {
    pub phase: PinchPhase,
    /// The pointer, in device pixels of the surface.
    pub x: f32,
    pub y: f32,
    /// Since the begin: the fingers' spread over their spread then (1 at
    /// the begin), and their turn in degrees, clockwise, counted on past a
    /// whole turn.
    pub scale: f64,
    pub angle: f64,
    /// How far the fingers' centre moved since the last call, in device
    /// pixels, where the platform says (GTK); zero where it does not
    /// (AppKit).
    pub dx: f32,
    pub dy: f32,
    pub mods: Mods,
}

/// The pointers of the device the host draws on (SPEC §8, HOST.md §4.2),
/// which the media features `pointer`, `any-pointer`, `hover` and
/// `any-hover` follow ([`crate::Host::set_pointers`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pointers {
    /// The primary pointer: a mouse or a touchpad where the device has
    /// one (fine, and hovers), a touchscreen where it has nothing else
    /// (coarse, no hover). None: no pointer at all.
    pub primary: Option<Device>,
    /// Whether the device has a mouse, a touchpad or a trackpoint; a pen;
    /// a touchscreen.
    pub mouse: bool,
    pub pen: bool,
    pub touch: bool,
}

impl Default for Pointers {
    /// A mouse's, as when the host cannot tell (SPEC §8).
    fn default() -> Pointers {
        Pointers {
            primary: Some(Device::Mouse),
            mouse: true,
            pen: false,
            touch: false,
        }
    }
}
