//! One surface: a Blitz document, its placement size, its last frame, and the
//! glue that turns host input into DOM events and DOM events into hotty ones.

use crate::body::{Detail, MAX_INT, Steps, View};
use crate::feedback::{Feedback, Motion};
use crate::glide::Pace;
use crate::input::{self, Event, Key, KeyName, Mods, PointerKind};
use crate::policy::Policy;
use crate::scroll::{self, Route, Scroller};
use crate::{Config, Metrics, Rect, anim, delta, edit, net, paint, trace};
use anyrender::{ImageRenderer, PaintScene};
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::{
    BaseDocument, CopyStyleGetters as _, Document, DocumentConfig, EventDriver, EventHandler,
    FontContext, NodeId, ScrollSnapIntent, local_name,
};
use blitz_html::{DocumentHtmlParser, HtmlDocument, HtmlProvider};
use blitz_paint::paint_scene;
use blitz_traits::events::{
    BlitzInputEvent, BlitzKeyEvent, BlitzPointerEvent, BlitzPointerId, DomEvent, DomEventData,
    EventState, KeyState, MouseEventButton, MouseEventButtons, PointerCoords, PointerDetails,
    UiEvent,
};
use blitz_traits::navigation::{NavigationOptions, NavigationProvider};
use blitz_traits::net::Body;
use blitz_traits::shell::{ColorScheme, PointerCaps, Viewport};
use hotty::Op;
use hotty::keys;
use keyboard_types::{Code, Key as KbKey, Location, Modifiers, NamedKey};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use style::values::computed::UserSelect;
use stylo_dom::ElementState;

mod date;
mod feedback;
pub(crate) mod feedback_layers;
mod field;
mod glide;
mod pan;

pub use feedback::Look;

/// A surface's pixels: **premultiplied** RGBA8, `width`×`height`, row-major,
/// no padding. GPU hosts can upload it as is; [`Frame::straight`] converts
/// the part a host sends when it needs straight alpha (kitty graphics does).
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Bumped on every change.
    pub generation: u64,
    /// Where the last render's time went.
    pub timings: Timings,
}

impl Frame {
    /// Straight-alpha copy of rectangle `r`.
    pub fn straight(&self, r: Rect) -> Vec<u8> {
        let stride = self.width as usize * 4;
        let mut out = Vec::with_capacity((r.w * r.h * 4) as usize);
        for y in r.y..r.y + r.h {
            let start = y as usize * stride + r.x as usize * 4;
            out.extend_from_slice(&self.rgba[start..start + r.w as usize * 4]);
        }
        unpremultiply(&mut out);
        out
    }

    pub fn full(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: self.width,
            h: self.height,
        }
    }
}

/// What changed since the last frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Damage {
    /// Everything (first frame, or the size changed).
    Full,
    /// Only these rectangles (merged 64-pixel tiles).
    Rects(Vec<Rect>),
}

/// Microseconds per phase of the last render.
#[derive(Clone, Copy, Debug, Default)]
pub struct Timings {
    /// Style and layout (`resolve`), including pending resource messages.
    pub resolve_us: u32,
    /// Scene building and rasterization on the CPU.
    pub paint_us: u32,
    /// Reserved (alpha conversion moved to the host's send path).
    pub post_us: u32,
    /// Finding the damaged rectangle.
    pub diff_us: u32,
}

/// A document's base URL unless it declares one (SPEC §7.3). Nothing under
/// it is ever fetched (`fetch::fetchable`), and `.invalid` never resolves.
/// It is https because Blitz submits forms only for http(s), data and mailto
/// actions.
pub const BASE_URL: &str = "https://hotty.invalid/";

#[derive(Default)]
struct NavQueue(Mutex<Vec<NavigationOptions>>);

impl NavigationProvider for NavQueue {
    fn navigate_to(&self, options: NavigationOptions) {
        self.0.lock().unwrap().push(options);
    }
}

/// Where a test makes a surface's next render panic.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Fault {
    Style,
    Paint,
}

/// The nodes, `::before` and `::after` boxes among them, whose style names
/// a CSS animation: what a frame may move without anything mutating them.
fn css_animated(doc: &blitz_dom::BaseDocument) -> Vec<NodeId> {
    doc.tree()
        .iter()
        .filter(|(_, n)| {
            n.primary_styles().is_some_and(|s| {
                s.get_ui()
                    .animation_name_iter()
                    .any(|a| a.as_atom().is_some())
            })
        })
        .map(|(id, _)| id)
        .collect()
}

/// Render contexts by bucketed size, shared by a host's surfaces, so that
/// painting a rectangle does not allocate one (the fixed cost that dominated
/// small deltas). vello_cpu paints each context on a pool of worker threads
/// of its own, so the host keeps a few, the most recently used: kept per
/// surface, they were hundreds of idle threads once a program had shown a
/// few dozen surfaces.
///
/// A context also keeps the glyphs it drew (vello_cpu's outlines and
/// hinting instances, by font and size), which a surface of text fills at
/// a cost: a palette's first paint in a context of its own took 4.2 ms of
/// scene, against 1.2 in one that had drawn it (gov R-22). hottyterm's
/// chrome paints a pane ring's strips in six sizes and an overlay, which
/// with plx's palette and its box made nine sizes for eight contexts, and
/// the palette's context went between two openings. So a host keeps ten,
/// and a small paint takes the place of a small context, and a large one
/// of a large context once `LARGE_KEPT` are kept: small paints in more
/// sizes than fit do not push the large contexts out.
///
/// They also keep which glyphs draw nothing (`paint::Ink`), for every
/// surface's painter.
#[derive(Default)]
pub(crate) struct Renderers(Vec<RendererEntry>, paint::Ink);

type RendererEntry = (((u32, u32), bool), VelloCpuImageRenderer);

impl Renderers {
    /// How many contexts a host keeps: 16 worker threads at most, since
    /// vello_cpu gives a large context 4 and a small one none
    /// (mods/vello_cpu 0004, whose line between them is `LARGE`'s).
    const KEPT: usize = 10;
    /// How many of them may be large, and how many pixels make one.
    const LARGE_KEPT: usize = 4;
    const LARGE: u64 = 256 * 1024;

    fn large(bucket: (u32, u32)) -> bool {
        bucket.0 as u64 * bucket.1 as u64 >= Self::LARGE
    }

    /// Which of the contexts kept for `buckets` (least recently used first)
    /// goes to make room for one for `bucket`, if one must: the least
    /// recently used large one when as many as `LARGE_KEPT` are kept and
    /// `bucket` is large, or else the least recently used small one when
    /// `KEPT` are kept (there is one then, since at most `LARGE_KEPT` are
    /// large).
    fn evicted(buckets: &[(u32, u32)], bucket: (u32, u32)) -> Option<usize> {
        let large = buckets.iter().filter(|b| Self::large(**b)).count();
        let class = if Self::large(bucket) && large >= Self::LARGE_KEPT {
            true
        } else if buckets.len() >= Self::KEPT {
            false
        } else {
            return None;
        };
        Some(
            buckets
                .iter()
                .position(|b| Self::large(*b) == class)
                .unwrap_or(0),
        )
    }

    /// The context for `bucket`, made if there is none; it becomes the most
    /// recently used, and one goes as `evicted` says.
    pub(crate) fn ink(&mut self) -> &mut paint::Ink {
        &mut self.1
    }

    pub(crate) fn get(
        &mut self,
        bucket: (u32, u32),
        single: bool,
    ) -> (&mut VelloCpuImageRenderer, &mut paint::Ink) {
        let entry = match self.0.iter().position(|(k, _)| *k == (bucket, single)) {
            Some(i) => self.0.remove(i),
            None => {
                let kept: Vec<(u32, u32)> = self.0.iter().map(|(k, _)| k.0).collect();
                if let Some(i) = Self::evicted(&kept, bucket) {
                    self.0.remove(i);
                }
                let renderer = if single {
                    VelloCpuImageRenderer::new_single_threaded(bucket.0, bucket.1)
                } else {
                    VelloCpuImageRenderer::new(bucket.0, bucket.1)
                };
                ((bucket, single), renderer)
            }
        };
        self.0.push(entry);
        (&mut self.0.last_mut().expect("just pushed").1, &mut self.1)
    }
}

pub(crate) struct Surface {
    /// A panic the next render has here, for the tests of containment.
    #[cfg(test)]
    pub fault: Option<Fault>,
    doc: HtmlDocument,
    /// Where delta fragments are parsed (see delta.rs).
    parse_doc: BaseDocument,
    pub cols: u16,
    pub rows: u16,
    pub auto_rows: bool,
    pub placed: bool,
    /// Where it was placed whole: the cursor's column and row then.
    pub at: Option<(u16, u16)>,
    /// Its placement's `z`.
    pub z: i16,
    /// The plan of a stage (motion.rs), while it is placed as one.
    pub motion: Option<Box<crate::motion::Stage>>,
    /// The document of the stage it is a source of, whatever placed that.
    pub source_for: Option<usize>,
    /// Placed where nobody sees it (`Host::set_seen`): scrolled out of the
    /// terminal's view, or in a window that is hidden. What plays on it
    /// (CSS animations and transitions, animated images, a caret, fading
    /// scrollbars) asks for no frames until it is seen again, and then
    /// shows where it has got to by then.
    pub unseen: bool,
    /// The program asked for `press` (`p=1`, SPEC §5.2): every press in
    /// the window is reported, whatever it lands on.
    pub presses: bool,
    /// Its placement is a backdrop (`b=1`, hotty 0.6's V6-06): drawn under
    /// the cells, it takes no pointer and never has the keyboard. Like
    /// `z`, the placement's: each placement says it again.
    pub backdrop: bool,
    /// The program asked for `fit` (`f=1`, SPEC §5.2): the rows it last
    /// heard the document needs, the placement's own first.
    pub fit: Option<u16>,
    /// A `fit` the last render found, with the rows of its layout, for the
    /// host to send.
    pub fit_event: Option<u16>,
    /// The elements that ask for `view` (SPEC §9.5), `view` in their
    /// `data-on`, in tree order: found again after a delta changes the
    /// document.
    view_askers: Option<Vec<NodeId>>,
    /// The `view` the program last heard; none when it has heard none, so
    /// that the next frame tells it whatever it shows.
    view_heard: Option<View>,
    /// A `view` the last render found, with what its frame shows, for the
    /// host to send.
    pub view_event: Option<View>,
    /// A `view` is owed once the scroll that held it back comes to rest
    /// (SPEC §9.5): a frame was drawn while one moved.
    pub view_due: bool,
    /// The program asked for `hover` (`v=1`, SPEC §5.2, §9.4): where it
    /// last heard the pointer is, out first.
    pub hover: Option<Hovered>,
    /// The element with `move` the program last heard the pointer over,
    /// and what it heard (SPEC §9.4); none once it heard `out`.
    pub moving: Option<Moving>,
    pub dirty: bool,
    /// Which surface this is in the order of creation (the `a=doc` that
    /// created it, not one that replaced its document): among placements
    /// with the same z, a later one is above (SPEC §5.2).
    pub created: u32,
    /// The next render delivers the whole frame, changed or not: the host
    /// is showing the surface anew (a placement) and needs every pixel.
    pub redeliver: bool,
    pub frame: Frame,
    scratch: Vec<u8>,
    /// A frame's damage recorded once, over its rectangles' bounds, when
    /// it has many (`SHARED_FROM`): each is drawn from it, culled.
    shared: crate::rec::Recording,
    /// The previous painted frame contained a filter; start the next one on
    /// the zero-worker renderer and update the hint after its rectangles.
    last_filtered: bool,
    /// Paint in two stages (rec.rs), set while the surface renders away:
    /// what to call when its raster thread has a frame.
    piped: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    pipe: Option<crate::rec::Pipe>,
    /// `Host::cells_mark` when its last render was asked for, and of the
    /// render that its picture is of: its frame, or what it gave the
    /// embedder to compose instead (a scene, a camera, a pair of panes).
    pub(crate) asked: u64,
    pub(crate) drawn: u64,
    /// The frame, lent to be delivered while the surface renders away
    /// (`lend`): taken back before its pixels are read or written.
    lent: Option<std::sync::mpsc::Receiver<Frame>>,
    /// Pipes whatever the loop cache does, for the tests.
    #[cfg(test)]
    pub pipe_always: bool,
    /// Draws many rectangles in one render, or one each, whatever
    /// `union_pays` says.
    #[cfg(test)]
    pub union: Option<bool>,
    /// Never pipes, as a surface with a CSS animation for the loop cache
    /// to watch, for the tests.
    #[cfg(test)]
    pub pipe_never: bool,
    #[cfg(test)]
    paint_modes: Vec<bool>,
    /// What to repaint at the next render (paint.rs).
    damage: paint::Tracker,
    /// The styles a pan changes, as the last frame painted them
    /// (`pan.rs`): the next render may move its pixels.
    pan_start: Option<pan::PanStart>,
    /// How many times the document was resolved: a pan's styles taken
    /// before a resolve outside a render are not the painted ones.
    resolves: u64,
    /// The tests' control: damage as it was before a resolve said what it
    /// restyled, from the nodes a change was made on.
    #[cfg(test)]
    pub(crate) by_touch: bool,
    /// The tests' control: an element's scrollbars that fade, or that the
    /// pointer comes over, damage its whole extent, as they did.
    #[cfg(test)]
    pub(crate) bars_by_touch: bool,
    /// The root's scroll that `frame` shows, in whole device pixels: a
    /// render that finds it scrolled since moves those pixels rather than
    /// painting them again (`blit`). None: nothing painted to move.
    shown_scroll: Option<(i64, i64)>,
    /// The root's scroll, in CSS pixels, that `damage`'s records are
    /// relative to (`track_root_scroll`).
    tracked_scroll: (f64, f64),
    /// Renders that moved the frame's pixels (`blit`), and the pixels
    /// the last render painted.
    #[cfg(test)]
    blits: u32,
    #[cfg(test)]
    painted: u64,
    /// Renders that moved a pan's pixels (`pan.rs`).
    #[cfg(test)]
    shifts: u32,
    /// Renders that painted a pan with more than its translation changed
    /// as the boxes it changed (`pan.rs`, `caught_up`).
    #[cfg(test)]
    caught_ups: u32,
    /// Renders whose rectangles were drawn from one shared recording, and
    /// of those, the ones drawn in one render of it, piped or not.
    #[cfg(test)]
    pub(crate) shared_paints: u32,
    #[cfg(test)]
    pub(crate) union_paints: u32,
    /// Frames of a surface that could pipe painted on the render's own
    /// thread instead.
    #[cfg(test)]
    pub(crate) inline_paints: u32,
    viewport: (u32, u32, f32, bool, Media),
    /// The user's `prefers-reduced-motion` (Host::set_reduced_motion) and
    /// the device's pointers (Host::set_pointers): the viewport takes them
    /// at the next render.
    media: Media,
    /// How long a frame of the display shows (Host::set_refresh_rate):
    /// the cadence of a CSS animation and of a scrollbar's fade.
    frame_interval: std::time::Duration,
    nav: Arc<NavQueue>,
    /// The surface holds the keyboard (SPEC §10): granted by `a=focus`, or
    /// a click that focuses an element.
    keyboard: bool,
    /// Detached (SPEC §5.5): it reports nothing, never has the keyboard,
    /// and its form controls are disabled. Only a new document undoes it.
    detached: bool,
    /// A press decided focus, and its release keeps it (Surface::pointer):
    /// false after a press on a scrollbar's thumb.
    press: bool,
    /// The window its placement shows, in cells (SPEC §5.2): a drag's
    /// target is empty outside it (§9.1). None while it is not placed.
    pub window: Option<crate::Window>,
    /// A drag under way (SPEC §9.1), the pointer's whose slot is in use.
    drag: Option<Drag>,
    other_press: Option<OtherPress>,
    /// What the host shows of drags and gestures itself (SPEC §9.11), and
    /// whether the surface is paced, without which it shows none.
    feedback: Feedback,
    layers: feedback_layers::Presentation,
    /// The translation of drags a gesture is taking over (SPEC §9.11).
    carried: [f64; 2],
    /// The pointer whose press stopped a coast: its release clicks nothing.
    caught: Option<u64>,
    pub(crate) paced: bool,
    /// The pointer whose input the surface takes now (`use_slot`), its
    /// finger's number, and the other pointers' parts.
    slot: u64,
    finger: Option<u32>,
    parked: Vec<(u64, Slot)>,
    /// The session is 0.12's: before it there is no local feedback, and
    /// no `view` while something moves or ahead of it.
    pub v012: bool,
    /// The session asked for 0.13.
    pub v013: bool,
    /// A touch's tap is being passed as a press and a release
    /// (Host::touch): its press starts no drag (SPEC §9.1).
    pub tapping: bool,
    /// The press being passed is a long press's that drags
    /// (`data-drag="hold"`, SPEC §9.1): its drag's lift is no click.
    hold_press: bool,
    /// Where the pointer is, in CSS pixels, while it is over the surface.
    pointer_at: Option<(f32, f32)>,
    /// The focused text input and its value when it gained focus, for `change`.
    focus_value: Option<(NodeId, String)>,
    pub focus_events: Vec<Event>,
    /// The element the program knows has focus: the last `focus` named it,
    /// or the program's `a=focus` gave it (SPEC §10.1).
    told: Option<NodeId>,
    buttons: MouseEventButtons,
    started: std::time::Instant,
    /// The document's time as last rendered (`advance`), which the CSS
    /// animations and transitions run on: `resolve` resolves at it, and
    /// only a later `advance` moves it, so a test can render a document at
    /// any moment it names.
    tick: Instant,
    /// Where the last frame drawn (`render`) is on the display's grid
    /// ([`drawn_at`]), which the next frame of a CSS animation or
    /// transition counts from. Not `tick`: a resolve between frames (a
    /// pointer's hit test, a scroll) moves that, and a pointer moving
    /// faster than frames come would otherwise push the next one out for
    /// as long as it moves.
    framed: Instant,
    /// The nodes a CSS animation or transition moved at the last resolve:
    /// the next one records where they paint before it moves them again.
    animated: Vec<NodeId>,
    /// Infinite animations played from memory once seen whole (`loops`).
    loops: crate::loops::Loops,
    /// The last `advance` found nothing due but a CSS animation's frame,
    /// and nothing else has asked for one since.
    anim_only: bool,
    /// The damage the last paint asked for, before any widening to the
    /// whole frame; `None` when the frame was whole.
    asked_rects: Option<Vec<Rect>>,
    /// The part of it with causes besides animation, and the nodes those
    /// changed; `None` when the frame was whole or a scroll moved its
    /// pixels.
    changed_rects: Option<(Vec<Rect>, Vec<NodeId>)>,
    /// Frames `loops` drew: a test's view of it.
    pub(crate) loop_drawn: u64,
    /// Whether the last frame was played from `loops`, or why not: the
    /// trace's `blitz.deliver`.
    pub(crate) loop_why: Why,
    /// Its loops go to the embedder once seen whole (`Host::set_hand_over`).
    pub(crate) hand_over: bool,
    /// They went: the embedder plays them, and nothing here asks for
    /// frames for them until something else changes.
    pub(crate) handed: bool,
    /// This frame played them from memory: they are offered after it.
    pub(crate) offer: bool,
    /// The embedder did not take them, or they cannot be handed over: not
    /// offered again until something else changes or the whole frame is
    /// delivered again.
    pub(crate) declined: bool,
    /// The document's base URL (SPEC §7.3), when it declares an absolute
    /// http(s) one, for the `url` of link clicks (SPEC §9). It grants nothing:
    /// this host fetches nothing from the network.
    base: Option<url::Url>,
    /// Where the document's animated images come from (anim.rs).
    store: Arc<net::Store>,
    /// The animated images the document shows, playing.
    playing: Vec<anim::Playing>,
    /// The document changed since the playing images' nodes were found.
    anim_stale: bool,
    /// The axes its document scrolls along (`scroll`, SPEC §5.1): 1
    /// vertically, 2 horizontally, 3 both, 0 none. Blitz keeps the others
    /// still (scroll.rs).
    pub scroll_axes: u8,
    /// A cell's size in CSS pixels, for `area` (SPEC §9).
    cell: (f64, f64),
    /// The root's scrollbars, which hotty-blitz draws (scroll.rs).
    root_bar: scroll::RootBar,
    /// What the wheel gesture under way scrolls, and its offset when the
    /// gesture began: it snaps when the gesture comes to rest (scroll.rs).
    wheel_from: Vec<(Scroller, (f64, f64))>,
    /// The scrolls that move by themselves: a coast (glide.rs).
    glide: crate::glide::Glide,
    /// Elements whose scrollbars Blitz shows, with when they last showed:
    /// they are painted again as they fade.
    fading: Vec<(NodeId, Instant)>,
    /// Where a fading scrollbar was last painted on the display's grid
    /// ([`on_grid`]): the next frame of the fade is due a frame later.
    faded_at: Option<Instant>,
    /// When the caret last moved or woke (`wake_caret`): it blinks from
    /// then.
    caret_at: Instant,
    /// The caret's blink phase as last painted: even shows it.
    caret_phase: u32,
    /// Each text field's history of edits (SPEC §10.2, undo).
    histories: BTreeMap<NodeId, History>,
    /// Each control's rev (SPEC §6.4): the user's changes to it since it
    /// entered the document; none for 0. A radio button's group shares the
    /// highest of its buttons'.
    revs: BTreeMap<NodeId, i64>,
    /// A `caret` held back to one a frame (SPEC §9): the field it is owed
    /// for and what the program last heard of it, sent with the next frame
    /// (Surface::new_frame).
    caret_owed: Option<(NodeId, field::Caret)>,
    /// The date or time field being typed into (surface/date.rs): which,
    /// the number, and how many digits it has had.
    date_typed: Option<(NodeId, usize, usize)>,
    /// Whether a `caret` went out in this frame.
    caret_sent: bool,
    /// The host reads the clipboard for `paste` (Host::set_paste): without
    /// it, a field has no `paste`, and the key reaches the program.
    pub can_paste: bool,
    /// Text a `copy` or a `cut` puts on the clipboard, for the host to
    /// write.
    pub clipboard: Option<String>,
    /// A `paste` asked for the clipboard, which the host reads and gives
    /// to Surface::paste.
    pub paste_wanted: bool,
    /// How the host reads keys (Host::set_keys).
    pub settings: crate::KeySettings,
    /// A prefix is under way (SPEC §10.5): every key goes to the program,
    /// until it sends `a=focus` or `a=blur`, the surface loses the
    /// keyboard, or the user focuses an element with a press.
    prefix: bool,
    /// The press given to the program as pressed (SPEC §10.4): the one name
    /// its bytes will have, and whether it was bound to `prefix`. It stays
    /// the program's when it comes again as bytes.
    given: Option<(String, bool)>,
    /// The modifier keys held for the input being driven, which the clicks
    /// it makes carry (SPEC §9).
    held: Mods,
}

/// How a key is offered to a surface (Surface::key).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Offer {
    /// As the user pressed it, before the terminal's shortcuts: a key the
    /// surface gives to the program is left to come again as the program
    /// reads it.
    Pressed,
    /// As the program would read it.
    Typed,
}

/// What a focused element's keymap does with a key it gives away (SPEC
/// §10.2, keys for the program).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Gives {
    /// It keeps the key.
    No,
    /// The key reaches the program (`program`).
    Program,
    /// The key reaches the program, and so does every key after it
    /// (`prefix`, §10.5).
    Prefix,
}

/// A text field's history of edits (SPEC §10.2, undo), as a browser keeps
/// one: the states to go back to, the latest last, and those undone.
#[derive(Default)]
struct History {
    undo: Vec<FieldState>,
    redo: Vec<FieldState>,
    /// The run the last edit made, which an edit of the same kind goes on
    /// with while the field is as that edit left it.
    run: Option<Run>,
    /// The field as the last edit, undo or redo left it. A value that
    /// differs was set by the program, which clears the history.
    after: FieldState,
}

/// A text field's value and its selection, as byte offsets into it.
#[derive(Clone, Default, PartialEq)]
struct FieldState {
    value: String,
    anchor: usize,
    focus: usize,
}

/// Edits that run together into one (SPEC §10.2, undo).
#[derive(Clone, Copy, PartialEq)]
enum Run {
    Typing,
    Deleting,
}

/// The edits a field's history keeps, the oldest dropped first.
const HISTORY: usize = 100;

/// A text field's caret blinks as a GTK one does by default, on and off
/// every 600 ms, and for about ten seconds after it last moved
/// (`gtk-cursor-blink-timeout`). Then it stays on: the count is even.
const CARET_BLINK: std::time::Duration = std::time::Duration::from_millis(600);
const CARET_BLINKS: u32 = 16;

/// The cadence a CSS animation or transition mid-flight, and scrollbars
/// fading, are rendered at while they run, as a browser renders at the
/// display's rate: the rate the terminal gives ([`interval_at`]), and
/// until it gives one, or when it cannot tell, every 60th of a second.
/// When nothing moves any more, the surface stops asking.
pub(crate) const DEFAULT_FRAME: std::time::Duration =
    std::time::Duration::from_nanos(1_000_000_000 / 60);

/// The rates a display's is taken within, in millihertz: a rate outside
/// them is one a display reported wrongly, and the nearest is kept.
const MIN_RATE_MHZ: u32 = 24_000;
const MAX_RATE_MHZ: u32 = 360_000;

/// Where a frame drawn at `now` stands on the display's grid of frames,
/// the last of which stood at `last`: the next grid point when `now` is
/// at most an interval past it, so that a frame drawn late (a timer armed
/// in whole milliseconds, a loop slow to wake) does not make the next one
/// late too, and the frames keep the display's rate; `last` still when it
/// is drawn before the next point (a frame for input between two); and
/// `now`, the grid anchored anew, when it is a whole interval behind or
/// more (the first frame, or after a stall). A new interval needs no
/// anchor of its own: the next frame is due one new interval on from the
/// last point, and a frame that comes two new intervals behind it (a rate
/// raised while a frame was due at the old one) anchors anew.
fn on_grid(last: Instant, now: Instant, interval: std::time::Duration) -> Instant {
    let next = last + interval;
    if now < next {
        last
    } else if now < next + interval {
        next
    } else {
        now
    }
}

/// Where a frame that resolved the document at `now` puts the grid its
/// CSS animations and transitions count their next frame from: on it, as
/// [`on_grid`] has it, when it comes at or past the next point (the frame
/// they asked for, drawn late or not); and `now` when it comes before (a
/// frame for input, which moved them to `now` too). A frame for input then
/// is the frame they show in, and the next is an interval on from it: a
/// pointer moving once a frame draws one frame each, not its own and theirs
/// a few milliseconds apart.
fn drawn_at(last: Instant, now: Instant, interval: std::time::Duration) -> Instant {
    if now < last + interval {
        now.max(last)
    } else {
        on_grid(last, now, interval)
    }
}

/// The frame interval for a display refreshing at `millihertz`, clamped to
/// 24–360 Hz; 0, a rate not known, is 60 Hz ([`DEFAULT_FRAME`]).
pub(crate) fn interval_at(millihertz: u32) -> std::time::Duration {
    if millihertz == 0 {
        return DEFAULT_FRAME;
    }
    let mhz = millihertz.clamp(MIN_RATE_MHZ, MAX_RATE_MHZ);
    std::time::Duration::from_nanos(1_000_000_000_000 / u64::from(mhz))
}

/// How long after a CSS animation's output changes (a `steps()` easing's
/// jump, the end of a delay) the frame that shows it resolves: the time is
/// worked out in floating point, and a resolve at the jump itself could
/// land a hair before it and show the step before.
const CSS_STEP: std::time::Duration = std::time::Duration::from_millis(1);

/// Where the pointer is for `hover` (SPEC §9.4): out of the window, or in
/// it over the nearest element with an id (empty for none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hovered {
    Out,
    Over(String),
}

/// What the program last heard of the pointer over an element with `move`
/// in its `data-on` (SPEC §9.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moving {
    pub target: String,
    pub cell: (i32, i32),
    pub mods: Mods,
    pub step: Option<Steps>,
    /// The kind of pointer (SPEC §9).
    pub pointer: &'static str,
}

/// A drag under way (SPEC §9.1): the element that started it, the
/// counts of its `data-steps` when it started, and the target, the cell,
/// the keys, the steps and the steps in the target the program heard of
/// last.
struct Drag {
    start: String,
    counts: (u64, u64),
    target: String,
    cell: (i32, i32),
    keys: Mods,
    steps: Steps,
    in_target: Steps,
    /// The finger dragging (SPEC §9.1): none for a
    /// mouse's or a pen's.
    finger: Option<u32>,
    /// A long press began it (`data-drag="hold"`): its lift is no click.
    held: bool,
    /// Its element has `path` and steps: its events carry every point
    /// (SPEC §9.1).
    path: Option<Box<Path>>,
    /// Where the pointer began and has been: `translation` and
    /// `velocity`.
    motion: Motion,
}

/// A precise drag's points since its last event, and the clock they are
/// timed on: the device's when it timed the press, else the host's.
struct Path {
    press: input::Stamp,
    points: Vec<hotty::Point>,
    /// Each point's pressure, while every one has had one.
    pressure: Option<Vec<f64>>,
    /// The step of the last point.
    last: Steps,
    ms: i64,
}

impl Path {
    fn new(press: input::Stamp, at: Steps) -> Path {
        Path {
            press,
            points: Vec::new(),
            pressure: Some(Vec::new()),
            last: at,
            ms: 0,
        }
    }

    /// A move the platform reported, at step `at`, now (the input's stamp).
    fn point(&mut self, at: Steps) {
        let now = input::stamp();
        // Never back in time, whatever the device says.
        self.ms = self.ms.max(now.ms_since(&self.press));
        self.points.push(hotty::Point {
            x: at.x.unwrap_or(0) as i64,
            y: at.y.unwrap_or(0) as i64,
            ms: self.ms,
        });
        self.pressure = match (self.pressure.take(), now.pressure) {
            (Some(mut p), Some(v)) => {
                p.push(f64::from(v.clamp(0.0, 1.0)));
                Some(p)
            }
            _ => None,
        };
        self.last = at;
    }

    /// The points since the event before, into `e`, a drag's event.
    fn take(&mut self, e: &mut Event) {
        if let Some(Detail::Drag {
            points, pressure, ..
        }) = &mut e.detail
        {
            *points = std::mem::take(&mut self.points);
            *pressure = match &mut self.pressure {
                Some(p) => std::mem::take(p),
                None => Vec::new(),
            };
            if pressure.len() != points.len() {
                pressure.clear();
            }
        }
        if self.pressure.is_none() {
            // The next points start a list of their own.
            self.pressure = Some(Vec::new());
        }
    }
}

/// One pointer's part of the surface's input: the mouse's, or a finger's,
/// so that each finger drags on its own (SPEC §9.1). The document has one
/// pointer, which each of them moves in turn (`Surface::use_slot`).
struct Slot {
    drag: Option<Drag>,
    buttons: MouseEventButtons,
    press: bool,
    pointer_at: Option<(f32, f32)>,
    finger: Option<u32>,
}

/// The slot of the mouse and the pen: a finger's is its number.
pub(crate) const MOUSE_SLOT: u64 = u64::MAX;

enum OtherAction {
    Context {
        on_release: bool,
    },
    Aux {
        origin: (f32, f32),
        drag: Option<Box<Drag>>,
    },
    Paste,
}

struct OtherPress {
    button: u32,
    node: NodeId,
    action: OtherAction,
}

pub(crate) struct ButtonPoint {
    pub x: f32,
    pub y: f32,
    pub cell: (i32, i32),
    pub mods: Mods,
}

/// The counts of a `data-steps` value, across and down (SPEC §9.1): one
/// or two whole numbers from 0 up, the second 0 when absent. None for
/// anything else, which gives no steps, and for a count past the ints a
/// body carries (§3.3), since a step can be its count.
fn parse_steps(value: &str) -> Option<(u64, u64)> {
    let mut counts = value.split_ascii_whitespace().map(|w| {
        w.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| w.parse::<u64>().ok())
            .flatten()
            .filter(|&n| n <= MAX_INT as u64)
    });
    let x = counts.next()??;
    let y = match counts.next() {
        None => 0,
        Some(y) => y?,
    };
    counts.next().is_none().then_some((x, y))
}

/// The step `d` CSS pixels into a box `size` long is, of `count` (SPEC
/// §9.1): rounded to the nearest, a half up, and clamped to 0 and the
/// count. 0 for a box with no size; none for a count of 0.
fn step(d: f64, size: f64, count: u64) -> Option<u64> {
    if count == 0 {
        return None;
    }
    if size.is_nan() || size <= 0.0 {
        return Some(0);
    }
    let at = (d / size).clamp(0.0, 1.0) * count as f64;
    Some(((at + 0.5).floor() as u64).min(count))
}

/// A drag's event: its detail is the pointer's cell of the surface and the
/// modifier keys held, with its steps in an element with `data-steps`, and
/// in a target with them, `in_target` (SPEC §9.1).
fn drag_event(
    kind: &'static str,
    target: String,
    cell: (i32, i32),
    keys: Mods,
    steps: Steps,
    in_target: Steps,
    finger: Option<u32>,
) -> Event {
    Event {
        kind,
        target,
        detail: Some(Detail::Drag {
            c: cell.0,
            r: cell.1,
            mods: keys.bits(),
            x: steps.x,
            y: steps.y,
            tx: in_target.x,
            ty: in_target.y,
            button: None,
            finger,
            cut: false,
            points: Vec::new(),
            pressure: Vec::new(),
            translation: None,
            velocity: None,
            to: None,
        }),
    }
}

/// What a document asks of the network (SPEC §7.2): the content of its
/// first `<meta name="hotty-network">`. Deltas can change it, but the
/// document keeps what it had when it was built, until the next `a=doc`.
fn requested_network(doc: &HtmlDocument) -> Policy {
    let doc = doc.inner();
    first_element(&doc, |el| {
        &*el.name.local == "meta"
            && el
                .attr(local_name!("name"))
                .is_some_and(|n| n.eq_ignore_ascii_case("hotty-network"))
    })
    .and_then(|id| {
        doc.get_node(id)?
            .attr(local_name!("content"))
            .map(Policy::parse)
    })
    .unwrap_or_default()
}

/// The first element in tree order that `matches`. A plain walk, since it
/// runs over the whole document at every `a=doc`: Stylo's `query_selector`
/// matched every element against the selector, most of building a large
/// flat document (`hotty bench --only flat`: 1.3-1.6 s of CPU, now 0.7-0.8).
fn first_element(
    doc: &BaseDocument,
    matches: impl Fn(&blitz_dom::node::ElementData) -> bool,
) -> Option<NodeId> {
    let mut stack = vec![doc.root_node().id];
    while let Some(id) = stack.pop() {
        let node = doc.get_node(id)?;
        if node.element_data().is_some_and(&matches) {
            return Some(id);
        }
        stack.extend(node.children.iter().rev().copied());
    }
    None
}

/// A document's first `<base href>`, when it is an absolute http(s) URL.
fn declared_base(doc: &HtmlDocument) -> Option<url::Url> {
    let doc = doc.inner();
    let id = first_element(&doc, |el| {
        &*el.name.local == "base" && el.attr(local_name!("href")).is_some()
    })?;
    let href = doc
        .get_node(id)?
        .attrs()?
        .iter()
        .find(|a| &*a.name.local == "href")?
        .value
        .clone();
    let u = url::Url::parse(&href).ok()?;
    matches!(u.scheme(), "http" | "https").then_some(u)
}

/// The element that has focus, if one has. Blitz's `get_focussed_node_id`
/// answers the root element when none has, so it cannot tell.
pub(crate) fn focused_node(doc: &BaseDocument) -> Option<NodeId> {
    doc.get_focussed_node_id()
        .filter(|&id| doc.get_node(id).is_some_and(|n| n.is_focussed()))
}

/// `focus` or `blur`: the surface gained or lost the keyboard (SPEC §9).
fn keyboard_event(kind: &'static str) -> Event {
    Event {
        kind,
        target: String::new(),
        detail: None,
    }
}

/// A hyperlink's url (SPEC §9): `node` is an `a` with `target="_blank"`
/// and a `url`. A hyperlink is the terminal's, not the program's.
fn hyperlink_url(node: &blitz_dom::Node, base: &Option<url::Url>) -> Option<String> {
    let el = node.element_data().filter(|e| &*e.name.local == "a")?;
    if el.attr(local_name!("target")) != Some("_blank") {
        return None;
    }
    link_url(base, el.attr(local_name!("href"))?)
}

/// The controls a label can stand for here: those that take focus.
fn labelable(el: &blitz_dom::ElementData) -> bool {
    match el.name.local.as_ref() {
        "input" => el.attr(local_name!("type")) != Some("hidden"),
        "button" | "select" | "textarea" => true,
        _ => false,
    }
}

/// A label's control (HTML): the element its `for` names, or else its
/// first labelable descendant.
fn label_control(doc: &BaseDocument, label: NodeId) -> Option<NodeId> {
    let node = doc.get_node(label)?;
    if let Some(id) = node.element_data()?.attr(local_name!("for")) {
        let c = doc.get_element_by_id(id)?;
        return doc
            .get_node(c)?
            .element_data()
            .is_some_and(labelable)
            .then_some(c);
    }
    let mut stack: Vec<NodeId> = node.children.iter().rev().copied().collect();
    while let Some(id) = stack.pop() {
        let Some(n) = doc.get_node(id) else { continue };
        if n.element_data().is_some_and(labelable) {
            return Some(id);
        }
        stack.extend(n.children.iter().rev().copied());
    }
    None
}

/// The control a click on `id` is a click on (SPEC §10.1): the control of
/// the label it lands in, unless it lands on interactive content first.
fn label_click_control(doc: &BaseDocument, mut id: Option<NodeId>) -> Option<NodeId> {
    while let Some(n) = id {
        let node = doc.get_node(n)?;
        if let Some(el) = node.element_data() {
            let interactive = labelable(el)
                || match el.name.local.as_ref() {
                    "a" => el.attr(local_name!("href")).is_some(),
                    "details" => true,
                    _ => false,
                };
            if interactive {
                return None;
            }
            if &*el.name.local == "label" {
                return label_control(doc, n);
            }
        }
        id = node.parent;
    }
    None
}

/// Whether `id` is the first `summary` of a `details`, which toggles it.
fn first_summary(doc: &BaseDocument, id: NodeId) -> bool {
    let is = |n: NodeId, tag: &str| {
        doc.get_node(n)
            .and_then(|n| n.element_data())
            .is_some_and(|e| &*e.name.local == tag)
    };
    let Some(parent) = doc.get_node(id).and_then(|n| n.parent) else {
        return false;
    };
    is(parent, "details")
        && doc
            .get_node(parent)
            .is_some_and(|p| p.children.iter().copied().find(|&c| is(c, "summary")) == Some(id))
}

/// A cell's size in CSS pixels.
fn cell_css(m: &Metrics) -> (f64, f64) {
    let scale = m.scale.max(f32::EPSILON) as f64;
    (m.cell_w as f64 / scale, m.cell_h as f64 / scale)
}

/// A link's `url` (SPEC §9): its href resolved against the document's base,
/// or none when that would be under hotty.invalid.
fn link_url(base: &Option<url::Url>, href: &str) -> Option<String> {
    let u = match base {
        Some(b) => b.join(href).ok()?,
        None => url::Url::parse(href).ok()?,
    };
    let s = u.to_string();
    (!s.starts_with(BASE_URL)).then_some(s)
}

impl Surface {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        html: &str,
        config: &Config,
        host_css: &str,
        store: Arc<net::Store>,
        font_ctx: FontContext,
        (cols, rows): (u16, u16),
        scroll_axes: u8,
        media: Media,
        frame_interval: std::time::Duration,
    ) -> Surface {
        let m = config.metrics;
        let (w, h) = (cols as u32 * m.cell_w, rows as u32 * m.cell_h);
        let dark = config.theme.dark;
        let nav = Arc::new(NavQueue::default());
        let provider = Arc::new(net::Provider(store.clone()));
        let build = |base: &str| {
            HtmlDocument::from_html(
                html,
                DocumentConfig {
                    viewport: Some(viewport(w, h, m.scale, dark, media)),
                    base_url: Some(base.to_string()),
                    // The host stylesheet (SPEC §8) is the user's: it wins
                    // over Blitz's defaults and loses to the document.
                    user_stylesheets: vec![
                        host_css.to_string(),
                        crate::style::scroll_css(scroll_axes).to_string(),
                    ],
                    net_provider: Some(provider.clone()),
                    // A `cid:` stylesheet is parsed once for the session.
                    shared_stylesheets: Some(provider.clone()),
                    navigation_provider: Some(nav.clone()),
                    html_parser_provider: Some(Arc::new(HtmlProvider)),
                    font_ctx: Some(font_ctx.clone()),
                    ..Default::default()
                },
            )
        };
        // Relative URLs resolve against the document's `<base>` (SPEC
        // §7.3), which is known once it is parsed: a document that has one
        // is built again with it. The first fetched nothing, since nothing
        // goes to the network before the document's policy is known.
        let mut doc = build(BASE_URL);
        let base = declared_base(&doc);
        if let Some(b) = &base {
            store.forget_document(doc.id());
            doc = build(b.as_str());
        }
        store.set_document_policy(doc.id(), requested_network(&doc));
        // The damage of a change of style is what the restyle changed
        // (`Tracker::restyled`).
        doc.report_restyled_nodes(true);
        // Along an axis it did not ask for, nothing in it scrolls (SPEC §5.3).
        doc.set_scroll_axes(scroll_axes & 2 != 0, scroll_axes & 1 != 0);
        // The shared font context: without one, a document scans the
        // system's fonts, which cost every new surface ~12 ms. It is never
        // styled, so it takes no stylesheet: built as HtmlDocument builds
        // one, but without the default stylesheet HtmlDocument always adds,
        // 24 KB parsed for each new surface (0.3 ms).
        let mut parse_doc = BaseDocument::new(DocumentConfig {
            html_parser_provider: Some(Arc::new(HtmlProvider)),
            font_ctx: Some(font_ctx),
            ua_stylesheets: Vec::new(),
            ..Default::default()
        });
        DocumentHtmlParser::parse_into_mutator(&mut parse_doc.mutate(), "");
        Surface {
            #[cfg(test)]
            fault: None,
            doc,
            parse_doc,
            cols,
            rows,
            auto_rows: false,
            placed: false,
            motion: None,
            source_for: None,
            unseen: false,
            at: None,
            z: 0,
            presses: false,
            backdrop: false,
            fit: None,
            fit_event: None,
            view_askers: None,
            view_heard: None,
            view_event: None,
            view_due: false,
            hover: None,
            moving: None,
            created: 0,
            dirty: true,
            redeliver: false,
            frame: Frame {
                width: 0,
                height: 0,
                rgba: Vec::new(),
                generation: 0,
                timings: Timings::default(),
            },
            scratch: Vec::new(),
            shared: crate::rec::Recording::default(),
            last_filtered: false,
            piped: None,
            pipe: None,
            asked: 0,
            drawn: 0,
            lent: None,
            #[cfg(test)]
            pipe_always: false,
            #[cfg(test)]
            union: None,
            #[cfg(test)]
            pipe_never: false,
            #[cfg(test)]
            paint_modes: Vec::new(),
            damage: paint::Tracker::full(),
            pan_start: None,
            resolves: 0,
            #[cfg(test)]
            by_touch: false,
            #[cfg(test)]
            bars_by_touch: false,
            shown_scroll: None,
            tracked_scroll: (0.0, 0.0),
            #[cfg(test)]
            blits: 0,
            #[cfg(test)]
            painted: 0,
            #[cfg(test)]
            shifts: 0,
            #[cfg(test)]
            caught_ups: 0,
            #[cfg(test)]
            shared_paints: 0,
            #[cfg(test)]
            union_paints: 0,
            #[cfg(test)]
            inline_paints: 0,
            viewport: (w, h, m.scale, dark, media),
            media,
            frame_interval,
            nav,
            keyboard: false,
            detached: false,
            press: false,
            window: None,
            drag: None,
            other_press: None,
            feedback: Feedback::default(),
            layers: Default::default(),
            carried: [0.0, 0.0],
            caught: None,
            paced: false,
            slot: MOUSE_SLOT,
            finger: None,
            parked: Vec::new(),
            v012: true,
            v013: false,
            tapping: false,
            hold_press: false,
            pointer_at: None,
            focus_value: None,
            focus_events: Vec::new(),
            told: None,
            buttons: MouseEventButtons::None,
            base,
            started: std::time::Instant::now(),
            tick: Instant::now(),
            framed: Instant::now(),
            animated: Vec::new(),
            loops: Default::default(),
            loop_why: Why::Changed,
            hand_over: false,
            handed: false,
            offer: false,
            declined: false,
            anim_only: false,
            asked_rects: None,
            changed_rects: None,
            loop_drawn: 0,
            store,
            playing: Vec::new(),
            anim_stale: true,
            scroll_axes,
            cell: cell_css(&m),
            root_bar: scroll::RootBar::default(),
            wheel_from: Vec::new(),
            glide: Default::default(),
            fading: Vec::new(),
            faded_at: None,
            caret_at: Instant::now(),
            caret_phase: 0,
            histories: BTreeMap::new(),
            revs: BTreeMap::new(),
            caret_owed: None,
            date_typed: None,
            caret_sent: false,
            can_paste: false,
            clipboard: None,
            paste_wanted: false,
            settings: crate::KeySettings::default(),
            prefix: false,
            given: None,
            held: Mods::default(),
        }
    }

    /// Starts playing the animated images the document loaded since the
    /// last call, at `now`. One loaded again starts over.
    pub fn adopt_animations(&mut self, now: std::time::Instant) {
        let started = self.store.take_animations(self.doc.id());
        if started.is_empty() {
            return;
        }
        for (url, a) in started {
            self.playing.retain(|p| p.url != url);
            self.playing.push(anim::Playing::new(url, a, now));
        }
        self.anim_stale = true;
        self.set_dirty();
    }

    /// Moves every playing image that is seen to its frame at `now`. True
    /// if one changed: the surface is then dirty.
    pub fn advance(&mut self, now: std::time::Instant) -> bool {
        // Before `tick` moves, which it is due after.
        if self.camera_due().is_some_and(|t| t <= now) && !self.dirty {
            self.set_dirty();
        }
        let css = self.css_due().is_some_and(|t| t <= now);
        // Forward only: a render of a frame whose time a test set ahead
        // must not take the document's time back.
        if now > self.tick {
            self.tick = now;
        }
        let mut changed = false;
        for p in &mut self.playing {
            changed |= p.advance(now);
        }
        changed |= self.fade_scrollbars(now);
        self.coast(now);
        changed |= self.glide(now);
        changed |= self.blink(now);
        // A CSS animation or transition whose output changes by now wants
        // a frame: the render this dirty asks for resolves the document at
        // `tick`, and that resolve advances it. When nothing is animating
        // any more, it stops.
        if changed {
            self.set_dirty();
        }
        if css && !self.dirty {
            self.anim_only = true;
            self.dirty = true;
        }
        changed
    }

    /// The next frame must be painted: something besides a CSS animation
    /// asks for it.
    pub(crate) fn set_dirty(&mut self) {
        self.layers.document_changed();
        self.dirty = true;
        self.anim_only = false;
    }

    /// Something besides a CSS animation wants the next frame.
    pub(crate) fn not_only_animation(&mut self) {
        self.anim_only = false;
    }

    /// Its loops, to hand over: as far into their periods as the frame
    /// being rendered is (its time, the clock's or a little ahead of it).
    pub(crate) fn handed_loops(&self) -> Option<Vec<crate::loops::Handed<'_>>> {
        self.loops.handed(self.doc_time())
    }

    fn doc_time(&self) -> f64 {
        self.tick
            .saturating_duration_since(self.started)
            .as_secs_f64()
    }

    /// A frame of infinite animations only, drawn from `loops` when they
    /// have been seen whole: nothing is resolved or painted. `None` when
    /// the normal path must paint it.
    fn render_loops(&mut self, m: &Metrics, w: u32, h: u32, dark: bool) -> Option<Option<Damage>> {
        let interval = self.frame_interval.as_secs_f64();
        self.loop_why = if !self.anim_only {
            Why::Changed
        } else if self.redeliver {
            Why::Redeliver
        } else if self.viewport != (w, h, m.scale, dark, self.media)
            || self.frame.width != w
            || self.frame.height != h
        {
            Why::Viewport
        } else if !self.damage.is_empty() || self.damage.full {
            Why::Damage
        } else if self.loops.waiting(self.doc_time()) {
            Why::Waiting
        } else if !self.loops.ready(self.doc_time(), interval) {
            Why::Watching
        } else {
            Why::Played
        };
        if matches!(self.loop_why, Why::Changed | Why::Redeliver | Why::Viewport) {
            self.declined = false;
        }
        if self.loop_why != Why::Played {
            return None;
        }
        // Drawn here as ever, and offered to the embedder after this frame
        // (Host::render_dirty_loops): taken, nothing is drawn from then on.
        self.offer = self.hand_over && !self.declined;
        let t0 = Instant::now();
        self.anim_only = false;
        self.dirty = false;
        // Nothing but its animations changed since the last frame.
        self.drawn = self.asked;
        self.loop_drawn += 1;
        self.framed = on_grid(self.framed, self.tick, self.frame_interval);
        let t = self.doc_time();
        let rects = self.loops.draw(&mut self.frame.rgba, w, t);
        if rects.is_empty() {
            return Some(None);
        }
        self.frame.generation += 1;
        self.frame.timings = Timings {
            paint_us: t0.elapsed().as_micros() as u32,
            ..Timings::default()
        };
        Some(Some(Damage::Rects(rects)))
    }

    /// When the next frame of an animated image that is seen, of
    /// scrollbars fading, of the caret blinking, or of a CSS animation or
    /// transition mid-flight is due.
    pub fn next_frame(&self) -> Option<std::time::Instant> {
        self.playing
            .iter()
            .filter_map(|p| p.due())
            .chain(self.fade_due())
            .chain(self.caret_due())
            .chain(self.css_due())
            .chain(self.coasting().then(|| self.framed + self.frame_interval))
            .chain(self.glide_due())
            .chain(self.wheel_rest_due())
            .chain(self.aim_due())
            .chain(self.camera_due())
            .min()
    }

    /// When a CSS animation or transition mid-flight wants its next frame:
    /// when its output next changes, as the document's last resolve says
    /// (the start of one in its delay, the next jump of a `steps()` easing),
    /// [`CSS_STEP`] after so that the resolve lands past the jump, and never
    /// sooner than the display's next frame after the last drawn: one
    /// `frame_interval` on from where that stood on its grid (`framed`),
    /// the cadence an easing that moves continuously keeps. The render that
    /// answers resolves again; when none is left it stops asking, and one
    /// paused stops too.
    fn css_due(&self) -> Option<Instant> {
        if !self.doc.has_active_animations() || self.loops.still || self.handed {
            return None;
        }
        let at = self.doc.next_animation_change()?;
        let at = self.started + std::time::Duration::from_secs_f64(at.max(0.0)) + CSS_STEP;
        Some(at.max(self.framed + self.frame_interval))
    }

    /// The text field whose caret shows: the focused element, if it edits
    /// text, while the surface holds the keyboard.
    fn caret_node(&self) -> Option<NodeId> {
        if !self.keyboard {
            return None;
        }
        let id = self.focused()?;
        if self.date_type(id).is_some() {
            // Its number shows selected instead.
            return None;
        }
        self.doc
            .get_node(id)?
            .element_data()?
            .editor_data()
            .map(|_| id)
    }

    /// The caret shows at once and blinks again from `now`: after a key,
    /// a press or focus, as in a browser.
    fn wake_caret(&mut self, now: Instant) {
        self.caret_at = now;
        if !self.caret_phase.is_multiple_of(2)
            && let Some(id) = self.caret_node()
        {
            self.damage.touch(&self.doc, id, self.viewport.2 as f64);
            self.set_dirty();
        }
        self.caret_phase = 0;
        self.doc.set_caret_shown(true);
    }

    /// Turns the caret on or off for `now`, damaging its field; true if it
    /// changed.
    fn blink(&mut self, now: Instant) -> bool {
        let Some(id) = self.caret_node() else {
            self.doc.set_caret_shown(true);
            return false;
        };
        let phase = (now.saturating_duration_since(self.caret_at).as_millis()
            / CARET_BLINK.as_millis())
        .min(CARET_BLINKS as u128) as u32;
        // Forward only, as animated images go: only a wake starts it over.
        if phase <= self.caret_phase {
            return false;
        }
        self.caret_phase = phase;
        self.doc.set_caret_shown(phase.is_multiple_of(2));
        self.damage.touch(&self.doc, id, self.viewport.2 as f64);
        true
    }

    /// When the caret next turns on or off; none once it has stopped.
    fn caret_due(&self) -> Option<Instant> {
        self.caret_node()?;
        (self.caret_phase < CARET_BLINKS)
            .then(|| self.caret_at + CARET_BLINK * (self.caret_phase + 1))
    }

    /// Puts each playing image's current frame into the nodes that show
    /// it, damaging their boxes, and notes which images the placement's
    /// window shows. After layout: the nodes are found again after a change.
    fn show_animations(&mut self, m: &Metrics) {
        if self.playing.is_empty() {
            return;
        }
        let scale = m.scale as f64;
        if self.anim_stale {
            anim::locate(&self.doc, &mut self.playing);
            self.anim_stale = false;
        }
        let Surface {
            doc,
            damage,
            playing,
            ..
        } = self;
        for p in playing.iter_mut() {
            p.show(doc, &mut |d, id| damage.touch(d, id, scale));
        }
        let window = match self.window {
            Some(w) => paint::DevRect {
                x0: (w.x as u32 * m.cell_w) as f64,
                y0: (w.y as u32 * m.cell_h) as f64,
                x1: ((w.x + w.w) as u32 * m.cell_w) as f64,
                y1: ((w.y + w.h) as u32 * m.cell_h) as f64,
            },
            None => paint::DevRect {
                x0: 0.0,
                y0: 0.0,
                x1: 0.0,
                y1: 0.0,
            },
        };
        for p in &mut self.playing {
            p.set_visible(&self.doc, scale, window);
        }
    }

    /// Whether its style passes use Stylo's thread pool, which one
    /// document at a time can use in the whole process: for a surface
    /// that renders away (away.rs), so that one in the host's thread
    /// never waits for it.
    #[cfg(test)]
    pub(crate) fn pipes_sent(&self) -> u64 {
        self.pipe.as_ref().map_or(0, |p| p.sent)
    }

    pub(crate) fn set_piped(&mut self, wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>) {
        self.piped = wake;
    }

    /// Whether a frame rastered on the surface's raster thread waits to be
    /// taken by a render.
    pub(crate) fn pipe_done(&self) -> bool {
        self.pipe.as_ref().is_some_and(|p| p.done())
    }

    /// Lends the frame, to be sent back on `rx`; the surface keeps its
    /// size.
    pub(crate) fn lend(&mut self, rx: std::sync::mpsc::Receiver<Frame>) -> Frame {
        self.reclaim();
        let keep = Frame {
            width: self.frame.width,
            height: self.frame.height,
            rgba: Vec::new(),
            generation: self.frame.generation,
            timings: self.frame.timings,
        };
        self.lent = Some(rx);
        std::mem::replace(&mut self.frame, keep)
    }

    /// Takes back the frame lent, waiting for it. One never sent back is
    /// drawn again whole.
    pub(crate) fn reclaim(&mut self) {
        let Some(rx) = self.lent.take() else {
            return;
        };
        match rx.recv() {
            Ok(f) => self.frame = f,
            Err(_) => {
                self.frame.width = 0;
                self.frame.height = 0;
                self.damage.full = true;
                self.dirty = true;
            }
        }
    }

    /// Whether it is owed a whole frame, as a new placement is.
    pub(crate) fn unframed(&self, m: &Metrics) -> bool {
        let size = (self.cols as u32 * m.cell_w, self.rows as u32 * m.cell_h);
        self.redeliver || (self.frame.width, self.frame.height) != size
    }

    /// Whether its frame shows all that changed it before
    /// `Host::cells_mark` was `mark`. A frame on its way from the raster
    /// thread is not shown yet, and neither is a change to a scene that a
    /// worker paints while the pose alone goes out.
    pub(crate) fn drew(&self, mark: u64) -> bool {
        self.drawn >= mark || !self.picture_to_come()
    }

    /// Whether a picture of it is still to be made: it is to draw, a
    /// frame is on its way from the raster thread, or a worker paints a
    /// change to a scene.
    pub(crate) fn picture_to_come(&self) -> bool {
        self.dirty || self.pipe_pending() || self.feedback_owed()
    }

    pub(crate) fn pipe_pending(&self) -> bool {
        self.pipe.as_ref().is_some_and(|p| p.pending.is_some())
    }

    pub(crate) fn set_parallel_style(&mut self, on: bool) {
        self.doc.set_style_threading(if on {
            blitz_dom::StyleThreading::Parallel
        } else {
            blitz_dom::StyleThreading::Sequential
        });
    }

    pub fn doc_id(&self) -> usize {
        self.doc.id()
    }

    /// Paint the whole surface on the next render.
    pub fn repaint(&mut self) {
        self.damage.full = true;
        self.set_dirty();
    }

    /// [`crate::Host::computed_style`].
    pub fn computed_style(&self, selector: &str, property: &str, selection: bool) -> String {
        let Some(node) = self.doc.query_selector(selector).ok().flatten() else {
            return String::new();
        };
        if !selection {
            return self.doc.resolved_style_value(node, property);
        }
        let Some(sel) = self.doc.get_node(node).and_then(|n| n.selection_styles()) else {
            return String::new();
        };
        let color = sel.get_inherited_text().color;
        let c = match property {
            "color" => color,
            "background-color" => sel
                .get_background()
                .background_color
                .resolve_to_absolute(&color),
            _ => return String::new(),
        };
        let c = c.to_color_space(style::color::ColorSpace::Srgb);
        let [r, g, b] = [c.components.0, c.components.1, c.components.2]
            .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
        format!("rgb({r}, {g}, {b})")
    }

    pub fn replace_host_css(&mut self, old: &str, new: &str) {
        self.doc.remove_user_stylesheet(old);
        self.doc.add_user_stylesheet(new);
        self.damage.full = true;
    }

    /// The size of the element with id `id`, in CSS pixels, as laid out
    /// now.
    pub(crate) fn element_size(&mut self, id: &str) -> Option<(f64, f64)> {
        self.resolve();
        let doc: &BaseDocument = &self.doc;
        let r = doc.get_client_bounding_rect(doc.get_element_by_id(id)?)?;
        Some((r.width, r.height))
    }

    /// The user's `prefers-reduced-motion` and the device's pointers: the
    /// document restyles and repaints at the next render.
    pub fn set_media(&mut self, media: Media) {
        if self.media != media {
            self.media = media;
            self.set_dirty();
            self.damage.full = true;
        }
    }

    /// The display's frame interval: the frames due from now on keep it.
    pub fn set_frame_interval(&mut self, frame: std::time::Duration) {
        self.frame_interval = frame;
    }

    #[cfg(test)]
    pub(crate) fn frame_interval(&self) -> std::time::Duration {
        self.frame_interval
    }

    pub fn set_size(&mut self, cols: u16, rows: u16) {
        if (cols, rows) != (self.cols, self.rows) {
            self.cols = cols;
            self.rows = rows;
            self.arrive_scroll();
            self.drop_bands();
            self.set_dirty();
            self.damage.full = true;
        }
    }

    fn ensure_viewport(&mut self, m: &Metrics, w: u32, h: u32, dark: bool) {
        let want = (w, h, m.scale, dark, self.media);
        self.cell = cell_css(m);
        if self.viewport != want {
            self.doc
                .set_viewport(viewport(w, h, m.scale, dark, self.media));
            self.viewport = want;
            self.damage.full = true;
        }
    }

    pub fn input_viewport(&mut self, config: &Config) {
        let m = &config.metrics;
        self.ensure_viewport(
            m,
            u32::from(self.cols) * m.cell_w,
            u32::from(self.rows) * m.cell_h,
            config.theme.dark,
        );
    }

    fn resolve(&mut self) {
        self.resolve_with(true);
    }

    /// `resolve` for input on a surface whose animations are playing: at
    /// the time of its last frame, which is at most a frame old, so a hit
    /// test restyles none of them (Blitz restyles animations only when the
    /// time moves). The paint thread's next frame moves them on. A browser
    /// hit-tests the frame it last laid out the same way.
    fn resolve_for_input(&mut self) {
        if self.resolve_layer_input() {
            return;
        }
        let playing = self.doc.has_active_animations();
        self.resolve_with(!playing);
    }

    /// A relative selector (`:has()`) restyles an ancestor or a sibling
    /// outside the touched node's damage. The restyle says which, and the
    /// damage is taken from that (`Tracker::restyled`); taken from the
    /// touched nodes alone, as the tests' control takes it, such a resolve
    /// has to paint everything.
    fn relative_by_touch(&mut self) {
        #[cfg(test)]
        if self.by_touch && self.doc.relative_selector_invalidation_pending() {
            self.damage.full = true;
        }
    }

    fn resolve_with(&mut self, advance: bool) {
        self.materialize_layer();
        self.resolves += 1;
        self.relative_by_touch();
        self.doc.handle_messages();
        // The document's time is `tick`, which `advance` moves; a test
        // moves it to any moment it names. A resolve outside a render (a
        // hit test, a focus, a size asked for) sees the document after a
        // delta too, and a transition that its style change starts begins
        // at the time of that resolve: on a surface idle since its last
        // frame `tick` is old, and the transition would be over by the
        // render. So the time never lags the clock; forward only, as in
        // `advance`.
        let now = Instant::now();
        if advance && now > self.tick {
            self.tick = now;
        }
        // What an animation moves, it moves in the resolve, before the
        // damage below can see where it was: a box a `transform` carries
        // would leave its old place unpainted. So the nodes the last
        // resolve animated say where they paint now, first. While one
        // plays, that is: an animation that is over moved its nodes for
        // the last time in the resolve that ended it, and they are painted
        // where they rest.
        let scale = self.viewport.2 as f64;
        if self.doc.has_active_animations() {
            for &id in &self.animated {
                self.damage.touch_animated(&self.doc, id, scale);
            }
        }
        let time = self
            .tick
            .saturating_duration_since(self.started)
            .as_secs_f64();
        let hover = self.doc.get_hover_node_id();
        self.doc.resolve(time);
        if self.fix_focus(true) {
            self.relative_by_touch();
            self.doc.resolve(time);
        }
        // Blitz moves the hover to what is now under a resting pointer at
        // the end of a resolve, and the restyle that asks for waits for the
        // next one. Resolved again here, this frame shows it, and the chains
        // the hover left and entered are painted again. A node a delta put
        // under the pointer is damaged already, as is one whose id a removed
        // node's was.
        if self.doc.hover_may_change_paint() {
            let after = self.doc.get_hover_node_id();
            let before = hover.filter(|&n| self.doc.get_node(n).is_some());
            self.note_hover();
            self.touch_hover_chains(before, after);
            self.relative_by_touch();
            self.doc.resolve(time);
        }
        // What layout left with less to scroll (the viewport or a box grew,
        // its content shrank), Blitz brought back into range, as a browser
        // does after layout (mods/blitz/scroll-clamp.md).
        for id in self.doc.take_clamped_scrollers() {
            self.clamped(id);
        }
        // Styling loads CSS images (a background), and a `cid:` or `data:`
        // one arrives at once: in place now, it paints in this frame
        // rather than the next one. It needs no layout.
        self.doc.handle_messages();
        // A CSS animation or transition moved a style: nothing mutated the
        // nodes it plays on, so the damage they need is said here, as a
        // delta's is where it mutates.
        let animated = self.doc.take_animated_nodes();
        for &id in &animated {
            self.damage.touch_animated(&self.doc, id, scale);
        }
        if advance {
            self.animated = animated;
        } else {
            // The nodes the last frame animated still say where they paint
            // before the next one moves them.
            self.animated.extend(animated);
            self.animated.sort_unstable();
            self.animated.dedup();
        }
        // Nothing plays on: what this resolve moved rests where it is
        // painted, and no later animation moves it from elsewhere.
        if !self.doc.has_active_animations() {
            self.animated.clear();
        }
        // What the restyle changed, whatever asked for it: a delta's
        // attribute or custom property, on its element or on another a
        // selector reads it through, the focus or the hover moving.
        let restyled = self.doc.take_restyled_nodes();
        #[cfg(test)]
        if self.by_touch {
            return;
        }
        self.damage.restyled(&restyled);
    }

    /// Whether the surface takes the pointer at CSS pixel (`x`, `y`): some
    /// element is there for CSS hit testing, which skips every box whose
    /// `pointer-events` is `none`. Where none is, the pointer passes
    /// through the surface (SPEC §9.3).
    pub fn takes_pointer(&mut self, x: f32, y: f32) -> bool {
        self.resolve_for_input();
        let (x, y) = self.page(x, y);
        if self.doc.hit(x, y).is_some() {
            return true;
        }
        // Where no box is, a browser hits the root element, whose
        // background is the whole viewport's: unless it has
        // `pointer-events: none` too. Blitz hits nothing outside its box.
        self.doc.try_root_element().is_some_and(|r| {
            r.primary_styles().is_some_and(|s| {
                s.clone_pointer_events() != style::computed_values::pointer_events::T::None
            })
        })
    }

    /// CSS pixel (`x`, `y`) of the surface in the document's coordinates,
    /// which Blitz hit-tests in: the root's scroll added.
    fn page(&self, x: f32, y: f32) -> (f32, f32) {
        let s = self.doc.viewport_scroll();
        (x + s.x as f32, y + s.y as f32)
    }

    /// Rows the content needs at `cols` columns (for `r=auto`): laid out
    /// that wide and one pixel tall, so the viewport adds nothing, as
    /// xterm-addon-hotty measures it. A document that sizes its root by the
    /// viewport (`html, body { height: 100% }`) gets its content's rows,
    /// not the viewport's.
    pub fn content_rows(&mut self, m: &Metrics, cols: u16) -> u16 {
        let w = cols as u32 * m.cell_w;
        let h = self.viewport.1.max(m.cell_h);
        let dark = self.viewport.3;
        self.ensure_viewport(m, w, 1, dark);
        // Content the viewport sizes (`vh`, a `%` of a `100%` root) is
        // shorter at one pixel, so a box would seem to have less to scroll.
        // It keeps its offset; the next resolve, at the size drawn, brings
        // back into range what this one laid out (mods/blitz/scroll-clamp.md).
        self.doc.hold_scroll_clamp(true);
        self.resolve();
        self.doc.hold_scroll_clamp(false);
        let rows = self.laid_out_rows(m);
        // Nothing else lays out one pixel tall: what draws next sets its own.
        self.ensure_viewport(m, w, h, dark);
        rows
    }

    /// Rows the content needs in the current layout: down to the bottom of
    /// the root's margin box, or of what overflows it, whichever is lower.
    /// Overflow counts as a browser's `scrollHeight` counts it: content a
    /// box clips (`overflow: hidden`, `auto`) does not.
    ///
    /// `fit` reads it from the frame drawn, at the placement's size: a
    /// document whose root the viewport sizes hears the rows its content
    /// overflows to, but never fewer than the placement's.
    fn laid_out_rows(&self, m: &Metrics) -> u16 {
        let l = self.doc.root_element().final_layout();
        let content = l.border.top + l.scrollable_overflow_rect.bottom();
        let bottom = l.location.y + l.size.height.max(content) + l.margin.bottom;
        // Layout rounds to whole CSS pixels, so a bottom can be up to half a
        // pixel past where the content ends. At a scale where the rows are a
        // fraction of a pixel (1.6, or 2 with an odd cell height), a root as
        // tall as the viewport (`min-height: 100vh`) would otherwise count
        // one row more than it is placed at.
        let px = ((bottom - 0.5).max(0.0) * m.scale).ceil() as u32;
        (px.div_ceil(m.cell_h)).clamp(1, 1000) as u16
    }

    /// Renders what changed since the last render: only the damaged
    /// rectangles are painted, each into a target of its own size. `None`:
    /// nothing changed on screen. `scrolling`: a scroll of the document
    /// moves (a wheel's gesture), which holds `view` back (SPEC §9.5).
    pub fn render(
        &mut self,
        m: &Metrics,
        dark: bool,
        scrolling: bool,
        renderers: &mut Renderers,
    ) -> Option<Damage> {
        // Only a frame rastered on the pipe to take.
        if !self.dirty && self.pipe_pending() {
            return self.drain();
        }
        let (w, h) = (self.cols as u32 * m.cell_w, self.rows as u32 * m.cell_h);
        // A frame that pipes takes the last one after its resolve, which
        // the raster thread had till then; any other takes it first. The
        // loop cache watches inline frames: a surface pipes when it has no
        // CSS animation for the cache to watch, or the cache is backing off.
        #[cfg(not(test))]
        let (always, never) = (false, false);
        #[cfg(test)]
        let (always, never) = (self.pipe_always, self.pipe_never);
        let can_pipe = self.piped.is_some()
            && !never
            && (always || !self.doc.has_active_animations() || self.loops.waiting(self.doc_time()));
        // A watch that starts from nothing kept may be one the document
        // alone ends (`Loops::stop_if_doomed`): that is known after the
        // resolve, so till then the frame may still pipe. Nothing kept,
        // nothing is drawn from memory before it.
        let deferred = !can_pipe && self.piped.is_some() && !never && self.loops.keeps_nothing();
        if !can_pipe && !deferred {
            self.reclaim();
        }
        let mut drained = if can_pipe || deferred {
            None
        } else {
            self.drain()
        };
        if w == 0 || h == 0 {
            return drained;
        }
        if let Some(out) = self.render_loops(m, w, h, dark) {
            return merge(drained, out);
        }
        let t0 = std::time::Instant::now();
        let s0 = trace::now();
        self.ensure_viewport(m, w, h, dark);
        #[cfg(test)]
        if self.fault == Some(Fault::Style) {
            // What a panic in Stylo's traversal leaves on its thread: Blitz
            // entered the LAYOUT state for it and never left.
            style::thread_state::enter(style::thread_state::ThreadState::LAYOUT);
            panic!("a fault while styling");
        }
        self.resolve();
        self.framed = drawn_at(self.framed, self.tick, self.frame_interval);
        if self.damage.full {
            // A whole frame: the nodes whose animation started in it are
            // not among those its resolve moved (their style is new, not
            // moved), and the next frame moves them from where this paints.
            // Those it did move stay: a transition names no animation.
            self.animated.extend(css_animated(&self.doc));
            self.animated.sort_unstable();
            self.animated.dedup();
        }
        if self.doc.has_pending_critical_resources() {
            // A stylesheet has not arrived yet; the `res` that brings it marks
            // this surface dirty again. The frame drawn then finds `view`.
            self.view_due = false;
            return merge(drained, self.drain());
        }
        // `fit` (SPEC §5.2): the rows of the layout this frame draws, when
        // they are not the ones the program last heard. A detached surface
        // reports nothing (§5.5).
        if let Some(heard) = self.fit
            && !self.detached
        {
            let need = self.laid_out_rows(m);
            if need != heard {
                self.fit = Some(need);
                self.fit_event = Some(need);
            }
        }
        // `view` (SPEC §9.5): what this frame shows.
        self.find_view(scrolling);
        // Styling may have loaded images (a background), and the document
        // may have changed under the animated ones.
        self.adopt_animations(t0);
        self.show_animations(m);
        let t1 = std::time::Instant::now();
        let s1 = trace::now();
        trace::span_to("blitz.resolve", s0, s1, &[]);
        self.dirty = false;
        let redeliver = std::mem::take(&mut self.redeliver);
        let scale = m.scale as f64;
        // The root's scroll as painted is whole device pixels, as a
        // browser snaps it: a scroll then moves pixels already painted
        // (`blit`), and they are the ones a whole repaint would paint.
        //
        // What a scroller shows past an edge (the band, surface/glide.rs)
        // is added for the paint alone: to the root's scroll here, and to
        // each box's offset, put back with it below.
        let exact = self.doc.viewport_scroll();
        let band = self.glide.shown(Scroller::Viewport, self.tick);
        let dev = (
            ((exact.x + band.0) * scale).round() as i64,
            ((exact.y + band.1) * scale).round() as i64,
        );
        let lifted = self.lift_bands();
        // What changed in such a box was measured where it scrolls to, and
        // was painted where its band showed it: the box is painted whole,
        // as it is while its band moves.
        for (id, _) in &lifted {
            self.damage.touch(&self.doc, *id, scale);
        }
        self.doc.set_viewport_scroll(blitz_dom::Point {
            x: dev.0 as f64 / scale,
            y: dev.1 as f64 / scale,
        });
        // What was touched is measured again at the scroll it paints at: the
        // old extents go there too, or a node would seem to have moved by
        // the part of a pixel the scroll was snapped by.
        self.track_root_scroll();
        // A pan moves the pixels of the last frame, which it needs here.
        let pan = (!self.damage.full && self.shown_scroll == Some(dev))
            .then(|| self.pan_plan((w, h), scale))
            .flatten();
        self.pan_start = None;
        // Piped, the frame's pixels come later, so the loop cache, which
        // watches each frame's pixels with its document, waits: a frame
        // pipes only while it backs off. A move of the pixels (`blit`)
        // needs the last frame's.
        let t = self.doc_time();
        let can_pipe = can_pipe
            || deferred
                && self
                    .loops
                    .stop_if_doomed(&self.doc, &self.animated, t, scale, (w, h));
        let piped = can_pipe
            && !redeliver
            && pan.is_none()
            && self.frame.width == w
            && self.frame.height == h
            && self.shown_scroll == Some(dev);
        if !piped {
            drained = merge(drained, self.drain());
            self.reclaim();
            #[cfg(test)]
            {
                self.inline_paints += self.piped.is_some() as u32;
            }
        }
        let sent = self.pipe.as_ref().map_or(0, |p| p.sent);
        let out = self.paint_damage(
            (w, h),
            scale,
            dev,
            redeliver,
            renderers,
            piped,
            pan,
            (t0, t1, s1),
        );
        self.lower_bands(lifted);
        self.doc.set_viewport_scroll(exact);
        self.track_root_scroll();
        // A piped frame that sent nothing to raster leaves the last one
        // to take here; one that did took it before sending.
        if piped && self.pipe.as_ref().map_or(0, |p| p.sent) == sent {
            drained = merge(drained, self.drain());
        }
        if piped {
            self.anim_only = false;
            self.asked_rects = None;
            self.changed_rects = None;
        } else {
            self.watch_loops(scale, w, h);
        }
        if !self.dirty && !self.pipe_pending() {
            self.drawn = self.asked;
        }
        merge(drained, out)
    }

    /// Takes the frame rastered on the pipe into `frame`: what changed.
    fn drain(&mut self) -> Option<Damage> {
        self.pipe.as_ref()?.pending.as_ref()?;
        self.reclaim();
        let pipe = self.pipe.as_mut()?;
        let s0 = trace::now();
        let got = pipe.wait();
        trace::span("blitz.drain", s0, &[]);
        let Some((p, done)) = got else {
            // The raster thread is gone: start again, whole.
            self.pipe = None;
            self.damage.full = true;
            self.dirty = true;
            return None;
        };
        if done.shared.is_some() {
            pipe.spare_shared = done.shared;
        }
        if !done.ok || !p.full && (self.frame.width, self.frame.height) != (p.w, p.h) {
            pipe.spare.extend(done.tiles);
            pipe.spare.truncate(SPARE_TILES);
            self.damage.full = true;
            self.dirty = true;
            return None;
        }
        if p.full {
            self.frame.rgba.clear();
            self.frame.rgba.resize((p.w * p.h * 4) as usize, 0);
            self.frame.width = p.w;
            self.frame.height = p.h;
        }
        let stride = p.w as usize * 4;
        for t in &done.tiles {
            let row = t.r.w as usize * 4;
            let src = t.bucket.0 as usize * 4;
            for y in 0..t.r.h as usize {
                let dst = (t.r.y as usize + y) * stride + t.r.x as usize * 4;
                self.frame.rgba[dst..dst + row].copy_from_slice(&t.buf[y * src..y * src + row]);
            }
        }
        pipe.spare.extend(done.tiles);
        pipe.spare.truncate(SPARE_TILES);
        self.drawn = p.asked;
        let (t0, t1, t2) = p.times;
        let t3 = std::time::Instant::now();
        self.frame.timings = Timings {
            resolve_us: (t1 - t0).as_micros() as u32,
            paint_us: (t3 - t2).as_micros() as u32,
            post_us: 0,
            diff_us: (t2 - t1).as_micros() as u32,
        };
        self.frame.generation += 1;
        Some(if p.full || p.redeliver {
            Damage::Full
        } else {
            Damage::Rects(p.rects)
        })
    }

    /// Records `rects` of the frame and sends them to the raster thread.
    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        rects: Vec<Rect>,
        full: bool,
        redeliver: bool,
        (w, h): (u32, u32),
        scale: f64,
        (t0, t1): (std::time::Instant, std::time::Instant),
    ) -> Option<Damage> {
        let mut pipe = match self.pipe.take() {
            Some(p) => p,
            None => crate::rec::Pipe::new(self.piped.clone()?),
        };
        let s0 = trace::now();
        let union = self.union_pays(&rects, w, h);
        let ink = self.ink_strokes();
        let doc: &mut BaseDocument = &mut self.doc;
        let bars = paint::RootBars::new(
            doc,
            self.scroll_axes,
            &self.root_bar,
            self.root_bar.opacity(Instant::now()),
        )
        .over(ink);
        let mut tiles = Vec::with_capacity(rects.len());
        let mut filtered = false;
        // Many rectangles: one recording over their bounds, each tile
        // drawn from it, culled, or all of them in one render of it.
        let shared = (rects.len() >= SHARED_FROM).then(|| {
            let b = bounds_of(&rects);
            let mut sh = pipe
                .spare_shared
                .take()
                .unwrap_or_else(|| crate::rec::Shared {
                    scene: crate::rec::Recording::default(),
                    origin: (0, 0),
                    union: false,
                    buf: Vec::new(),
                    size: (0, 0),
                });
            sh.scene.clear();
            sh.origin = (b.x, b.y);
            sh.union = union;
            sh.size = (w, h);
            draw_rect(
                doc,
                &bars,
                &mut sh.scene,
                &mut pipe.ink,
                b,
                (b.w, b.h),
                scale,
                (w, h),
            );
            sh
        });
        for r in &rects {
            let bucket = (r.w.div_ceil(64) * 64, r.h.div_ceil(64) * 64);
            let mut tile = pipe.tile(*r, bucket);
            tile.single = match &shared {
                Some(sh) => sh.scene.filtered_in(sh.view(*r).0),
                None => draw_rect(
                    doc,
                    &bars,
                    &mut tile.scene,
                    &mut pipe.ink,
                    *r,
                    bucket,
                    scale,
                    (w, h),
                ),
            };
            filtered |= tile.single;
            tiles.push(tile);
        }
        self.last_filtered = filtered;
        #[cfg(test)]
        {
            self.shared_paints += shared.is_some() as u32;
            self.union_paints += shared.is_some() as u32 * union as u32;
        }
        trace::span(
            "blitz.record",
            s0,
            &[("rects", trace::Arg::U(rects.len() as u64))],
        );
        // The last frame, rastered meanwhile, is taken now: the raster
        // thread waits only for its copy.
        self.pipe = Some(pipe);
        let drained = self.drain();
        let Some(mut pipe) = self.pipe.take() else {
            // Its thread is gone; drain started again whole.
            return drained;
        };
        let pending = crate::rec::Pending {
            w,
            h,
            full,
            redeliver,
            rects,
            asked: self.asked,
            times: (t0, t1, std::time::Instant::now()),
        };
        if pipe.send(tiles, shared, pending) {
            self.pipe = Some(pipe);
        } else {
            self.damage.full = true;
            self.dirty = true;
        }
        drained
    }

    /// After a frame painted on the normal path: what `loops` keeps of it.
    fn watch_loops(&mut self, scale: f64, w: u32, h: u32) {
        let external = !std::mem::take(&mut self.anim_only);
        let asked = self.asked_rects.take();
        let changed = self.changed_rects.take();
        let interval = self.frame_interval.as_secs_f64();
        let t = self.doc_time();
        if self.frame.width != w || self.frame.height != h {
            self.loops.blank(&self.doc, t, interval, false);
            return;
        }
        // A whole frame only starts over: what it moved is not told apart.
        let animated: &[NodeId] = if asked.is_some() { &self.animated } else { &[] };
        self.loops.observe(
            &self.doc,
            animated,
            crate::loops::Pixels {
                w,
                h,
                rgba: &self.frame.rgba,
            },
            t,
            scale,
            (8.0 * scale).ceil(),
            interval,
            asked.as_deref(),
            (external || asked.is_none())
                .then_some(changed.as_ref().map(|(r, n)| (r.as_slice(), n.as_slice()))),
        );
        let nothing = !external && asked.as_ref().is_some_and(|a| a.is_empty());
        self.loops.blank(&self.doc, t, interval, nothing);
    }

    /// `render`'s paint, at the root's scroll in device pixels `dev`: what
    /// is damaged, or the whole frame.
    #[allow(clippy::too_many_arguments)]
    fn paint_damage(
        &mut self,
        (w, h): (u32, u32),
        scale: f64,
        dev: (i64, i64),
        redeliver: bool,
        renderers: &mut Renderers,
        piped: bool,
        pan: Option<pan::PanPlan>,
        (t0, t1, s1): (std::time::Instant, std::time::Instant, u64),
    ) -> Option<Damage> {
        // Why the frame is painted whole, for the trace: 1 damage said so,
        // 2 its size changed, 3 it scrolled and could not be moved, 4 the
        // rectangles cost more than one paint.
        let mut whole = if self.damage.full {
            1
        } else if self.frame.width != w || self.frame.height != h {
            2
        } else {
            0
        };
        let mut full = whole != 0;
        let mut moved = false;
        let mut uncovered = Vec::new();
        // A pan moved the pixels inside a box's clip, and painted boxes
        // where they were and are: what the frame changed.
        let mut shifted: Option<Vec<Rect>> = None;
        let mut boxes = Vec::new();
        let mut caught = false;
        if let Some(plan) = pan.filter(|_| !full) {
            uncovered = self.shift(&plan);
            shifted = Some(plan.changed().into_iter().collect());
            boxes = plan.extra().to_vec();
            caught = plan.caught;
            #[cfg(test)]
            {
                self.shifts += plan.moves() as u32;
                self.caught_ups += plan.caught as u32;
            }
        }
        if !full && self.shown_scroll != Some(dev) {
            let shown = self.shown_scroll;
            let margin = (8.0 * scale).ceil();
            match shown.and_then(|prev| self.blit(prev, dev, w, h, margin)) {
                Some(rects) => {
                    moved = true;
                    uncovered = rects;
                    #[cfg(test)]
                    {
                        self.blits += 1;
                    }
                }
                None => {
                    full = true;
                    whole = 3;
                }
            }
        }
        self.shown_scroll = Some(dev);
        let mut asked = (0, 0);
        let rects = if full {
            self.damage.clear();
            self.asked_rects = None;
            self.changed_rects = None;
            vec![Rect { x: 0, y: 0, w, h }]
        } else if self.damage.is_empty() && uncovered.is_empty() {
            self.asked_rects = Some(Vec::new());
            self.changed_rects = Some((Vec::new(), Vec::new()));
            // Nothing to paint; a placement still gets the frame as it is.
            return redeliver.then_some(Damage::Full);
        } else {
            let margin = (8.0 * scale).ceil();
            let mut rects = if shifted.is_some() {
                // The panned element's extents are the clip, which the
                // move covers: only what it left is painted, with the
                // margin a blit's strips get, for ink past a box's edge.
                self.damage.clear();
                uncovered = std::mem::take(&mut uncovered)
                    .into_iter()
                    .filter_map(|r| {
                        paint::DevRect {
                            x0: r.x as f64,
                            y0: r.y as f64,
                            x1: (r.x + r.w) as f64,
                            y1: (r.y + r.h) as f64,
                        }
                        .to_rect(margin, w, h)
                    })
                    .collect();
                // The boxes painted where they were and are, with the
                // margin damage gets.
                let boxes: Vec<Rect> = boxes
                    .iter()
                    .filter_map(|r| r.to_rect(margin, w, h))
                    .collect();
                if let Some(s) = shifted.as_mut() {
                    s.extend(boxes.iter().copied());
                }
                uncovered.extend(boxes);
                Vec::new()
            } else {
                self.damage.take(&self.doc, scale, w, h, margin)
            };
            // What a move uncovered goes unmerged: the strip it uncovered
            // and a scrollbar's strip meet at a corner, and as one
            // rectangle they would be the whole frame.
            rects.extend(uncovered);
            self.asked_rects = Some(rects.clone());
            self.changed_rects = (!moved && shifted.is_none()).then(|| {
                (
                    self.damage.taken_changed().to_vec(),
                    self.damage.taken_nodes().to_vec(),
                )
            });
            // Many small rectangles can cost more than one full paint: each
            // carries a fixed overhead. Walked one by one, each walks the
            // scene again: measured with `hotty bench` and dash.py, that is
            // 2-10% of a full paint on large surfaces, most where a wide
            // container's children are all walked, and at least ~64k
            // pixels' worth on small ones, so a sixteenth of the frame a
            // rectangle. Drawn from one recording (`SHARED_FROM` or more),
            // a rectangle costs only its renderer and a cull of the
            // recording (`SHARED_RECT_PX`, measured with the sprites
            // example); drawn all in one render of it (`union_pays`), the
            // clip and the copies out cost about as much again as the
            // pixels: on the sprites example, painting 38% of the surface
            // so took 9% less than a full paint, and 54% took 5% more.
            // Past that point, paint the frame once instead.
            let area = w as u64 * h as u64;
            let px: u64 = rects.iter().map(|r| r.w as u64 * r.h as u64).sum();
            let n = rects.len() as u64;
            let cost = if rects.len() < SHARED_FROM {
                px + n * (area / 16).max(64 * 1024)
            } else if self.union_pays(&rects, w, h) {
                2 * px + n * SHARED_RECT_PX
            } else {
                px + n * SHARED_RECT_PX
            };
            asked = (rects.len(), px);
            if cost > area {
                whole = 4;
                vec![Rect { x: 0, y: 0, w, h }]
            } else {
                rects
            }
        };
        let t2 = std::time::Instant::now();
        let s2 = trace::now();
        if trace::on() {
            trace::span_to(
                "blitz.damage",
                s1,
                s2,
                &[
                    ("whole", trace::Arg::U(whole)),
                    ("asked", trace::Arg::U(asked.0 as u64)),
                    ("asked_px", trace::Arg::U(asked.1)),
                ],
            );
        }
        #[cfg(test)]
        {
            self.painted = rects.iter().map(|r| r.w as u64 * r.h as u64).sum();
        }
        if rects.is_empty() {
            return redeliver.then_some(Damage::Full);
        }
        if piped {
            return self.record(rects, full, redeliver, (w, h), scale, (t0, t1));
        }
        if full {
            // What it held is painted over, every pixel of it.
            self.frame.rgba.resize((w * h * 4) as usize, 0);
            self.frame.width = w;
            self.frame.height = h;
        }
        #[cfg(test)]
        self.paint_modes.clear();
        let shared = (rects.len() >= SHARED_FROM)
            .then(|| self.record_shared(&rects, scale, (w, h), renderers.ink()));
        let union = shared.is_some() && self.union_pays(&rects, w, h);
        #[cfg(test)]
        {
            self.shared_paints += shared.is_some() as u32;
            self.union_paints += union as u32;
        }
        let mut frame_filtered = false;
        if let (true, Some(origin)) = (union, shared) {
            frame_filtered = self.paint_union(&rects, origin, (w, h), renderers);
        }
        for r in rects.iter().filter(|_| !union) {
            let filtered = self.paint_rect(
                *r,
                scale,
                w,
                h,
                renderers,
                self.last_filtered || frame_filtered,
                shared,
            );
            frame_filtered |= filtered;
        }
        self.last_filtered = frame_filtered;
        let t3 = std::time::Instant::now();
        if trace::on() {
            let px: u64 = rects.iter().map(|r| r.w as u64 * r.h as u64).sum();
            trace::span(
                "blitz.paint",
                s2,
                &[
                    ("rects", trace::Arg::U(rects.len() as u64)),
                    ("px", trace::Arg::U(px)),
                    ("w", trace::Arg::U(w as u64)),
                    ("h", trace::Arg::U(h as u64)),
                    ("moved", trace::Arg::U(moved as u64)),
                    ("shifted", trace::Arg::U(shifted.is_some() as u64)),
                    ("caught", trace::Arg::U(caught as u64)),
                ],
            );
        }
        self.frame.timings = Timings {
            resolve_us: (t1 - t0).as_micros() as u32,
            paint_us: (t3 - t2).as_micros() as u32,
            post_us: 0,
            diff_us: (t2 - t1).as_micros() as u32,
        };
        self.frame.generation += 1;
        // Moved pixels are all new to the host.
        Some(if full || redeliver || moved {
            Damage::Full
        } else if let Some(changed) = shifted {
            // What it painted again is inside the clip, or a box it
            // painted where it was and is.
            Damage::Rects(changed)
        } else {
            Damage::Rects(rects)
        })
    }

    /// Moves the frame's pixels as the root scrolled from `prev` to `now`
    /// (device pixels), as a browser moves a page it has painted. Returns
    /// what is left to paint: what the move uncovered, and the strips of
    /// the root's scrollbars, which stay where they are, each `margin`
    /// wider for what paints past its box (a shadow). None where the
    /// frame can't be moved so, and is painted whole: a box fixed to the
    /// viewport, which stays put while the rest moves, or a move past the
    /// whole surface.
    fn blit(
        &mut self,
        prev: (i64, i64),
        now: (i64, i64),
        w: u32,
        h: u32,
        margin: f64,
    ) -> Option<Vec<Rect>> {
        let (dx, dy) = (now.0 - prev.0, now.1 - prev.1);
        let (wi, hi) = (w as i64, h as i64);
        // Ink stays where the pointer drew it, as a fixed box does.
        if dx.abs() >= wi || dy.abs() >= hi || has_fixed_root_children(&self.doc) || self.inking() {
            return None;
        }
        let stride = w as usize * 4;
        let len = (wi - dx.abs()) as usize * 4;
        let (from, to) = if dx >= 0 {
            (dx as usize * 4, 0)
        } else {
            (0, (-dx) as usize * 4)
        };
        let rows = (hi - dy.abs()) as usize;
        let rgba = &mut self.frame.rgba;
        let mut row = |src: usize, dst: usize| {
            rgba.copy_within(
                src * stride + from..src * stride + from + len,
                dst * stride + to,
            );
        };
        // Rows move towards where they go, so none is overwritten first.
        if dy >= 0 {
            (0..rows).for_each(|y| row(y + dy as usize, y));
        } else {
            (0..rows).rev().for_each(|y| row(y, y + (-dy) as usize));
        }
        let mut out = Vec::new();
        let mut strip = |x: i64, y: i64, sw: i64, sh: i64| {
            let r = paint::DevRect {
                x0: x as f64,
                y0: y as f64,
                x1: (x + sw) as f64,
                y1: (y + sh) as f64,
            };
            out.extend(r.to_rect(margin, w, h));
        };
        if dy > 0 {
            strip(0, hi - dy, wi, dy);
        } else if dy < 0 {
            strip(0, 0, wi, -dy);
        }
        if dx > 0 {
            strip(wi - dx, 0, dx, hi);
        } else if dx < 0 {
            strip(0, 0, -dx, hi);
        }
        // The root's thumbs stay where they are, but the pixels moved
        // them: paint their strips again, where they are and where the move
        // took what they showed, along the axes the root scrolls.
        let (_, max) = scroll::state(&self.doc, Scroller::Viewport, self.scroll_axes);
        for (vertical, along) in [(true, max.1), (false, max.0)] {
            if along > 0.0 {
                let r = paint::root_bar_strip(&self.doc, vertical);
                let was = paint::DevRect {
                    x0: r.x0 - dx as f64,
                    y0: r.y0 - dy as f64,
                    x1: r.x1 - dx as f64,
                    y1: r.y1 - dy as f64,
                };
                out.extend(r.union(was).to_rect(margin, w, h));
            }
        }
        Some(out)
    }

    /// Keeps `damage`'s records where the pixels they stand for are, as
    /// the root scrolls (`tracked_scroll`).
    fn track_root_scroll(&mut self) {
        let at = self.doc.viewport_scroll();
        let scale = self.viewport.2 as f64;
        self.damage.shift(
            (at.x - self.tracked_scroll.0) * scale,
            (at.y - self.tracked_scroll.1) * scale,
        );
        self.tracked_scroll = (at.x, at.y);
    }

    /// `view` (SPEC §9.5) for the frame being drawn: the elements that ask
    /// and are in view, each with its area, and whether the root shows its
    /// end, when that is not what the program last heard. Not while a
    /// scroll moves, a wheel's gesture or a thumb dragged: it is then owed
    /// (`view_due`) until the scroll comes to rest. A detached surface
    /// sends none, and neither does a document with no element that asks.
    fn find_view(&mut self, scrolling: bool) {
        self.view_due = false;
        if self.detached {
            return;
        }
        let Some(window) = self.window else {
            return;
        };
        let askers = self.view_askers();
        if askers.is_empty() {
            return;
        }
        // Before 0.12 a scroll under way says nothing until it rests. From
        // it, while something moves what is shown, only an element that
        // comes into view or leaves it is news: the areas wait.
        let scrolling = scrolling || self.scroll_held();
        if scrolling && !self.v012 {
            self.view_due = true;
            return;
        }
        let moving = scrolling || self.feedback_motion(Instant::now()).is_some();
        let (cw, ch) = self.cell;
        let window = kurbo::Rect::new(
            window.x as f64 * cw,
            window.y as f64 * ch,
            (window.x + window.w) as f64 * cw,
            (window.y + window.h) as f64 * ch,
        );
        let slack = self.slack();
        let mut inside = BTreeMap::new();
        for n in askers {
            // One without an id is never reported; of two with one id, the
            // first in tree order that is shown.
            let Some(id) = self.id_of(n).filter(|id| !id.is_empty()) else {
                continue;
            };
            let margin = self
                .doc
                .get_node(n)
                .filter(|_| self.v012)
                .and_then(|n| n.attr(blitz_dom::LocalName::from("data-view-margin")))
                .and_then(scroll::Margin::parse)
                .unwrap_or_default();
            if inside.contains_key(&id) || !scroll::shown(&self.doc, n, window, slack, margin) {
                continue;
            }
            // Its area as a click's: the whole of it (§9), where it is
            // drawn.
            if let Some(area) = scroll::area(&self.doc, n, self.cell, slack) {
                inside.insert(id, area);
            }
        }
        let now = View {
            inside,
            end: scroll::at_end(&self.doc, self.scroll_axes),
        };
        if moving
            && self
                .view_heard
                .as_ref()
                .is_some_and(|h| h.inside.keys().eq(now.inside.keys()))
        {
            self.view_due = true;
            return;
        }
        if self.view_heard.as_ref() != Some(&now) {
            self.view_heard = Some(now.clone());
            self.view_event = Some(now);
        }
    }

    /// The elements with `view` in their `data-on`, in tree order (SPEC
    /// §9.5): found by a walk of the document after a delta changed it.
    fn view_askers(&mut self) -> Vec<NodeId> {
        if let Some(found) = &self.view_askers {
            return found.clone();
        }
        let mut found = Vec::new();
        let mut stack = vec![self.doc.root_node().id];
        while let Some(id) = stack.pop() {
            let Some(node) = self.doc.get_node(id) else {
                continue;
            };
            if node.is_element() && self.listens(id, "view") {
                found.push(id);
            }
            stack.extend(node.children.iter().rev().copied());
        }
        self.view_askers = Some(found.clone());
        found
    }

    /// The surface is hidden (SPEC §5.4): `view` stops, and goes on from
    /// what the program last heard once it is placed again (§9.5).
    pub fn hidden(&mut self) {
        self.drop_panes();
        self.view_event = None;
        self.view_due = false;
    }

    /// Whether a scroll of the document is held by the pointer: a thumb is
    /// dragged, the root's or an element's. Its release draws again.
    pub fn scroll_held(&self) -> bool {
        self.on_scrollbar()
    }

    /// Scroller `id` (the root element for the viewport), which layout
    /// left with less to scroll, was brought back into range by Blitz. It
    /// comes to rest where it snaps, nearest where it is, unless a wheel
    /// gesture or a thumb still holds it: that snaps it when it comes to
    /// rest. Its scrollbars stay as they were, unless the snap moved it.
    ///
    /// What it shows is painted again: for the root, the whole frame, since
    /// the pixels a scroll would move are not where they were. That is a
    /// backstop: every clamp found so far is a change of layout that the
    /// box's own damage, or `track_root_scroll`, already repaints.
    fn clamped(&mut self, id: NodeId) {
        let root = self.doc.try_root_element().map(|r| r.id);
        let s = if Some(id) == root {
            Scroller::Viewport
        } else {
            Scroller::Node(id)
        };
        let held = self.wheel_from.iter().any(|(w, _)| *w == s)
            || match s {
                Scroller::Viewport => self.root_bar.drag.is_some(),
                Scroller::Node(id) => self
                    .doc
                    .scrollbar_drag_target()
                    .is_some_and(|b| b.node_id == id),
            };
        let at = scroll::state(&self.doc, s, 3).0;
        let snapped =
            !held && scroll::snap_at_rest(&mut self.doc, s, at, ScrollSnapIntent::EndPosition);
        match s {
            Scroller::Viewport => self.damage.full = true,
            Scroller::Node(id) => {
                let scale = self.viewport.2 as f64;
                self.damage.touch(&self.doc, id, scale);
                if snapped {
                    // Blitz shows the scrollbars of what a scroll moves.
                    self.fade(id, Instant::now());
                }
            }
        }
        self.set_dirty();
    }

    /// Paints rectangle `r` of the surface into the frame.
    /// Records the frame's damage once, over the bounds of `rects`, into
    /// `shared`: the corner it was recorded from.
    fn record_shared(
        &mut self,
        rects: &[Rect],
        scale: f64,
        (w, h): (u32, u32),
        ink: &mut paint::Ink,
    ) -> (u32, u32) {
        let b = bounds_of(rects);
        let bars = paint::RootBars::new(
            &self.doc,
            self.scroll_axes,
            &self.root_bar,
            self.root_bar.opacity(Instant::now()),
        )
        .over(self.ink_strokes());
        self.shared.clear();
        draw_rect(
            &mut self.doc,
            &bars,
            &mut self.shared,
            ink,
            b,
            (b.w, b.h),
            scale,
            (w, h),
        );
        (b.x, b.y)
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_rect(
        &mut self,
        r: Rect,
        scale: f64,
        w: u32,
        h: u32,
        renderers: &mut Renderers,
        prefer_single: bool,
        shared: Option<(u32, u32)>,
    ) -> bool {
        // Render into a context of the rectangle's size rounded up to 64 px,
        // reused across frames; only `r` is copied out. The whole frame is
        // painted where it is kept instead. Either way every pixel is
        // written, so what was there need not be cleared.
        let bucket = (r.w.div_ceil(64) * 64, r.h.div_ceil(64) * 64);
        let r_render = Rect {
            x: r.x,
            y: r.y,
            w: bucket.0,
            h: bucket.1,
        };
        let ink_strokes = self.ink_strokes();
        let whole = shared.is_none() && (r.x, r.y, r.w, r.h) == (0, 0, w, h);
        let (into, size) = if whole {
            (&mut self.frame.rgba, (w, h))
        } else {
            (&mut self.scratch, bucket)
        };
        into.resize((size.0 * size.1 * 4) as usize, 0);
        let p0 = trace::now();
        #[cfg(test)]
        let fault = self.fault;
        let mut scened = 0;
        let doc: &mut BaseDocument = &mut self.doc;
        // The root's scrollbars, over everything (Blitz draws elements'),
        // and ink under them.
        let bars = paint::RootBars::new(
            doc,
            self.scroll_axes,
            &self.root_bar,
            self.root_bar.opacity(Instant::now()),
        )
        .over(ink_strokes);
        // Drawn from the frame's recording: culled to the rectangle, with
        // the renderer its filters need known beforehand.
        if let Some((ox, oy)) = shared {
            let (dx, dy) = ((r.x - ox) as f64, (r.y - oy) as f64);
            let view = kurbo::Rect::new(dx, dy, dx + r.w as f64, dy + r.h as f64);
            let single = self.shared.filtered_in(view);
            #[cfg(test)]
            self.paint_modes.push(single);
            let (renderer, _) = renderers.get(bucket, single);
            renderer.reset();
            let rec = &self.shared;
            renderer.render(
                |scene| {
                    rec.replay_in(scene, view, kurbo::Affine::translate((-dx, -dy)));
                    scened = trace::now();
                },
                into,
            );
            self.copy_out(r, r_render.w, w, p0, scened);
            return single;
        }
        // Paint directly in the normal renderer. Only scenes that actually
        // contain a filter need a second pass in the zero-worker renderer.
        let mut saw_filter = false;
        for single in [prefer_single, true] {
            #[cfg(test)]
            self.paint_modes.push(single);
            let (renderer, ink) = renderers.get(bucket, single);
            renderer.reset();
            let mut filtered = false;
            renderer.render_to_size(
                |scene| {
                    filtered = draw_rect(
                        doc,
                        &bars,
                        scene,
                        ink,
                        r,
                        (r_render.w, r_render.h),
                        scale,
                        (w, h),
                    );
                    #[cfg(test)]
                    assert!(fault != Some(Fault::Paint), "a fault while painting");
                    scened = trace::now();
                },
                into,
                size.0,
                size.1,
            );
            saw_filter |= filtered;
            if !filtered || single {
                break;
            }
        }
        if whole {
            trace_paint(r, p0, scened);
        } else {
            self.copy_out(r, r_render.w, w, p0, scened);
        }
        saw_filter
    }

    /// Copies rectangle `r` of what `paint_rect` drew into `scratch`, rows
    /// `render_w` wide, into the frame, `w` wide.
    fn union_pays(&self, rects: &[Rect], w: u32, h: u32) -> bool {
        #[cfg(test)]
        if let Some(u) = self.union {
            return u;
        }
        union_pays(rects, w, h)
    }

    /// Paints `rects`, recorded together from `origin` (`record_shared`),
    /// in one render of the surface (`rec::render_union`). Returns whether
    /// a filter showed.
    fn paint_union(
        &mut self,
        rects: &[Rect],
        origin: (u32, u32),
        (w, h): (u32, u32),
        renderers: &mut Renderers,
    ) -> bool {
        let bucket = (w.div_ceil(64) * 64, h.div_ceil(64) * 64);
        // Every pixel of it is written.
        self.scratch.resize((bucket.0 * bucket.1 * 4) as usize, 0);
        let (ox, oy) = origin;
        let views: Vec<kurbo::Rect> = rects
            .iter()
            .map(|r| {
                let (x, y) = ((r.x - ox) as f64, (r.y - oy) as f64);
                kurbo::Rect::new(x, y, x + r.w as f64, y + r.h as f64)
            })
            .collect();
        let single = views.iter().any(|v| self.shared.filtered_in(*v));
        #[cfg(test)]
        self.paint_modes.push(single);
        let p0 = trace::now();
        let (renderer, _) = renderers.get(bucket, single);
        crate::rec::render_union(&self.shared, renderer, &views, origin, &mut self.scratch);
        if trace::on() {
            let px: u64 = rects.iter().map(|r| r.w as u64 * r.h as u64).sum();
            trace::span("blitz.raster", p0, &[("px", trace::Arg::U(px))]);
        }
        for r in rects {
            crate::rec::copy_rect(
                &self.scratch,
                bucket.0,
                *r,
                &mut self.frame.rgba,
                w,
                (r.x, r.y),
            );
        }
        single
    }

    fn copy_out(&mut self, r: Rect, render_w: u32, w: u32, p0: u64, scened: u64) {
        trace_paint(r, p0, scened);
        let stride = (w * 4) as usize;
        let row = (r.w * 4) as usize;
        let src_stride = (render_w * 4) as usize;
        for y in 0..r.h as usize {
            let dst = (r.y as usize + y) * stride + r.x as usize * 4;
            self.frame.rgba[dst..dst + row]
                .copy_from_slice(&self.scratch[y * src_stride..y * src_stride + row]);
        }
    }

    /// Applies a delta's ops in order (SPEC §6.1), the whole delta having
    /// been checked ([`hotty::host::delta_of`]). An op whose target is
    /// missing changes nothing, and the ops after it still apply; the
    /// first that failed is returned, with its index.
    /// The laid-out width and height of the element with id `id`.
    #[cfg(test)]
    pub(crate) fn size_of(&self, id: &str) -> (f32, f32) {
        let n = self.doc.get_element_by_id(id).unwrap();
        let size = self.doc.get_node(n).unwrap().final_layout().size;
        (size.width, size.height)
    }

    /// How often the document was resolved, and whether the surface waits
    /// for a frame.
    #[cfg(test)]
    pub(crate) fn asked(&self) -> (u64, bool) {
        (self.resolves, self.dirty)
    }

    /// Whether the document has an element with id `id`.
    pub(crate) fn has_id(&self, id: &str) -> bool {
        self.doc.get_element_by_id(id).is_some()
    }

    pub fn apply(&mut self, ops: &[Op], m: &Metrics) -> Result<(), (usize, delta::DeltaError)> {
        let nothing = |doc: &BaseDocument, op: &Op| {
            let t = (!op.target.is_empty()).then_some(op.target.as_str());
            let k = (!op.key.is_empty()).then_some(op.key.as_str());
            delta::changes_nothing(doc, &op.op, t, k, op.value.as_deref().unwrap_or_default())
        };
        // A delta whose every op sets what is there already leaves the
        // document, and what the host shows of it, as they are: no frame.
        if ops.iter().all(|op| nothing(&self.doc, op)) {
            return Ok(());
        }
        let scene = self.begin_layer_delta(ops);
        // Keep the CPU renderer's catch-up basis for a flat frame.
        self.note_delta();
        let mut first = None;
        // Whether an op changed a node. A scroll says itself what it moved
        // (`scrolled`), and one that moved nothing has nothing to say.
        let mut changed = false;
        for (i, op) in ops.iter().enumerate() {
            let t = (!op.target.is_empty()).then_some(op.target.as_str());
            let v = op.value.as_deref().unwrap_or_default();
            let res = match op.op.as_str() {
                // `reveal` changes no node: it scrolls (SPEC §6.1).
                "reveal" => self.reveal(t, v, m),
                "scroll" => {
                    changed = true;
                    self.scroll_op(t, v, m)
                }
                name => {
                    changed |= !nothing(&self.doc, op);
                    self.delta(name, t, (!op.key.is_empty()).then_some(op.key.as_str()), v)
                }
            };
            if let Err(e) = res {
                first.get_or_insert((i, e));
            }
        }
        self.fix_focus(false);
        // Only scrolls, to where the document is already: nothing changed.
        if !changed && scene.is_none() && first.is_none() {
            return Ok(());
        }
        // A morph may have put another node under an id the host shows on.
        self.end_layer_delta(scene);
        if first.is_none() {
            self.note_panes(ops);
            self.note_camera(ops);
        }
        first.map_or(Ok(()), Err)
    }

    fn delta(
        &mut self,
        op: &str,
        t: Option<&str>,
        k: Option<&str>,
        payload: &str,
    ) -> Result<(), delta::DeltaError> {
        let scale = self.viewport.2 as f64;
        // SPEC §6.2: the program's `selected` sets which option a select
        // has, but not while the select is focused: the user's pick stays.
        let kept = focused_node(&self.doc).and_then(|select| {
            let options = self.doc.select_options(select);
            let picked = options.into_iter().find(|&o| self.doc.option_selected(o))?;
            Some((select, picked))
        });
        let Surface {
            doc,
            parse_doc,
            damage,
            pan_start,
            ..
        } = self;
        let mut gone = Vec::new();
        let mut sprite_consumers = std::collections::HashSet::new();
        if let Some(changed) = t.and_then(|id| doc.get_element_by_id(id)) {
            let replaces_subtree = matches!(op, "remove" | "text" | "morph" | "");
            sprite_consumers.extend(doc.external_svg_dependents(changed, replaces_subtree));
        }
        for &id in &sprite_consumers {
            damage.touch(doc, id, scale);
        }
        // An op that reaches what its target paints through the cascade
        // alone: a custom property, or an attribute nothing but a selector
        // reads. Not in an inline SVG, which is drawn from its source.
        let target = t.and_then(|id| doc.get_element_by_id(id));
        let style_alone = match op {
            "var" => true,
            "attr" | "unattr" => k.is_some_and(|k| {
                matches!(k, "class" | "id" | "style" | "role" | "title")
                    || k.starts_with("data-")
                    || k.starts_with("aria-")
            }),
            _ => false,
        } && target
            .and_then(|id| doc.get_node(id))
            .and_then(|n| n.element_data())
            .is_some_and(|e| e.name.ns != blitz_dom::ns!(svg));
        let res = delta::apply(
            doc,
            parse_doc,
            op,
            t,
            k,
            payload,
            &mut |d, id| {
                // A top-level morph has no target; inspect the nodes it changes.
                if t.is_none() && matches!(op, "morph" | "") {
                    for consumer in d.external_svg_dependents(id, false) {
                        if sprite_consumers.insert(consumer) {
                            damage.touch(d, consumer, scale);
                        }
                    }
                }
                if let Some(start) = pan_start.as_mut() {
                    start.before_change(d, id, scale);
                }
                if style_alone && Some(id) == target {
                    damage.touch_style(d, id, scale);
                } else {
                    damage.touch(d, id, scale);
                }
            },
            &mut gone,
        );
        if let Some(start) = self.pan_start.as_mut() {
            start.dropped(&gone);
        }
        if res.is_ok() {
            // Targets may be inserted, removed or renamed, changing an ID's
            // binding even when there was no old target to walk above.
            let may_change_ids = matches!(
                op,
                "append" | "prepend" | "before" | "after" | "remove" | "morph" | "text" | ""
            ) || (matches!(op, "attr" | "unattr") && k == Some("id"));
            if may_change_ids {
                for consumer in doc.external_svg_changed_bindings() {
                    if sprite_consumers.insert(consumer) {
                        damage.touch(doc, consumer, scale);
                    }
                }
            }
            for consumer in sprite_consumers {
                doc.invalidate_external_svg(consumer);
            }
        }
        // A dropped control's rev and history go with it: Blitz may give
        // its id to another element, whose rev starts at 0 (SPEC §6.4).
        for id in gone {
            if self.drag.is_none()
                && self
                    .other_press
                    .as_ref()
                    .is_some_and(|press| press.node == id)
            {
                self.other_press = None;
            }
            if self
                .focus_value
                .as_ref()
                .is_some_and(|(node, _)| *node == id)
            {
                self.focus_value = None;
            }
            self.revs.remove(&id);
            self.histories.remove(&id);
            if self.caret_owed.is_some_and(|(n, _)| n == id) {
                self.caret_owed = None;
            }
        }
        if let Some((select, option)) = kept
            && self.doc.option_select(option) == Some(select)
            && self.doc.pick_option(select, option)
        {
            self.damage.touch(&self.doc, select, scale);
        }
        // Nodes that show an animated image may have come or gone, and so
        // may elements that ask for `view`: all but a `var`, which changes
        // a style alone.
        self.anim_stale = true;
        if op != "var" {
            self.view_askers = None;
        }
        if self.detached {
            // The controls a delta added, or took `disabled` from, are
            // disabled too. The delta already recorded where they paint.
            self.disable_controls();
        }
        res
    }

    /// Detaches the surface (SPEC §5.5). It gives the keyboard back without
    /// a word (neither `change` nor `blur`), and its form controls act as
    /// if each had the `disabled` attribute, which the document does not
    /// get: inspection still reports the program's attributes.
    pub fn detach(&mut self) {
        if self.detached {
            return;
        }
        self.detached = true;
        self.keyboard = false;
        self.prefix = false;
        self.focus_value = None;
        self.told = None;
        self.press = false;
        // A button gesture under way ends with nothing more reported.
        self.drag = None;
        self.other_press = None;
        self.forget_feedback();
        self.move_focus(None);
        self.disable_controls();
        // `:disabled` may restyle anything, not only the controls.
        self.damage.full = true;
        self.set_dirty();
    }

    pub fn is_detached(&self) -> bool {
        self.detached
    }

    /// Puts every form control that is not in the disabled state in it: it
    /// then matches `:disabled`, and Blitz (mods/blitz/disabled-state.md)
    /// neither focuses, edits, toggles nor activates it, and paints it
    /// disabled.
    fn disable_controls(&mut self) {
        let ids: Vec<NodeId> = self
            .doc
            .tree()
            .iter()
            .filter(|(_, n)| {
                n.element_data().is_some_and(|e| {
                    e.can_be_disabled() && !e.element_state.contains(ElementState::DISABLED)
                })
            })
            .map(|(id, _)| id)
            .collect();
        for id in ids {
            self.doc
                .snapshot_node_and(id, ElementState::DISABLED | ElementState::ENABLED, |n| {
                    n.disable()
                });
        }
    }

    /// Something the document fetched from the network arrived, or failed:
    /// it is drawn again, at its new height if it has one.
    pub fn net_arrived(&mut self) {
        self.doc.handle_messages();
        self.set_dirty();
        self.damage.full = true;
        self.anim_stale = true;
    }

    pub fn resource_changed(&mut self, href: &str) {
        // What played from it stops: replaced, it plays only if it is
        // animated still (`adopt_animations`, when it is loaded again).
        self.playing.retain(|p| p.url != href);
        self.doc.handle_messages();
        self.doc.reload_resource_by_href(href);
        self.doc.handle_messages();
        self.set_dirty();
        self.damage.full = true;
        self.anim_stale = true;
    }

    /// Text per terminal row (SPEC §11): each text run goes to the row its
    /// element starts on.
    pub fn text_rows(&self, m: &Metrics) -> Vec<String> {
        let mut rows = vec![String::new(); self.rows as usize];
        let doc: &BaseDocument = &self.doc;
        let mut stack = vec![doc.root_node().id];
        while let Some(id) = stack.pop() {
            let Some(node) = doc.get_node(id) else {
                continue;
            };
            if let Some(el) = node.element_data() {
                if matches!(
                    el.name.local.as_ref(),
                    "style" | "script" | "head" | "title"
                ) {
                    continue;
                }
                if let Some(text) = el.attr(blitz_dom::LocalName::from("data-hotty-text")) {
                    push_row(&mut rows, doc, id, text, m);
                    continue;
                }
            }
            if let blitz_dom::NodeData::Text(t) = &node.data {
                let text = t.content.split_whitespace().collect::<Vec<_>>().join(" ");
                if !text.is_empty()
                    && let Some(parent) = node.parent
                {
                    push_row(&mut rows, doc, parent, &text, m);
                }
            }
            stack.extend(node.children.iter().rev().copied());
        }
        rows
    }

    // --- input -----------------------------------------------------------

    /// An element as the program wrote it (tag, attributes, text, child
    /// elements), for the shared conformance vectors (conformance/).
    pub fn inspect(&self, id: &str) -> Option<serde_json::Value> {
        let doc: &BaseDocument = &self.doc;
        let node = doc.get_node(doc.get_element_by_id(id)?)?;
        let el = node.element_data()?;
        let attrs: serde_json::Map<String, serde_json::Value> = el
            .attrs()
            .iter()
            .map(|a| (a.name.local.to_string(), a.value.clone().into()))
            .collect();
        let children: Vec<serde_json::Value> = node
            .children
            .iter()
            .filter_map(|&c| {
                let n = doc.get_node(c)?;
                let e = n.element_data()?;
                Some(serde_json::json!([
                    e.name.local.to_string(),
                    e.attr(local_name!("id")),
                    n.text_content()
                ]))
            })
            .collect();
        Some(serde_json::json!({
            "tag": el.name.local.to_string(),
            "attrs": attrs,
            "text": node.text_content(),
            "children": children,
        }))
    }

    /// The centre of the element with id `id`, in CSS pixels of the
    /// surface: where a test puts the pointer (SPEC §16).
    pub fn element_centre(&self, id: &str) -> Option<(f32, f32)> {
        let r = scroll::drawn_rect(&self.doc, self.doc.get_element_by_id(id)?)?;
        let c = r.center();
        Some((c.x as f32, c.y as f32))
    }

    pub fn keep_keyboard_after_doc(&mut self, previous: &mut Surface) {
        self.keyboard = previous.keyboard;
        self.prefix = previous.prefix;
        self.given = previous.given.take();
    }

    pub fn has_focus(&self) -> bool {
        self.keyboard
    }

    /// The text selected in the surface, for the host's copy (SPEC §11):
    /// the focused text field's selection, none from a password field, or
    /// else the document's, a line for each block, without the blocks
    /// `user-select: none` leaves out.
    pub fn selected_text(&self) -> Option<String> {
        if let Some(id) = self.focused()
            && let Some((value, anchor, focus)) = self.doc.text_input_selection(id)
        {
            let password = self
                .doc
                .get_node(id)
                .and_then(|n| n.element_data())
                .and_then(|e| e.text_input_data())
                .is_some_and(|t| t.password().is_some());
            let text = value.get(anchor.min(focus)..anchor.max(focus))?;
            return (!password && !text.is_empty()).then(|| text.to_owned());
        }
        let mut text = String::new();
        for (node, start, end) in self.doc.get_text_selection_ranges() {
            if self.unselectable(Some(node)) {
                continue;
            }
            let Some(part) = self
                .doc
                .get_node(node)
                .and_then(|n| n.element_data())
                .and_then(|e| e.inline_layout_data.as_ref())
                .and_then(|l| l.text.get(start..end))
            else {
                continue;
            };
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(part);
        }
        (!text.is_empty()).then_some(text)
    }

    /// A key, named as SPEC §10.4 writes it, for the selection in the
    /// document outside a text field (SPEC §11): `None` when there is none,
    /// or a focused text field holds the selection; else its text when the
    /// document selection's keymap binds the key to `copy`, and `Some(None)` when it does not.
    pub fn copy_key(&self, names: &[String]) -> Option<Option<String>> {
        if self
            .focused()
            .is_some_and(|id| self.doc.text_input_selection(id).is_some())
        {
            return None;
        }
        let text = self.selected_text()?;
        let keymap = self.keymap(None, keys::Reader::Selection);
        let copies = keymap.press(names).and_then(|n| keymap.lookup(n)) == Some("copy");
        Some(copies.then_some(text))
    }

    /// Drops the document's selection: the user pressed somewhere else
    /// (SPEC §11). True if there was one.
    pub fn clear_selection(&mut self) -> bool {
        if !self.doc.has_text_selection() {
            return false;
        }
        self.doc.clear_text_selection();
        self.damage.full = true;
        self.set_dirty();
        true
    }

    /// The pointer's shape over what the pointer last moved onto, as a CSS
    /// `cursor` name: the element's `cursor`, or `pointer` in a link, `text`
    /// over text. None over nothing in particular. A detached surface
    /// promises no click but a hyperlink's (SPEC §5.5): elsewhere it shows
    /// no hand, whatever the document's `cursor`, but the text pointer
    /// over text and the default one over the rest.
    pub fn cursor(&self) -> Option<&'static str> {
        let shape = self.doc.get_cursor().map(|c| c.name())?;
        if self.detached && shape == "pointer" && self.hyperlink().is_none() {
            let text = self
                .pointer_at
                .and_then(|(x, y)| {
                    let (x, y) = self.page(x, y);
                    self.doc.hit(x, y)
                })
                .is_some_and(|h| h.is_text);
            return Some(if text { "text" } else { "default" });
        }
        Some(shape)
    }

    /// The nearest `a` from what the pointer last moved onto outward.
    fn hovered_link(&self) -> Option<NodeId> {
        let mut id = self.doc.get_hover_node_id()?;
        loop {
            let node = self.doc.get_node(id)?;
            if node.element_data().is_some_and(|e| &*e.name.local == "a") {
                return Some(id);
            }
            id = node.parent?;
        }
    }

    /// The hyperlink the pointer last moved onto (SPEC §9: a link with
    /// `target="_blank"`), as its url: the terminal treats it as it treats
    /// an OSC 8 hyperlink. None over anything else, a link of the program's
    /// included.
    pub fn hyperlink(&self) -> Option<String> {
        hyperlink_url(self.doc.get_node(self.hovered_link()?)?, &self.base)
    }

    pub fn focus(&mut self, target: Option<&str>) -> Result<Vec<Event>, String> {
        let want = match target {
            Some(id) => Some(
                self.doc
                    .get_element_by_id(id)
                    .ok_or_else(|| id.to_string())?,
            ),
            None => None,
        };
        self.resolve();
        let before = self.doc.get_focussed_node_id();
        let was = self.focused();
        let had = (self.keyboard, self.prefix);
        let want = if target.is_some() {
            want.filter(|&id| self.can_focus(id, true, false))
        } else if was.is_none() {
            self.focus_order(None).into_iter().next()
        } else {
            was
        };
        let mut events = std::mem::take(&mut self.focus_events);
        if let Some(node) = want
            && Some(node) != was
        {
            self.finish_change(&mut events);
            self.carets(Vec::new(), &mut events);
            self.doc.set_focus_to(node);
        }
        self.keyboard = true;
        // `a=focus`, with `t` or without, gives the keys back (SPEC §10.5).
        self.prefix = false;
        self.wake_caret(Instant::now());
        if self.focused() != was {
            self.snapshot_focus();
        }
        let after = self.doc.get_focussed_node_id();
        self.touch_chains(before, after);
        // Focus that is where it was, with the keyboard it had, shows as it
        // did: no frame. A caret woken while it was off and a scroll into
        // view ask for theirs themselves.
        if before != after || had != (true, false) {
            self.set_dirty();
        }
        // No echo (SPEC §10.1): the program knows where it put focus.
        self.told = self.focused();
        if let Some(f) = self.focused() {
            self.bring_into_view(f);
        }
        Ok(events)
    }

    /// Focus scrolls an element into view (SPEC §5.3), along the axes the
    /// document scrolls.
    fn bring_into_view(&mut self, id: NodeId) {
        if self.scroll_axes == 0 {
            return;
        }
        self.resolve();
        let mut before = self.before_scroll(Some(id), Pace::Program);
        let (align, boxes) = (scroll::Align::Nearest, scroll::Boxes::Clipping);
        for s in scroll::into_view(&mut self.doc, id, self.scroll_axes, align, boxes) {
            // It took a coasting scroller over, and has snapped it.
            self.wheel_from.retain(|(w, _)| !before.moved || *w != s);
            self.scrolled_to(&mut before, s, Pace::Program);
        }
        self.scrolls_done(before);
    }

    /// `reveal` (SPEC §6.1): scrolls each box that holds element `t`, the
    /// innermost first and the root last, so that its border box is in
    /// view as `payload` says: its top at the top (`start`), its bottom at
    /// the bottom (`end`), or by as little as it takes (none). It scrolls
    /// only what scrolls, along the axes the document asked for, and moves
    /// neither focus nor the keyboard; the frame drawn then tells `view`
    /// (§9.5). A surface that is not placed, or an element not rendered,
    /// scrolls nothing. `m`: the terminal's cells, for laying the document
    /// out at its placement's size first.
    pub fn reveal(
        &mut self,
        t: Option<&str>,
        payload: &str,
        m: &Metrics,
    ) -> Result<(), delta::DeltaError> {
        let err = |code, detail: String| delta::DeltaError { code, detail };
        let t = t.ok_or_else(|| err("EINVAL", "op=reveal needs t=<element id>".into()))?;
        let id = self
            .doc
            .get_element_by_id(t)
            .ok_or_else(|| err("ENOTARGET", t.to_string()))?;
        let align = scroll::Align::parse(payload).ok_or_else(|| {
            err(
                "EINVAL",
                format!("op=reveal takes start, end or nothing, not {payload:?}"),
            )
        })?;
        if !self.placed || self.scroll_axes == 0 {
            return Ok(());
        }
        let (w, h) = (self.cols as u32 * m.cell_w, self.rows as u32 * m.cell_h);
        let dark = self.viewport.3;
        self.ensure_viewport(m, w, h, dark);
        self.resolve();
        if !scroll::laid_out(&self.doc, id) {
            return Ok(());
        }
        let boxes = scroll::Boxes::Scrolling;
        // The program's scroll takes over, at once, from the coast of
        // each scroller it moves.
        let mut before = self.before_scroll(Some(id), Pace::Program);
        for s in scroll::into_view(&mut self.doc, id, self.scroll_axes, align, boxes) {
            self.wheel_from.retain(|(w, _)| !before.moved || *w != s);
            self.scrolled_to(&mut before, s, Pace::Program);
        }
        self.scrolls_done(before);
        Ok(())
    }

    /// A program's scroll step (SPEC §6.1), routed and snapped as a key
    /// bound to the action with focus on `t`, or from the root without it.
    fn scroll_op(
        &mut self,
        t: Option<&str>,
        action: &str,
        m: &Metrics,
    ) -> Result<(), delta::DeltaError> {
        let k = scroll::action_scroll(action).ok_or_else(|| delta::DeltaError {
            code: "EINVAL",
            detail: format!("op=scroll needs a scroll action, not {action:?}"),
        })?;
        let from = t
            .map(|t| {
                self.doc
                    .get_element_by_id(t)
                    .ok_or_else(|| delta::DeltaError {
                        code: "ENOTARGET",
                        detail: t.to_string(),
                    })
            })
            .transpose()?;
        if !self.placed || self.scroll_axes & k.axis.bit() == 0 {
            return Ok(());
        }
        let (w, h) = (self.cols as u32 * m.cell_w, self.rows as u32 * m.cell_h);
        self.ensure_viewport(m, w, h, self.viewport.3);
        self.resolve();
        if from.is_some_and(|id| !scroll::laid_out(&self.doc, id)) {
            return Ok(());
        }
        self.scroll_step(from, k, Pace::Program);
        Ok(())
    }

    fn scroll_step(&mut self, from: Option<NodeId>, k: scroll::KeyScroll, pace: Pace) {
        // A key's step or the program's takes over from a coast, at once:
        // the key's from every coast, the program's where it scrolls.
        let mut before = self.before_scroll(from, pace);
        if let Route::Doc(s) =
            scroll::route(&self.doc, from, self.scroll_axes, k.axis, k.sign, false)
        {
            // The step takes over this scroller and snaps on its own.
            self.wheel_from.retain(|(w, _)| *w != s);
            if scroll::scroll_key(&mut self.doc, s, self.scroll_axes, k) {
                self.scrolled_to(&mut before, s, pace);
            }
        }
        self.scrolls_done(before);
    }

    pub fn blur(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        self.finish_change(&mut events);
        // A `caret` held back goes before it.
        self.carets(Vec::new(), &mut events);
        self.move_focus(None);
        let had = std::mem::replace(&mut self.keyboard, false);
        // A prefix ends with the keyboard (SPEC §10.5).
        self.prefix = false;
        self.told = None;
        if had {
            events.push(keyboard_event("blur"));
        }
        self.set_dirty();
        events
    }

    /// The element that has focus, if one has.
    fn focused(&self) -> Option<NodeId> {
        focused_node(&self.doc)
    }

    /// Focuses `want`, or nothing (also when a delta has removed it).
    fn move_focus(&mut self, want: Option<NodeId>) {
        self.move_focus_by(want, false);
    }

    /// [`move_focus`](Self::move_focus), from a pointer's press when
    /// `pointer`: as in a browser, `:focus-visible` then matches a text
    /// field and not a button.
    fn move_focus_by(&mut self, want: Option<NodeId>, pointer: bool) {
        let want = want.filter(|&id| self.doc.get_node(id).is_some());
        if self.focused() == want {
            return;
        }
        // Blitz's focused node, the root element when none: the chains
        // stop below the root, which needs no repaint for focus.
        let before = self.doc.get_focussed_node_id();
        match want {
            Some(id) if pointer => {
                self.doc.set_focus_by_pointer(id);
            }
            Some(id) => {
                self.doc.set_focus_to(id);
            }
            None => self.doc.clear_focus(),
        }
        let after = self.doc.get_focussed_node_id();
        self.touch_chains(before, after);
    }

    fn fix_focus(&mut self, layout: bool) -> bool {
        let Some(id) = self.focused() else {
            self.focus_value = None;
            self.told = None;
            return false;
        };
        if self.can_focus(id, layout, false) {
            return false;
        }
        let mut events = Vec::new();
        self.finish_change(&mut events);
        self.focus_events.extend(events);
        self.move_focus(None);
        self.told = None;
        self.caret_owed = None;
        self.set_dirty();
        true
    }

    fn focusable_kind(&self, id: NodeId, sequential: bool) -> bool {
        let Some(node) = self.doc.get_node(id) else {
            return false;
        };
        let Some(el) = node.element_data() else {
            return false;
        };
        if hyperlink_url(node, &self.base).is_some()
            || &*el.name.local == "input"
                && el
                    .attr(local_name!("type"))
                    .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
        {
            return false;
        }
        if let Some(tab) = el
            .attr(local_name!("tabindex"))
            .and_then(|t| t.trim().parse::<i32>().ok())
        {
            return !sequential || tab >= 0;
        }
        if labelable(el) {
            return true;
        }
        node.is_editing_host()
            || match el.name.local.as_ref() {
                "summary" => first_summary(&self.doc, id),
                "a" | "area" => el.attr(local_name!("href")).is_some(),
                _ => false,
            }
    }

    fn can_focus(&self, id: NodeId, layout: bool, sequential: bool) -> bool {
        if self.detached || !self.focusable_kind(id, sequential) {
            return false;
        }
        let Some(node) = self.doc.get_node(id) else {
            return false;
        };
        let Some(el) = node.element_data() else {
            return false;
        };
        let control = labelable(el);
        if !node.flags.is_in_document()
            || node.is_inert()
            || control && el.attr(local_name!("disabled")).is_some()
        {
            return false;
        }
        if layout
            && node.primary_styles().is_none_or(|s| {
                s.get_inherited_box().visibility != style::computed_values::visibility::T::Visible
                    || s.clone_display().is_contents()
            })
        {
            return false;
        }
        let mut child = None;
        let mut current = Some(id);
        while let Some(n) = current.and_then(|n| self.doc.get_node(n)) {
            if let Some(el) = n.element_data() {
                if layout
                    && n.primary_styles()
                        .is_none_or(|s| s.clone_display().is_none())
                {
                    return false;
                }
                if let Some(child) = child {
                    if control
                        && &*el.name.local == "fieldset"
                        && el.attr(local_name!("disabled")).is_some()
                        && n.children.iter().copied().find(|&c| {
                            self.doc.get_node(c).is_some_and(|x| {
                                x.data.is_element_with_tag_name(&local_name!("legend"))
                            })
                        }) != Some(child)
                    {
                        return false;
                    }
                    if layout
                        && (n.skips_contents()
                            || &*el.name.local == "details"
                                && el.attr(local_name!("open")).is_none()
                                && !first_summary(&self.doc, child))
                    {
                        return false;
                    }
                }
            }
            child = Some(n.id);
            current = n.parent;
        }
        true
    }

    /// What a primary press focuses, following the label to its control.
    fn focus_target(&self, mut id: Option<NodeId>) -> Option<NodeId> {
        while let Some(n) = id {
            let node = self.doc.get_node(n)?;
            if self.focusable_kind(n, true) {
                return self.can_focus(n, true, true).then_some(n);
            }
            if hyperlink_url(node, &self.base).is_some() {
                return None;
            }
            if node.data.is_element_with_tag_name(&local_name!("label")) {
                return label_control(&self.doc, n).filter(|&c| self.can_focus(c, true, false));
            }
            id = node.parent;
        }
        None
    }

    /// The program's word of the press that just happened (SPEC §9), when
    /// it asked (`p=1`) and the surface is not detached: `t` is the nearest
    /// element with an id, from the pressed one outward, and `mods` the
    /// modifier keys held.
    pub fn pressed(&self, mods: Mods) -> Option<Event> {
        if !self.presses || self.detached {
            return None;
        }
        let mut node = self.doc.get_hover_node_id();
        let mut target = String::new();
        let mut area = None;
        while let Some(n) = node {
            if let Some(id) = self.id_of(n).filter(|id| !id.is_empty()) {
                target = id;
                area = scroll::area(&self.doc, n, self.cell, self.slack());
                break;
            }
            node = self.doc.get_node(n).and_then(|x| x.parent);
        }
        // The pointer's step in the target, when it has `data-steps`
        // (SPEC §9, *Steps*).
        let step = self
            .pointer_at
            .and_then(|(x, y)| self.step_of(&target, x, y));
        // Where the element is (SPEC §9: `area`), and the keys held; a press
        // on no element with an id, with none held, has no detail.
        let mods = mods.bits();
        let some = area.is_some() || mods.is_some() || step.is_some();
        Some(Event {
            kind: "press",
            target,
            detail: some.then_some(Detail::Press { area, mods, step }),
        })
    }

    /// Whether the surface was detached from its placement.
    pub fn detached(&self) -> bool {
        self.detached
    }

    fn pointer_node(&self, at: &ButtonPoint) -> Option<NodeId> {
        if !self.in_window(at.cell) {
            return None;
        }
        let (x, y) = self.page(at.x, at.y);
        self.doc.hit(x, y).map(|hit| hit.node_id)
    }

    fn listener(&self, from: NodeId, takes: impl Fn(NodeId) -> bool) -> Option<NodeId> {
        let mut node = Some(from);
        while let Some(id) = node {
            if takes(id) {
                return Some(id);
            }
            node = self.doc.get_node(id)?.parent;
        }
        None
    }

    fn aux_target(&self, from: NodeId, button: u32) -> Option<NodeId> {
        if button == 2 {
            self.listener(from, |id| {
                self.listens(id, "rightbutton") || self.listens(id, "contextmenu")
            })
        } else {
            self.listener(from, |id| {
                self.listens(id, "aux")
                    && self
                        .doc
                        .get_node(id)
                        .is_some_and(|n| hyperlink_url(n, &self.base).is_none())
            })
        }
    }

    /// A button's event on `node`: from the pointer `at`, which gives its
    /// cell and its step (SPEC §9, *Steps*), or from the menu key.
    fn button_event(
        &self,
        node: NodeId,
        kind: &'static str,
        at: Option<&ButtonPoint>,
        mods: Mods,
        button: Option<u32>,
    ) -> Event {
        let cell = at.map(|a| a.cell);
        let target = self.id_of(node).unwrap_or_default();
        let element = self.doc.get_node(node);
        let (link, value) = if kind == "auxclick" {
            let link = element
                .filter(|n| n.data.is_element_with_tag_name(&local_name!("a")))
                .and_then(|n| n.attr(local_name!("href")))
                .map(|href| hotty::Link {
                    href: href.to_string(),
                    url: link_url(&self.base, href),
                });
            let value = element
                .and_then(|n| n.attr(local_name!("value")))
                .map(str::to_string);
            (link, value)
        } else {
            (None, None)
        };
        let area = (!target.is_empty() || link.is_some())
            .then(|| scroll::area(&self.doc, node, self.cell, self.slack()))
            .flatten();
        let step = at.and_then(|a| self.step_of(&target, a.x, a.y));
        let detail = Detail::PointerButton {
            area,
            cell,
            mods: mods.bits(),
            button,
            link,
            value,
            step,
        };
        Event {
            kind,
            target,
            detail: Some(detail),
        }
    }

    pub fn context_at(&mut self, at: &ButtonPoint) -> Option<Event> {
        self.resolve();
        let node = self.listener(self.pointer_node(at)?, |id| self.listens(id, "contextmenu"))?;
        Some(self.button_event(node, "contextmenu", Some(at), at.mods, None))
    }

    pub fn menu_key(&mut self, shift_f10: bool) -> Option<Event> {
        self.resolve();
        if !self.keyboard || self.prefix {
            return None;
        }
        let focus = self.focused()?;
        let key = if shift_f10 {
            "shift+f10"
        } else {
            "context_menu"
        };
        let keymap = self.keymap(Some(focus), self.control_kind(focus).reader());
        if keymap.program(key) || keymap.prefix(key) {
            return None;
        }
        let node = self.listener(focus, |id| self.listens(id, "contextmenu"))?;
        Some(self.button_event(node, "contextmenu", None, Mods::default(), None))
    }

    pub fn button_down(
        &mut self,
        button: u32,
        at: &ButtonPoint,
        context_gesture: bool,
        context_on_release: bool,
        middle_paste: bool,
    ) -> Option<(Vec<Event>, bool)> {
        self.resolve();
        let from = self.pointer_node(at)?;
        let mut events = Vec::new();
        let mut paste = false;
        let (node, action) = if button == 1
            && middle_paste
            && let Some(field) = self.text_field_at(at.x, at.y)
            && self.can_focus(field, true, false)
            && !self.listens(field, "aux")
        {
            self.middle_focus(field, at, &mut events);
            paste = true;
            (field, OtherAction::Paste)
        } else {
            let node = if context_gesture {
                self.listener(from, |id| self.listens(id, "contextmenu"))?
            } else {
                self.aux_target(from, button)?
            };
            if button == 2 && (context_gesture || !self.listens(node, "rightbutton")) {
                if !context_on_release {
                    events.push(self.button_event(node, "contextmenu", Some(at), at.mods, None));
                }
                (
                    node,
                    OtherAction::Context {
                        on_release: context_on_release,
                    },
                )
            } else {
                let drag = self
                    .id_of(node)
                    .filter(|id| !id.is_empty() && self.listens(node, "drag"))
                    .map(|id| {
                        let counts = self.counts_of(&id);
                        let steps = self.steps_at(&id, counts, at.x, at.y).unwrap_or_default();
                        Box::new(Drag {
                            counts,
                            steps,
                            path: self.path_of(&id, counts, steps),
                            start: id.clone(),
                            target: id,
                            cell: at.cell,
                            keys: at.mods,
                            in_target: Steps::default(),
                            finger: None,
                            held: false,
                            motion: Motion::new(input::stamp(), (at.x, at.y)),
                        })
                    });
                (
                    node,
                    OtherAction::Aux {
                        origin: (at.x, at.y),
                        drag,
                    },
                )
            }
        };
        self.other_press = Some(OtherPress {
            button,
            node,
            action,
        });
        let mut owed = std::mem::take(&mut self.focus_events);
        owed.extend(events);
        Some((owed, paste))
    }

    pub fn button_up(&mut self, at: &ButtonPoint) -> Vec<Event> {
        self.resolve();
        let Some(press) = self.other_press.take() else {
            return Vec::new();
        };
        let mut events = std::mem::take(&mut self.focus_events);
        match press.action {
            OtherAction::Context { on_release: true } => {
                events.push(self.button_event(press.node, "contextmenu", Some(at), at.mods, None));
            }
            OtherAction::Aux { .. } => {
                if let Some(mut drag) = self.drag.take() {
                    let target = self.drag_target(self.pointer_node(at), true);
                    let steps = self.drag_steps(&drag, at.x, at.y);
                    let in_target = self.target_steps(&target, at.x, at.y);
                    let mut e =
                        drag_event("dragend", target, at.cell, at.mods, steps, in_target, None);
                    if let Some(p) = &mut drag.path {
                        if steps != p.last {
                            p.point(steps);
                        }
                        p.take(&mut e);
                    }
                    self.drag_ended(&mut drag, (at.x, at.y), &mut e);
                    events.push(e);
                    self.pointer_released();
                } else if self
                    .pointer_node(at)
                    .and_then(|id| self.aux_target(id, press.button))
                    == Some(press.node)
                    && (press.button != 2 || self.listens(press.node, "rightbutton"))
                {
                    events.push(self.button_event(
                        press.node,
                        "auxclick",
                        Some(at),
                        at.mods,
                        Some(press.button),
                    ));
                }
            }
            _ => {}
        }
        events
    }

    pub fn button_move(&mut self, at: &ButtonPoint) -> Vec<Event> {
        self.resolve_for_input();
        let Some(press) = &mut self.other_press else {
            return Vec::new();
        };
        let mut events = std::mem::take(&mut self.focus_events);
        let mut began = None;
        if let OtherAction::Aux { origin, drag } = &mut press.action
            && (at.x - origin.0).hypot(at.y - origin.1) >= crate::TAP_SLOP
            && let Some(drag) = drag.take()
        {
            let mut start = drag_event(
                "dragstart",
                drag.start.clone(),
                drag.cell,
                drag.keys,
                drag.steps,
                Steps::default(),
                None,
            );
            if let Some(Detail::Drag { button, .. }) = &mut start.detail {
                *button = Some(press.button);
            }
            events.push(start);
            began = Some((*drag, *origin));
        }
        if let Some((drag, from)) = began {
            self.drag_began(&drag, from);
            self.drag = Some(drag);
        }
        if let Some(mut drag) = self.drag.take() {
            let target = self.drag_target(self.pointer_node(at), true);
            let steps = self.drag_steps(&drag, at.x, at.y);
            let in_target = self.target_steps(&target, at.x, at.y);
            if let Some(p) = &mut drag.path {
                p.point(steps);
            }
            let told = target != drag.target
                || target.is_empty() && at.cell != drag.cell
                || steps != drag.steps
                || in_target != drag.in_target;
            if told {
                let mut e = drag_event(
                    "drag",
                    target.clone(),
                    at.cell,
                    at.mods,
                    steps,
                    in_target,
                    None,
                );
                if let Some(p) = &mut drag.path {
                    p.take(&mut e);
                }
                events.push(e);
            }
            events.extend(self.drag_moved(&mut drag, (at.x, at.y), told));
            (
                drag.target,
                drag.cell,
                drag.keys,
                drag.steps,
                drag.in_target,
            ) = (target, at.cell, at.mods, steps, in_target);
            self.drag = Some(drag);
        }
        events
    }

    fn middle_focus(&mut self, field: NodeId, at: &ButtonPoint, events: &mut Vec<Event>) {
        let watched = self.watch(Some(field));
        let (x, y) = self.page(at.x, at.y);
        if let Some(hit) = self.doc.hit(x, y)
            && let Some(node) = self.doc.get_node(field)
            && let Some(input) = node.element_data().and_then(|e| e.text_input_data())
        {
            let layout = node.final_layout();
            let scale = self.viewport.2;
            let mut x = hit.x - layout.border.left - layout.padding.left;
            let mut y = hit.y - layout.border.top - layout.padding.top;
            if input.is_multiline {
                y += input.scroll_offset;
            } else {
                x += input.scroll_offset;
                if let Some(text) = input.editor.try_layout() {
                    y -= ((layout.content_box_height() - text.height() / text.scale()) / 2.0)
                        .max(0.0);
                }
            }
            self.doc
                .with_text_input(field, |mut text| text.move_to_point(x * scale, y * scale));
        }
        self.clear_selection();
        let before = self.doc.get_focussed_node_id();
        self.doc.set_focus_by_pointer(field);
        self.doc.select_editing_host_at(field, x, y, false);
        self.touch_chains(before, Some(field));
        self.keyboard_follows_focus(events);
        self.wake_caret(Instant::now());
        self.carets(watched, events);
        self.set_dirty();
    }

    /// Half a device pixel, in CSS pixels: an edge that close to a cell's is
    /// on it, for `area`.
    fn slack(&self) -> f64 {
        0.5 / self.viewport.2.max(f32::EPSILON) as f64
    }

    /// After a press or a release: the surface has the keyboard while an
    /// element in it has focus, and the program hears when that changes,
    /// and where the user put focus (SPEC §10.1). A text field focus leaves
    /// commits its value first.
    fn keyboard_follows_focus(&mut self, events: &mut Vec<Event>) {
        let focused = self.focused();
        if self.focus_value.as_ref().map(|(n, _)| *n) != focused {
            self.finish_change(events);
            self.snapshot_focus();
        }
        let had = self.keyboard;
        self.keyboard = focused.is_some();
        match (had, self.keyboard) {
            (true, false) => {
                self.told = None;
                self.prefix = false;
                events.push(keyboard_event("blur"));
            }
            (false, true) => {
                self.told = None;
                self.tell_focus(events);
            }
            (true, true) => self.tell_focus(events),
            (false, false) => {}
        }
    }

    /// `focus` naming the focused element, when it is another than the one
    /// the program knows (SPEC §10.1): `t` is the nearest element with an
    /// id, from it outward, and empty if none has.
    fn tell_focus(&mut self, events: &mut Vec<Event>) {
        let Some(now) = self.focused() else {
            return;
        };
        if self.told == Some(now) {
            return;
        }
        self.told = Some(now);
        // The user focused an element: a prefix ends, and the program hears
        // where its keys come from (SPEC §10.5).
        self.prefix = false;
        let mut node = Some(now);
        let mut target = String::new();
        while let Some(n) = node {
            if let Some(id) = self.id_of(n).filter(|id| !id.is_empty()) {
                target = id;
                break;
            }
            node = self.doc.get_node(n).and_then(|x| x.parent);
        }
        events.push(Event {
            kind: "focus",
            target,
            detail: None,
        });
    }

    /// A pointer event from the host (Host::pointer) at CSS pixel (`x`,
    /// `y`) of the surface, which is in its cell `cell`. Returns the events
    /// that lead, a drag's (SPEC §9.1: after `press`, before what the press
    /// causes; on the release, before its click), and the rest.
    pub fn pointer_input(
        &mut self,
        kind: PointerKind,
        x: f32,
        y: f32,
        cell: (i32, i32),
        mods: Mods,
    ) -> (Vec<Event>, Vec<Event>) {
        // Hit tests and caret snapshots both use the current layout.
        // A delta may have freed old boxes or changed which field is focused.
        self.resolve_for_input();
        // A press moves the caret of the field it is on, and a drag or a
        // release the focused one's (SPEC §9, `caret`).
        let also = match kind {
            PointerKind::Down => self.text_field_at(x, y),
            _ => None,
        };
        let watched = self.watch(also);
        let mut events = std::mem::take(&mut self.focus_events);
        let (lead, next) = self.pointer_inner(kind, x, y, cell, mods);
        events.extend(next);
        self.carets(watched, &mut events);
        (lead, events)
    }

    /// A move of the pointer in use to CSS pixel (`x`, `y`) that a later
    /// move of the same frame follows: only what needs every point the
    /// platform reported hears it, a drag's path (SPEC §9.1), its ink and
    /// its release's velocity (§9.11). The frame's last move goes through
    /// [`Surface::pointer_input`], which hit-tests, hovers, shows feedback
    /// and makes the events once for all of them.
    pub(crate) fn trail(&mut self, x: f32, y: f32) {
        if self.detached || self.on_scrollbar() {
            return;
        }
        let Some(mut d) = self.drag.take() else {
            return;
        };
        if d.path.is_some() {
            self.resolve_for_input();
            let steps = self.drag_steps(&d, x, y);
            if let Some(p) = &mut d.path {
                p.point(steps);
            }
        }
        d.motion.moved((x, y));
        if let Some(ink) = self
            .feedback
            .drag(d.finger)
            .and_then(|part| part.ink.as_mut())
        {
            let changed = ink.push((x, y));
            self.feedback.inked.extend(changed);
        }
        self.drag = Some(d);
    }

    /// The text field at CSS pixel (`x`, `y`) in the current layout, if any.
    fn text_field_at(&self, x: f32, y: f32) -> Option<NodeId> {
        let (x, y) = self.page(x, y);
        let mut n = Some(self.doc.hit(x, y)?.node_id);
        while let Some(id) = n {
            let node = self.doc.get_node(id)?;
            if (node.is_editing_host()
                || node
                    .element_data()
                    .is_some_and(|e| e.text_input_data().is_some()))
                && self.date_type(id).is_none()
            {
                return Some(id);
            }
            n = node.parent;
        }
        None
    }

    fn pointer_inner(
        &mut self,
        kind: PointerKind,
        x: f32,
        y: f32,
        cell: (i32, i32),
        mods: Mods,
    ) -> (Vec<Event>, Vec<Event>) {
        let mut lead = Vec::new();
        let held = kind == PointerKind::Down && std::mem::take(&mut self.hold_press);
        // A press while a drag is under way: the host lost its release.
        if matches!(kind, PointerKind::Down | PointerKind::Leave) {
            lead.extend(self.cancel_drag(mods));
        }
        // A press stops a coast, and is taken by it: no click.
        if kind == PointerKind::Down {
            let cut = self.cut_coasts();
            self.caught = (!cut.is_empty()).then_some(self.slot).or(self.caught);
            lead.extend(cut);
        }
        let caught = kind == PointerKind::Up && self.caught == Some(self.slot);
        if caught {
            self.caught = None;
            if self.drag.is_none() {
                let (more, _) = self.pointer_input(PointerKind::Leave, x, y, cell, mods);
                lead.extend(more);
                self.buttons = MouseEventButtons::None;
                self.press = false;
                return (lead, Vec::new());
            }
        }
        if self.root_bar_pointer(kind, x, y) {
            return (lead, Vec::new());
        }
        let mut events = self.pointer(kind, x, y, mods);
        if caught {
            events.retain(|e| e.kind != "click");
        }
        if self.detached || self.on_scrollbar() {
            return (lead, events);
        }
        match kind {
            PointerKind::Down => {
                let pressed = self.doc.get_hover_node_id();
                let start = if self.tapping {
                    None
                } else {
                    self.drag_start(pressed)
                };
                match start {
                    Some(start) => {
                        // A drag selects no text, whatever its CSS (§9.1).
                        self.doc.clear_text_selection();
                        let counts = self.counts_of(&start);
                        let steps = self.steps_at(&start, counts, x, y).unwrap_or_default();
                        let none = Steps::default();
                        lead.push(drag_event(
                            "dragstart",
                            start.clone(),
                            cell,
                            mods,
                            steps,
                            none,
                            self.finger,
                        ));
                        let path = self.path_of(&start, counts, steps);
                        let drag = Drag {
                            start: start.clone(),
                            counts,
                            target: start,
                            cell,
                            keys: mods,
                            steps,
                            in_target: none,
                            finger: self.finger,
                            held,
                            path,
                            motion: Motion::new(input::stamp(), (x, y)),
                        };
                        self.drag_began(&drag, (x, y));
                        self.drag = Some(drag);
                    }
                    // `user-select: none` (SPEC §11): Blitz anchored a
                    // selection at the press; without an anchor, nothing
                    // extends it.
                    None if self.unselectable(pressed) => self.doc.clear_text_selection(),
                    None => {}
                }
            }
            PointerKind::Move => {
                let target = self.drag_target_at(cell, true);
                let steps = self.drag.as_ref().map(|d| self.drag_steps(d, x, y));
                let in_target = self.target_steps(&target, x, y);
                if let (Some(mut d), Some(steps)) = (self.drag.take(), steps) {
                    if let Some(p) = &mut d.path {
                        p.point(steps);
                    }
                    // An event for each element crossed, and while there is
                    // none, for each cell; and for each step (§9.1).
                    let told = target != d.target
                        || (target.is_empty() && cell != d.cell)
                        || steps != d.steps
                        || in_target != d.in_target;
                    if told {
                        let t = target.clone();
                        let finger = d.finger;
                        let mut e = drag_event("drag", t, cell, mods, steps, in_target, finger);
                        if let Some(p) = &mut d.path {
                            p.take(&mut e);
                        }
                        lead.push(e);
                    }
                    lead.extend(self.drag_moved(&mut d, (x, y), told));
                    (d.target, d.cell, d.keys) = (target, cell, mods);
                    (d.steps, d.in_target) = (steps, in_target);
                    self.drag = Some(d);
                }
            }
            PointerKind::Up => {
                if let Some(mut d) = self.drag.take() {
                    let target = self.drag_target_at(cell, true);
                    let steps = self.drag_steps(&d, x, y);
                    let in_target = self.target_steps(&target, x, y);
                    // A drag is a click only where it began (§9.1): where
                    // the nearest element that opts in to drags is the one
                    // it started on, whatever its target; and one a long
                    // press began is none.
                    if d.held || self.drag_target_at(cell, false) != d.start {
                        events.retain(|e| e.kind != "click");
                    }
                    let finger = d.finger;
                    let mut e = drag_event("dragend", target, cell, mods, steps, in_target, finger);
                    if let Some(p) = &mut d.path {
                        // The release is a point where it is past the last
                        // move's step.
                        if steps != p.last {
                            p.point(steps);
                        }
                        p.take(&mut e);
                    }
                    self.drag_ended(&mut d, (x, y), &mut e);
                    lead.push(e);
                }
                self.pointer_released();
                self.click_steps(&mut events, x, y);
            }
            PointerKind::Leave => self.pointer_released(),
        }
        (lead, events)
    }

    /// Ends a drag under way without a release (SPEC §9.1: the placement
    /// went away, a new document, or the host lost the pointer): `dragend`,
    /// with no target, at the last cell the program heard of, and `cut`.
    pub fn cancel_drag(&mut self, keys: Mods) -> Option<Event> {
        self.other_press = None;
        let d = self.drag.take()?;
        let keys = if keys == Mods::default() {
            d.keys
        } else {
            keys
        };
        let none = Steps::default();
        let mut e = drag_event(
            "dragend",
            String::new(),
            d.cell,
            keys,
            d.steps,
            none,
            d.finger,
        );
        if let Some(Detail::Drag { cut, .. }) = &mut e.detail {
            *cut = true;
        }
        self.drag_cut(&d, &mut e);
        Some(e)
    }

    /// Ends every pointer's drag under way, each finger's too (SPEC §9.1:
    /// the placement went away, or a new document): their `dragend`s.
    /// The pointers are let go without a click.
    pub fn cancel_drags(&mut self) -> Vec<Event> {
        let mut out: Vec<Event> = self.cancel_drag(Mods::default()).into_iter().collect();
        self.buttons = MouseEventButtons::None;
        self.press = false;
        let current = (self.slot, self.finger);
        let keys: Vec<(u64, Option<u32>)> =
            self.parked.iter().map(|(k, p)| (*k, p.finger)).collect();
        for (key, finger) in keys {
            self.use_slot(key, finger);
            out.extend(self.cancel_drag(Mods::default()));
            self.buttons = MouseEventButtons::None;
            self.press = false;
        }
        self.use_slot(current.0, current.1);
        out
    }

    /// The pointer whose input the surface takes from now (SPEC §9.1: a
    /// drag per finger): [`MOUSE_SLOT`] for the mouse and the pen, a
    /// finger's number for it, and its `finger`. Each
    /// keeps its own drag and button; the document's pointer is wherever
    /// the last one moved it.
    pub fn use_slot(&mut self, key: u64, finger: Option<u32>) {
        if key == self.slot {
            self.finger = finger;
            return;
        }
        let now = Slot {
            drag: self.drag.take(),
            buttons: std::mem::replace(&mut self.buttons, MouseEventButtons::None),
            press: std::mem::take(&mut self.press),
            pointer_at: self.pointer_at.take(),
            finger: self.finger,
        };
        self.parked.push((self.slot, now));
        self.slot = key;
        self.finger = finger;
        if let Some(i) = self.parked.iter().position(|(k, _)| *k == key) {
            let (_, p) = self.parked.swap_remove(i);
            self.drag = p.drag;
            self.buttons = p.buttons;
            self.press = p.press;
            self.pointer_at = p.pointer_at;
        }
    }

    /// A finger lifted or was lost: its part goes. Its drag, if any, ended
    /// already.
    pub fn drop_slot(&mut self, key: u64) {
        self.parked.retain(|(k, _)| *k != key);
        self.release_press(key);
    }

    /// The counts of the `data-steps` of the element with id `id`, (0, 0)
    /// for none (SPEC §9.1).
    fn counts_of(&self, id: &str) -> (u64, u64) {
        let doc: &BaseDocument = &self.doc;
        doc.get_element_by_id(id)
            .and_then(|n| doc.get_node(n)?.element_data())
            .and_then(|el| el.attrs().iter().find(|a| &*a.name.local == "data-steps"))
            .and_then(|a| parse_steps(&a.value))
            .unwrap_or((0, 0))
    }

    /// The steps of the pointer at CSS pixel (`x`, `y`) of the surface in
    /// the element with id `id`, whose `data-steps` has `counts` (SPEC
    /// §9.1): measured against its border box where it is drawn now,
    /// wherever the pointer is. None when the element is no longer in the
    /// document.
    fn steps_at(&self, id: &str, counts: (u64, u64), x: f32, y: f32) -> Option<Steps> {
        if counts == (0, 0) {
            return Some(Steps::default());
        }
        let r = scroll::drawn_rect(&self.doc, self.doc.get_element_by_id(id)?)?;
        Some(Steps {
            x: step(x as f64 - r.x0, r.width(), counts.0),
            y: step(y as f64 - r.y0, r.height(), counts.1),
        })
    }

    /// The step of the pointer at CSS pixel (`x`, `y`) in the element with
    /// id `id`, for a pointer's press, click, auxclick or contextmenu on it
    /// (SPEC §9, *Steps*): none where it has no `data-steps`.
    fn step_of(&self, id: &str, x: f32, y: f32) -> Option<Steps> {
        self.step_in(id, x, y)
    }

    /// The step of CSS pixel (`x`, `y`) in the element with id `id`: none
    /// where it has no `data-steps`.
    fn step_in(&self, id: &str, x: f32, y: f32) -> Option<Steps> {
        if id.is_empty() {
            return None;
        }
        let counts = self.counts_of(id);
        (counts != (0, 0))
            .then(|| self.steps_at(id, counts, x, y))
            .flatten()
    }

    /// The clicks among `events`, a release's at CSS pixel (`x`, `y`),
    /// with their step (SPEC §9, *Steps*).
    fn click_steps(&self, events: &mut [Event], x: f32, y: f32) {
        for e in events.iter_mut().filter(|e| e.kind == "click") {
            let Some(s) = self.step_of(&e.target, x, y) else {
                continue;
            };
            match &mut e.detail {
                Some(Detail::Click { step, .. }) => *step = Some(s),
                d @ None => {
                    *d = Some(Detail::Click {
                        area: None,
                        mods: None,
                        href: None,
                        url: None,
                        value: None,
                        count: None,
                        step: Some(s),
                    })
                }
                _ => {}
            }
        }
    }

    /// The path of a drag of the element with id `id`, whose steps have
    /// `counts`, pressed at step `at`: where it has `path` in its `data-on`
    /// and steps (SPEC §9.1).
    fn path_of(&self, id: &str, counts: (u64, u64), at: Steps) -> Option<Box<Path>> {
        (counts != (0, 0) && self.listens_id(id, "path"))
            .then(|| Box::new(Path::new(input::stamp(), at)))
    }

    /// A drag's steps with the pointer at CSS pixel (`x`, `y`): as they
    /// last were once its element has left the document (SPEC §9.1).
    fn drag_steps(&self, d: &Drag, x: f32, y: f32) -> Steps {
        self.steps_at(&d.start, d.counts, x, y).unwrap_or(d.steps)
    }

    /// Where in `target`, a drag's target with id `target`, the pointer at
    /// CSS pixel (`x`, `y`) is (SPEC §9.1): its steps, `tx` and `ty`, for a
    /// target with `drop` in its `data-on` and `data-steps`, by the counts
    /// it has now. None for any other.
    fn target_steps(&self, target: &str, x: f32, y: f32) -> Steps {
        let drops = !target.is_empty()
            && self
                .doc
                .get_element_by_id(target)
                .is_some_and(|n| self.listens(n, "drop"));
        if !drops {
            return Steps::default();
        }
        self.steps_at(target, self.counts_of(target), x, y)
            .unwrap_or_default()
    }

    /// The pans a touch at CSS pixel (`x`, `y`) of the surface, in its cell
    /// `cell`, leaves the touched element, (horizontal, vertical), when the
    /// touch may drag (SPEC §9.1): the element is in one with `drag` in its
    /// `data-on` and an id, and its `touch-action` keeps it from panning at
    /// least one way. None when it can only pan, as any touch does.
    pub fn touch_pans(&mut self, x: f32, y: f32, cell: (i32, i32)) -> Option<(bool, bool)> {
        if self.detached || !self.in_window(cell) {
            return None;
        }
        self.resolve_for_input();
        let (px, py) = self.page(x, y);
        let hit = self.doc.hit(px, py)?.node_id;
        self.drag_start(Some(hit))?;
        let pans = scroll::touch_pans(&self.doc, hit, self.scroll_axes);
        (pans != (true, true)).then_some(pans)
    }

    /// The element that takes `word` (`gesture`, §9.8; `wheel`, §9.9) at
    /// CSS pixel (`x`, `y`) of the surface, in its cell `cell`: the nearest
    /// with `word` in its `data-on`, from the one there outward, by its id.
    /// None where there is none or it has no id, outside the placement's
    /// window, and on a detached surface.
    pub fn listener_at(&mut self, x: f32, y: f32, cell: (i32, i32), word: &str) -> Option<String> {
        if self.detached || !self.in_window(cell) {
            return None;
        }
        self.resolve_for_input();
        let (px, py) = self.page(x, y);
        let hit = self.doc.hit(px, py)?.node_id;
        let node = self.listener(hit, |id| self.listens(id, word))?;
        self.id_of(node).filter(|id| !id.is_empty())
    }

    /// Whether what is at CSS pixel (`x`, `y`) is the element with id `id`,
    /// or inside it.
    pub fn within(&mut self, id: &str, x: f32, y: f32, cell: (i32, i32)) -> bool {
        if self.detached || !self.in_window(cell) {
            return false;
        }
        self.resolve_for_input();
        let (px, py) = self.page(x, y);
        let Some(el) = self.doc.get_element_by_id(id) else {
            return false;
        };
        let hit = self.doc.hit(px, py).map(|h| h.node_id);
        hit.and_then(|h| self.listener(h, |n| n == el)).is_some()
    }

    /// The step of CSS pixel (`x`, `y`) of the surface in the element with
    /// id `id`, by its `data-steps` (SPEC §9.1): none without them.
    pub fn steps_in(&self, id: &str, x: f32, y: f32) -> (Option<u64>, Option<u64>) {
        let s = self
            .steps_at(id, self.counts_of(id), x, y)
            .unwrap_or_default();
        (s.x, s.y)
    }

    /// The size of the element with id `id`, in CSS pixels: a page of the
    /// wheel over it (SPEC §9.9). The viewport's without it.
    pub fn page_of(&self, id: Option<&str>) -> (f64, f64) {
        let doc: &BaseDocument = &self.doc;
        id.and_then(|id| doc.get_client_bounding_rect(doc.get_element_by_id(id)?))
            .map(|r| (r.width, r.height))
            .unwrap_or_else(|| {
                let (w, h, scale, ..) = self.viewport;
                let scale = f64::from(scale.max(f32::EPSILON));
                (f64::from(w) / scale, f64::from(h) / scale)
            })
    }

    /// A touch's drag ends before the finger lifts (SPEC §9.1: a second
    /// finger): `dragend`, with no target, at the last cell the program
    /// heard of, and the press it was is let go without a click.
    pub fn touch_cancel(&mut self) -> Vec<Event> {
        let (lead, _) = self.pointer_input(PointerKind::Leave, 0.0, 0.0, (0, 0), Mods::default());
        self.buttons = MouseEventButtons::None;
        self.press = false;
        lead
    }

    /// Whether a button is down on the surface: from a press it took to
    /// its release the pointer is the gesture's, and nothing is hovered
    /// for the program (SPEC §9.4).
    pub fn held(&self) -> bool {
        self.other_press.is_some()
            || self.drag.is_some()
            || !self.buttons.is_empty()
            || self
                .parked
                .iter()
                .any(|(_, p)| p.drag.is_some() || !p.buttons.is_empty())
    }

    /// Whether `cell` of the surface is in its placement's window.
    fn in_window(&self, (c, r): (i32, i32)) -> bool {
        self.window.is_some_and(|w| {
            c >= w.x as i32 && c < (w.x + w.w) as i32 && r >= w.y as i32 && r < (w.y + w.h) as i32
        })
    }

    /// The program's word of where the pointer is now (SPEC §9.4), when it
    /// asked (`v=1`), the surface is placed and not detached, and that
    /// differs from what it heard last. `cell` is the pointer's cell of the
    /// surface; on a host with `passthrough`, a point no element takes is
    /// out.
    pub fn hovered(&mut self, cell: (i32, i32), passthrough: bool) -> Option<Event> {
        if self.detached || !self.placed || self.hover.is_none() {
            return None;
        }
        let now = match self.pointer_at {
            Some((x, y)) if self.in_window(cell) => {
                self.resolve_for_input();
                let (x, y) = self.page(x, y);
                match self.doc.hit(x, y) {
                    None if passthrough => Hovered::Out,
                    hit => {
                        let mut node = hit.map(|h| h.node_id);
                        let mut target = String::new();
                        while let Some(n) = node {
                            if let Some(id) = self.id_of(n).filter(|id| !id.is_empty()) {
                                target = id;
                                break;
                            }
                            node = self.doc.get_node(n).and_then(|x| x.parent);
                        }
                        Hovered::Over(target)
                    }
                }
            }
            _ => Hovered::Out,
        };
        if self.hover.as_ref() == Some(&now) {
            return None;
        }
        let event = match &now {
            Hovered::Out => Event {
                kind: "hover",
                target: String::new(),
                detail: Some(Detail::Out { out: true }),
            },
            Hovered::Over(t) => Event {
                kind: "hover",
                target: t.clone(),
                detail: Some(Detail::Hover {
                    c: cell.0,
                    r: cell.1,
                }),
            },
        };
        self.hover = Some(now);
        Some(event)
    }

    /// Where the mouse's or the pen's pointer, at cell `cell` with `mods`
    /// held and no button down, is over an element with `move` in its
    /// `data-on` (SPEC §9.4): the `move` to send when it differs from what
    /// the program last heard, an `out` first for the one it left. None
    /// over a part the pointer passes through (`passthrough`, the feature,
    /// §9.3), or detached.
    pub fn moved(&mut self, cell: (i32, i32), mods: Mods, passthrough: bool) -> Vec<Event> {
        if self.detached || !self.placed {
            return self.move_out().into_iter().collect();
        }
        let now = match self.pointer_at {
            Some((x, y)) if self.in_window(cell) => {
                self.resolve_for_input();
                let (px, py) = self.page(x, y);
                match self.doc.hit(px, py) {
                    None if passthrough => None,
                    hit => {
                        let mut node = hit.map(|h| h.node_id);
                        let mut found = None;
                        while let Some(n) = node {
                            if self.listens(n, "move") {
                                found = self.id_of(n).filter(|id| !id.is_empty());
                                break;
                            }
                            node = self.doc.get_node(n).and_then(|x| x.parent);
                        }
                        found.map(|target| {
                            let step = self.step_in(&target, x, y);
                            Moving {
                                target,
                                cell,
                                mods,
                                step,
                                pointer: input::pointer_kind().unwrap_or(hotty::POINTER_MOUSE),
                            }
                        })
                    }
                }
            }
            _ => None,
        };
        let mut out = Vec::new();
        if self.moving.as_ref().map(|m| &m.target) != now.as_ref().map(|m| &m.target) {
            out.extend(self.move_out());
        }
        if let Some(now) = now
            && self.moving.as_ref() != Some(&now)
        {
            out.push(Event {
                kind: hotty::kind::MOVE,
                target: now.target.clone(),
                detail: Some(Detail::Move {
                    c: now.cell.0,
                    r: now.cell.1,
                    mods: now.mods.bits(),
                    step: now.step,
                }),
            });
            self.moving = Some(now);
        }
        out
    }

    /// The modifier keys held changed to `mods` with the pointer still: a
    /// `move` with them, over an element with `move` (SPEC §9.4).
    pub fn move_mods(&mut self, mods: Mods) -> Option<Event> {
        let m = self.moving.as_mut().filter(|m| m.mods != mods)?;
        m.mods = mods;
        Some(Event {
            kind: hotty::kind::MOVE,
            target: m.target.clone(),
            detail: Some(Detail::Move {
                c: m.cell.0,
                r: m.cell.1,
                mods: mods.bits(),
                step: m.step,
            }),
        })
    }

    /// The pointer left the element with `move` it was over, or a button
    /// was pressed: `out` (SPEC §9.4).
    pub fn move_out(&mut self) -> Option<Event> {
        let m = self.moving.take()?;
        Some(Event {
            kind: hotty::kind::MOVE,
            target: m.target,
            detail: Some(Detail::MoveOut),
        })
    }

    /// Whether the element with the id `id` lists `what` in its `data-on`.
    pub(crate) fn listens_id(&self, id: &str, what: &str) -> bool {
        self.doc
            .get_element_by_id(id)
            .is_some_and(|n| self.listens(n, what))
    }

    /// Whether `id`'s `data-on` lists `what`.
    fn listens(&self, id: NodeId, what: &str) -> bool {
        self.lists(id, "data-on", what)
    }

    /// Whether `id`'s attribute `name` lists the word `what`.
    fn lists(&self, id: NodeId, name: &str, what: &str) -> bool {
        self.doc
            .get_node(id)
            .and_then(|n| n.attrs())
            .and_then(|attrs| attrs.iter().find(|a| &*a.name.local == name))
            .is_some_and(|a| a.value.split_whitespace().any(|w| w == what))
    }

    /// Whether a long press at CSS pixel (`x`, `y`) of the surface, in its
    /// cell `cell`, drags (SPEC §9.1): the nearest element with `drag` in
    /// its `data-on`, from the one there outward, has an id and `hold` in
    /// its `data-drag`, and no element with `contextmenu` is nearer. A
    /// 0.11 session reads no `data-drag`.
    pub fn hold_drags(&mut self, x: f32, y: f32, cell: (i32, i32)) -> bool {
        if self.detached || !self.v012 || !self.in_window(cell) {
            return false;
        }
        self.resolve_for_input();
        let (px, py) = self.page(x, y);
        let mut node = self.doc.hit(px, py).map(|hit| hit.node_id);
        while let Some(n) = node {
            if self.listens(n, "drag") {
                return self.lists(n, "data-drag", "hold")
                    && self.id_of(n).is_some_and(|id| !id.is_empty());
            }
            if self.listens(n, "contextmenu") {
                return false;
            }
            node = self.doc.get_node(n).and_then(|n| n.parent);
        }
        false
    }

    /// What a press on `node` starts a drag on (SPEC §9.1): the nearest
    /// element, from it outward, with `drag` in its `data-on`. None when
    /// there is none, or it has no id.
    fn drag_start(&self, mut node: Option<NodeId>) -> Option<String> {
        while let Some(n) = node {
            if self.listens(n, "drag") {
                return self.id_of(n).filter(|id| !id.is_empty());
            }
            node = self.doc.get_node(n)?.parent;
        }
        None
    }

    /// A drag's target under the pointer, in `cell` (SPEC §9.1): the
    /// nearest element with an id and `drag` in its `data-on`, or `drop`
    /// with `drops`, from the one under the pointer outward; empty where
    /// there is none, outside the window included.
    fn drag_target_at(&self, cell: (i32, i32), drops: bool) -> String {
        if !self.in_window(cell) {
            return String::new();
        }
        self.drag_target(self.doc.get_hover_node_id(), drops)
    }

    fn drag_target(&self, mut node: Option<NodeId>, drops: bool) -> String {
        while let Some(n) = node {
            if (self.listens(n, "drag") || drops && self.listens(n, "drop"))
                && let Some(id) = self.id_of(n).filter(|id| !id.is_empty())
            {
                return id;
            }
            node = self.doc.get_node(n).and_then(|x| x.parent);
        }
        String::new()
    }

    /// The drag target at the centre of a cell, from this document's own
    /// hit test. Reading it never moves the pointer or changes hover.
    pub fn hit(&mut self, c: i64, r: i64, m: &Metrics) -> hotty::HitCell {
        let empty = hotty::HitCell::default();
        let (Ok(c), Ok(r)) = (i32::try_from(c), i32::try_from(r)) else {
            return empty;
        };
        if !self.placed || !self.in_window((c, r)) {
            return empty;
        }
        let (w, h) = (self.cols as u32 * m.cell_w, self.rows as u32 * m.cell_h);
        self.ensure_viewport(m, w, h, self.viewport.3);
        self.resolve();
        let x = (c as f32 + 0.5) * m.cell_w as f32 / m.scale;
        let y = (r as f32 + 0.5) * m.cell_h as f32 / m.scale;
        let (px, py) = self.page(x, y);
        let t = self.drag_target(self.doc.hit(px, py).map(|h| h.node_id), true);
        let steps = self.target_steps(&t, x, y);
        hotty::HitCell {
            t,
            tx: steps.x.map(|n| n as i64),
            ty: steps.y.map(|n| n as i64),
        }
    }

    /// Whether `node`'s `user-select` is `none`, as CSS UI 4 resolves it:
    /// `auto` is its parent's (SPEC §11).
    fn unselectable(&self, mut node: Option<NodeId>) -> bool {
        while let Some(n) = node {
            let Some(x) = self.doc.get_node(n) else {
                return false;
            };
            if let Some(style) = x.primary_styles() {
                match style.clone_user_select() {
                    UserSelect::None => return true,
                    UserSelect::Text | UserSelect::All | UserSelect::Contain => return false,
                    UserSelect::Auto => {}
                }
            }
            node = x.parent;
        }
        false
    }

    /// The mouse at CSS pixel (`x`, `y`) of the surface, for Blitz.
    fn pointer_event(
        &self,
        x: f32,
        y: f32,
        buttons: MouseEventButtons,
        mods: Mods,
    ) -> BlitzPointerEvent {
        let (page_x, page_y) = self.page(x, y);
        BlitzPointerEvent {
            id: BlitzPointerId::Mouse,
            is_primary: true,
            coords: PointerCoords {
                page_x,
                page_y,
                screen_x: x,
                screen_y: y,
                client_x: x,
                client_y: y,
            },
            button: MouseEventButton::Main,
            buttons,
            mods: modifiers(mods),
            details: PointerDetails::default(),
            element: Default::default(),
            active_pointers: Default::default(),
        }
    }

    /// Hover where a touch drag began before replaying its press; `held`:
    /// a long press began it (SPEC §9.1).
    pub fn touch_drag_start(&mut self, x: f32, y: f32, mods: Mods, held: bool) {
        self.resolve();
        self.pointer(PointerKind::Move, x, y, mods);
        self.hold_press = held;
    }

    fn pointer(&mut self, kind: PointerKind, x: f32, y: f32, mods: Mods) -> Vec<Event> {
        self.held = mods;
        let button = MouseEventButton::Main;
        match kind {
            PointerKind::Down => {
                self.buttons = MouseEventButtons::Primary;
                self.wake_caret(Instant::now());
            }
            PointerKind::Up => self.buttons = MouseEventButtons::None,
            _ => {}
        }
        // A drag's moves reach the document as hover (SPEC §9.1): Blitz
        // neither selects text with them nor takes them for a gesture of
        // its own, which would cost the release its click.
        let buttons = if self.drag.is_some() && kind == PointerKind::Move {
            MouseEventButtons::None
        } else {
            self.buttons
        };
        let mut ev = self.pointer_event(x, y, buttons, mods);
        ev.button = button;
        let ui = match kind {
            PointerKind::Move => UiEvent::PointerMove(ev),
            PointerKind::Down => UiEvent::PointerDown(ev),
            PointerKind::Up => UiEvent::PointerUp(ev),
            PointerKind::Leave => {
                self.pointer_at = None;
                let old = self.doc.get_hover_node_id();
                self.doc.clear_hover();
                self.touch_chains(old, None);
                self.set_dirty();
                return Vec::new();
            }
        };
        self.pointer_at = Some((x, y));
        let before = self.focused();
        // A held move reaches Blitz as hover. Keep pending tile damage
        // separate so only new hover, focus, selection or scroll damage
        // can invalidate the retained representation.
        let pending =
            (kind == PointerKind::Move && self.drag.is_some() && self.has_feedback_scene())
                .then(|| std::mem::take(&mut self.damage));
        let mut events = self.drive(ui);
        let pose_only = pending.is_some() && self.damage.is_empty();
        if let Some(pending) = pending {
            if pose_only {
                self.damage = pending;
            } else if !pending.is_empty() {
                self.damage.full = true;
            }
        }
        // A click takes the keyboard only by focusing an element that takes
        // focus, and a click on anything else gives it back (SPEC §10.1).
        // Browsers focus on the press; Blitz focuses some elements on the
        // click and clears focus where its click matched nothing, a button
        // included. So the press decides, and the release keeps focus as the
        // button came up unless its click focused something else (a label's
        // control). Focus the program gave or took while the button was
        // down stands: it came after the click.
        let want = match kind {
            // A press on a scrollbar's thumb focuses nothing (Blitz drags it).
            PointerKind::Down if self.doc.scrollbar_drag_target().is_some() => {
                self.press = false;
                None
            }
            PointerKind::Down => {
                self.press = true;
                Some(self.focus_target(self.doc.get_hover_node_id()))
            }
            PointerKind::Up => {
                let now = self.focused();
                let press = std::mem::take(&mut self.press);
                Some(if press && (now.is_none() || now == before) {
                    before
                } else {
                    now
                })
            }
            _ => None,
        };
        if !pose_only {
            self.set_dirty();
        }
        if self.detached {
            // It never has the keyboard, and reports nothing: not even the
            // focus Blitz gives a `summary` it toggled.
            self.move_focus(None);
            return Vec::new();
        }
        if let Some(want) = want {
            self.move_focus_by(want, true);
            self.keyboard_follows_focus(&mut events);
        }
        let selecting = kind == PointerKind::Move
            && self.buttons == MouseEventButtons::Primary
            && self.drag.is_none();
        if (kind == PointerKind::Down || selecting)
            && let Some(id) = self.focused()
        {
            let (x, y) = self.page(x, y);
            self.doc
                .select_editing_host_at(id, x, y, selecting || mods.shift);
        }
        events
    }

    /// A key offered as pressed reached the program as an edit command.
    pub fn command_key_sent(&mut self, name: &str) {
        if let Some((offered, prefix)) = self.given.take()
            && offered == name
        {
            self.prefix |= prefix;
        }
    }

    /// A key for the focused element (SPEC §10.2). After a prefix every key
    /// reaches the program (§10.5); else the element, the scroll actions
    /// and the program take it in the order §10.2 gives. Whether the
    /// surface used it, and the events it sent.
    pub fn key(&mut self, key: &Key, offer: Offer) -> (bool, Vec<Event>) {
        if !self.keyboard {
            return (false, Vec::new());
        }
        if self.dirty && self.focused().is_some() {
            self.resolve();
        }
        let mut events = std::mem::take(&mut self.focus_events);
        // A key stops a coast.
        events.extend(self.cut_coasts());
        if self.prefix {
            return (false, events);
        }
        let watched = self.watch(None);
        let (used, next) = self.plain_key(key, offer);
        events.extend(next);
        self.carets(watched, &mut events);
        (used, events)
    }

    /// A key for the focused element (SPEC §10.2): the element's use of it
    /// comes after the keys it gives to the program, which start a prefix
    /// when it is `prefix` and `offer` is the key as the program reads it
    /// (§10.5).
    fn plain_key(&mut self, key: &Key, offer: Offer) -> (bool, Vec<Event>) {
        // A press given to the program as pressed stays the program's when
        // it comes again as bytes, whatever its one name is bound to now,
        // and a `prefix` binding starts its prefix then (SPEC §10.4).
        if offer == Offer::Pressed {
            self.given = None;
        } else if let Some((name, prefix)) = self.given.take()
            && key.names() == [name]
        {
            self.prefix |= prefix;
            return (false, Vec::new());
        }
        self.held = key.mods;
        self.wake_caret(Instant::now());
        let focused = self.focused();
        let kind = focused
            .map(|id| self.control_kind(id))
            .unwrap_or(Control::None);
        let plain = !key.mods.ctrl && !key.mods.alt && !key.mods.super_;
        let keymap = self.keymap(focused, kind.reader());
        let names = key.names();
        let gives = match keymap.press(&names) {
            Some(name) if keymap.prefix(name) => Gives::Prefix,
            Some(name) if keymap.program(name) => Gives::Program,
            _ => Gives::No,
        };
        match (&key.name, kind) {
            (KeyName::Tab, _) if plain && gives == Gives::No => {
                self.resolve();
                let before = self.focused();
                let mut order = self.focus_order(before);
                if key.mods.shift {
                    order.reverse();
                }
                let next = if let Some(id) = before {
                    order
                        .iter()
                        .position(|&n| n == id)
                        .and_then(|i| order.get(i + 1).copied())
                } else {
                    order.first().copied()
                };
                let mut events = std::mem::take(&mut self.focus_events);
                self.finish_change(&mut events);
                self.move_focus(next);
                if let Some(next) = next {
                    self.snapshot_focus();
                    self.tell_focus(&mut events);
                    self.bring_into_view(next);
                } else {
                    self.keyboard = false;
                    self.told = None;
                    events.push(keyboard_event("blur"));
                }
                self.set_dirty();
                (true, events)
            }
            (KeyName::Escape, _) => (false, Vec::new()),
            _ if gives != Gives::No => {
                // Offered as pressed, the key comes again as the program
                // reads it, and starts the prefix then.
                if offer == Offer::Typed && gives == Gives::Prefix {
                    self.prefix = true;
                }
                if offer == Offer::Pressed {
                    self.given = key.names().pop().map(|n| (n, gives == Gives::Prefix));
                }
                (false, Vec::new())
            }
            (_, Control::Text | Control::TextArea) => {
                let id = focused.expect("a text control is focused");
                match self.field_key(id, key, kind == Control::TextArea, &keymap) {
                    Some(events) => {
                        self.set_dirty();
                        (true, events)
                    }
                    None => self.scroll_key(key, focused),
                }
            }
            (_, Control::Date) => {
                let id = focused.expect("a date field is focused");
                match self.date_key(id, key) {
                    Some(events) => (true, events),
                    None => self.unused_key(key, focused, &keymap),
                }
            }
            (KeyName::Space | KeyName::Enter, Control::Activatable) if plain => {
                let events = focused.map(|id| self.activate(id)).unwrap_or_default();
                self.set_dirty();
                (true, events)
            }
            (_, Control::Select) => {
                let id = focused.expect("a select is focused");
                match self.select_key(id, key) {
                    Some(events) => (true, events),
                    None => self.unused_key(key, focused, &keymap),
                }
            }
            _ => self.unused_key(key, focused, &keymap),
        }
    }

    /// A key the focused element (a text field aside) does not use: a key
    /// its keymap binds to a scroll action scrolls (SPEC §10.2, scrolling
    /// keys), and any other goes on as the surface takes keys it does not
    /// use (§5.3).
    fn unused_key(
        &mut self,
        key: &Key,
        focused: Option<NodeId>,
        keymap: &keys::Keymap,
    ) -> (bool, Vec<Event>) {
        if let Some(action) = keymap
            .press(&key.names())
            .and_then(|name| keymap.scroll(name))
            && let Some(step) = scroll::action_scroll(action)
            && self.scroll_axes & step.axis.bit() != 0
        {
            self.resolve();
            self.scroll_step(focused, step, Pace::Key);
            return (true, Vec::new());
        }
        self.scroll_key(key, focused)
    }

    fn keymap(&self, focused: Option<NodeId>, reader: keys::Reader) -> keys::Keymap {
        let body = || {
            let html = self.doc.root_element();
            html.children.iter().copied().find(|&id| {
                self.doc
                    .get_node(id)
                    .and_then(|n| n.element_data())
                    .is_some_and(|el| &*el.name.local == "body")
            })
        };
        let node = focused.or_else(body).and_then(|id| self.doc.get_node(id));
        let inner_attr = blitz_dom::LocalName::from("data-keys-inner");
        let own = node
            .and_then(|n| n.attr(blitz_dom::LocalName::from("data-keys")))
            .unwrap_or("");
        let mut inner = Vec::new();
        let mut current = if focused.is_some() {
            node.and_then(|n| n.parent)
        } else {
            node.map(|n| n.id)
        };
        while let Some(n) = current.and_then(|id| self.doc.get_node(id)) {
            if let Some(value) = n.attr(inner_attr.clone()) {
                inner.push(value);
            }
            current = n.parent;
        }
        keys::resolve(
            &self.settings.platform,
            reader,
            own,
            inner.into_iter().rev(),
        )
    }

    /// A key for the focused select `id` (SPEC §10.2, selects): Up, Down,
    /// Home, End, the page keys and a character pick an option among those
    /// not disabled, and a pick sends `change` at once, and `input` with
    /// `data-on~=input`. This host shows no list, so Space and Enter are the
    /// select's but do nothing. `None` when the key is not the select's.
    fn select_key(&mut self, id: NodeId, key: &Key) -> Option<Vec<Event>> {
        if key.mods.ctrl || key.mods.alt || key.mods.super_ {
            return None;
        }
        // Every option, a disabled one picked by `a=field` included: the
        // keys go from it to the enabled ones before or after it.
        let options = self.doc.select_options(id);
        let enabled: Vec<usize> = (0..options.len())
            .filter(|&i| !self.doc.option_disabled(options[i]))
            .collect();
        let at = options.iter().position(|&o| self.doc.option_selected(o));
        let first = enabled.first().copied();
        let pick = match &key.name {
            KeyName::Down => match at {
                Some(a) => enabled.iter().copied().find(|&i| i > a).or(Some(a)),
                None => first,
            },
            KeyName::Up => match at {
                Some(a) => enabled.iter().rev().copied().find(|&i| i < a).or(Some(a)),
                None => first,
            },
            KeyName::Home | KeyName::PageUp => first,
            KeyName::End | KeyName::PageDown => enabled.last().copied(),
            KeyName::Space | KeyName::Enter => None,
            KeyName::Char(c) => {
                let c = c.to_lowercase();
                let n = enabled.len();
                let start = at.map_or(0, |a| enabled.iter().position(|&i| i > a).unwrap_or(n));
                (0..n)
                    .map(|k| enabled[(start + k) % n])
                    .find(|&j| self.option_label(options[j]).to_lowercase().starts_with(&c))
            }
            _ => return None,
        };
        let Some(pick) = pick.filter(|&p| Some(p) != at) else {
            return Some(Vec::new());
        };
        self.doc.pick_option(id, options[pick]);
        self.damage.touch(&self.doc, id, self.viewport.2 as f64);
        self.set_dirty();
        let rev = field::bump(&mut self.revs, &self.doc, id);
        let mut events = Vec::new();
        if let Some(target) = self.id_of(id) {
            let value = self.doc.select_value(id).unwrap_or_default();
            if self.listens(id, "input") {
                events.push(Event {
                    kind: "input",
                    target: target.clone(),
                    detail: Some(Detail::Value {
                        value: value.clone(),
                        rev,
                        sel: None,
                    }),
                });
            }
            events.push(Event {
                kind: "change",
                target,
                detail: Some(Detail::Value {
                    value,
                    rev,
                    sel: None,
                }),
            });
        }
        Some(events)
    }

    /// An option's label: its `label` attribute, or its text, with white
    /// space collapsed.
    fn option_label(&self, option: NodeId) -> String {
        let Some(node) = self.doc.get_node(option) else {
            return String::new();
        };
        match node.attr(local_name!("label")) {
            Some(label) => label.to_string(),
            None => node
                .text_content()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        }
    }

    /// Applies a key in the focused field's resolved keymap.
    fn field_key(
        &mut self,
        id: NodeId,
        key: &Key,
        multiline: bool,
        keymap: &keys::Keymap,
    ) -> Option<Vec<Event>> {
        let names = key.names();
        // A press is the field's by either name, by the physical one first.
        let name = keymap.press(&names)?;
        let action = keymap.lookup(name)?.to_string();
        let extend = keymap.selects(name);
        // A field has no copy or cut with nothing selected nor in a
        // password field, and no paste where the host cannot read the
        // clipboard: the key reaches the program.
        let has = match action.as_str() {
            "copy" | "cut" => {
                self.field_state(id).is_some_and(|f| f.anchor != f.focus) && !self.password(id)
            }
            "paste" => self.can_paste,
            _ => true,
        };
        if !has {
            return None;
        }
        Some(self.field_action(id, key, &action, multiline, extend))
    }

    /// Whether text field `id` is a password field.
    fn password(&self, id: NodeId) -> bool {
        self.doc
            .get_node(id)
            .and_then(|n| n.element_data())
            .and_then(|e| e.text_input_data())
            .is_some_and(|t| t.password().is_some())
    }

    /// Text field `id`'s value and selection.
    fn field_state(&self, id: NodeId) -> Option<FieldState> {
        let (value, anchor, focus) = self.doc.text_input_selection(id)?;
        Some(FieldState {
            value,
            anchor,
            focus,
        })
    }

    /// After an action in text field `id`, which found it `before`: an
    /// edit goes into its history, as one with the last when both are of
    /// the `run` and nothing moved in between; any other action ends the
    /// run (SPEC §10.2, undo).
    fn edited(&mut self, id: NodeId, before: FieldState, run: Option<Run>) {
        let Some(after) = self.field_state(id) else {
            return;
        };
        if after.value == before.value {
            if run.is_none()
                && let Some(h) = self.histories.get_mut(&id)
            {
                h.run = None;
            }
            return;
        }
        let h = self.histories.entry(id).or_default();
        if h.after.value != before.value {
            *h = History::default();
        }
        // Typing over a selection, or deleting one, starts an edit.
        let run = run.filter(|_| before.anchor == before.focus || run == Some(Run::Typing));
        if run.is_none() || h.run != run || h.after != before {
            h.undo.push(before);
            if h.undo.len() > HISTORY {
                h.undo.remove(0);
            }
        }
        h.redo.clear();
        h.run = run;
        h.after = after;
    }

    /// Undoes text field `id`'s last edit, or with `redo` redoes the one
    /// last undone: its value and selection are put back (SPEC §10.2).
    fn undo(&mut self, id: NodeId, redo: bool) -> Vec<Event> {
        let Some(now) = self.field_state(id) else {
            return Vec::new();
        };
        let Some(h) = self.histories.get_mut(&id) else {
            return Vec::new();
        };
        if h.after.value != now.value {
            *h = History::default();
            return Vec::new();
        }
        let (from, to) = if redo {
            (&mut h.redo, &mut h.undo)
        } else {
            (&mut h.undo, &mut h.redo)
        };
        let Some(to_state) = from.pop() else {
            return Vec::new();
        };
        to.push(std::mem::replace(&mut h.after, to_state.clone()));
        h.run = None;
        self.damage.touch(&self.doc, id, self.viewport.2 as f64);
        self.doc
            .set_text_input(id, &to_state.value, to_state.anchor, to_state.focus);
        self.drive_input(Input::Dom(DomEvent::new(
            id,
            DomEventData::Input(BlitzInputEvent {
                value: to_state.value,
            }),
        )))
    }

    /// Types `text` in place of text field `id`'s selection.
    fn replace_selection(&mut self, id: NodeId, text: &str) -> Vec<Event> {
        let Some(f) = self.field_state(id) else {
            return Vec::new();
        };
        let (lo, hi) = (f.anchor.min(f.focus), f.anchor.max(f.focus));
        let new = format!("{}{text}{}", &f.value[..lo], &f.value[hi..]);
        let caret = lo + text.len();
        self.damage.touch(&self.doc, id, self.viewport.2 as f64);
        self.doc.set_text_input(id, &new, caret, caret);
        if new == f.value {
            return Vec::new();
        }
        self.drive_input(Input::Dom(DomEvent::new(
            id,
            DomEventData::Input(BlitzInputEvent { value: new }),
        )))
    }

    /// Pastes `text` into the focused text field, as `paste` does (SPEC
    /// §10.2, §11): the clipboard the host read for a `paste`, or the
    /// terminal's own paste. An `input` drops its line breaks. `None` when
    /// the surface has no text field with the keyboard: the paste is the
    /// program's.
    pub fn paste(&mut self, text: &str) -> Option<Vec<Event>> {
        if !self.keyboard {
            return None;
        }
        if self.dirty {
            self.resolve();
        }
        let id = self.focused()?;
        let multiline = match self.control_kind(id) {
            Control::Text => false,
            Control::TextArea => true,
            _ => return None,
        };
        let text = if multiline {
            text.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            text.replace(['\r', '\n'], "")
        };
        self.wake_caret(Instant::now());
        let watched = self.watch(None);
        let before = self.field_state(id)?;
        let mut events = self.replace_selection(id, &text);
        self.edited(id, before, None);
        self.bring_into_view(id);
        self.set_dirty();
        self.carets(watched, &mut events);
        Some(events)
    }

    /// Does an action of SPEC §10.2 in the text field `id`, for `key`; with
    /// `extend`, a move selects, as with Shift.
    pub(crate) fn field_action(
        &mut self,
        id: NodeId,
        key: &Key,
        action: &str,
        multiline: bool,
        extend: bool,
    ) -> Vec<Event> {
        let run = match action {
            keys::INSERT | "newline" => Some(Run::Typing),
            "delete-char-backward" | "delete-char-forward" => Some(Run::Deleting),
            "undo" | "redo" => return self.undo(id, action == "redo"),
            _ => None,
        };
        let before = self.field_state(id);
        let events = self.field_edit(id, key, action, multiline, extend);
        if let Some(before) = before {
            self.edited(id, before, run);
        }
        events
    }

    /// Does an action of SPEC §10.2 but `undo` and `redo` in the text
    /// field `id`, for `key`.
    fn field_edit(
        &mut self,
        id: NodeId,
        key: &Key,
        action: &str,
        multiline: bool,
        extend: bool,
    ) -> Vec<Event> {
        let typed = |name| Key::new(name, Mods::default());
        match action {
            "copy" | "cut" => {
                let Some(f) = self.field_state(id) else {
                    return Vec::new();
                };
                let (lo, hi) = (f.anchor.min(f.focus), f.anchor.max(f.focus));
                self.clipboard = Some(f.value[lo..hi].to_string());
                if action == "copy" {
                    return Vec::new();
                }
                self.replace_selection(id, "")
            }
            "paste" => {
                self.paste_wanted = true;
                Vec::new()
            }
            // Typing is Blitz's: a selection is replaced, a password masked.
            keys::INSERT => self.drive_key(key),
            "newline" => self.drive_key(&typed(KeyName::Enter)),
            "submit" => {
                let mut events = Vec::new();
                self.finish_change(&mut events);
                self.snapshot_focus();
                if multiline {
                    if let Some(form) = self.ancestor_with_tag(id, "form") {
                        self.doc.submit_form(form, form);
                        events.extend(self.submits(Some(form)));
                    }
                } else {
                    // Enter in a text input submits its form, Blitz's way.
                    events.extend(self.drive_key(&typed(KeyName::Enter)));
                }
                events
            }
            "line-previous" | "line-next" | "page-up" | "page-down" if multiline => {
                let rows = match action {
                    "line-previous" | "line-next" => 1,
                    _ => self.doc.text_input_rows_shown(id) as isize,
                };
                let sign = if matches!(action, "line-previous" | "page-up") {
                    -1
                } else {
                    1
                };
                self.doc.move_text_input_rows(id, sign * rows, extend);
                self.damage.touch(&self.doc, id, self.viewport.2 as f64);
                Vec::new()
            }
            _ => {
                let Some((value, anchor, focus)) = self.doc.text_input_selection(id) else {
                    return Vec::new();
                };
                let password = self.password(id);
                let field = edit::Field {
                    value: &value,
                    anchor,
                    focus,
                    multiline,
                    password,
                };
                let Some(done) = edit::apply(&field, action, extend) else {
                    return Vec::new();
                };
                let new = done.value.unwrap_or_else(|| value.clone());
                self.damage.touch(&self.doc, id, self.viewport.2 as f64);
                self.doc.set_text_input(id, &new, done.anchor, done.caret);
                if new == value {
                    return Vec::new();
                }
                self.drive_input(Input::Dom(DomEvent::new(
                    id,
                    DomEventData::Input(BlitzInputEvent { value: new }),
                )))
            }
        }
    }

    /// Text field `id`: its value and its caret, in characters.
    pub(crate) fn text_field(&self, id: &str) -> Option<(String, usize)> {
        let node = self.doc.get_element_by_id(id)?;
        let (value, _, focus) = self.doc.text_input_selection(node)?;
        let caret = edit::chars(&value[..focus]);
        Some((value, caret))
    }

    /// Text field `id`'s selection's anchor, in characters: its caret when
    /// nothing is selected.
    pub(crate) fn text_anchor(&self, id: &str) -> Option<usize> {
        let node = self.doc.get_element_by_id(id)?;
        let (value, anchor, _) = self.doc.text_input_selection(node)?;
        Some(edit::chars(&value[..anchor]))
    }

    /// Sets text field `id`'s value, and its selection's anchor and its
    /// caret, in characters.
    pub(crate) fn set_text_field(
        &mut self,
        id: &str,
        value: &str,
        anchor: usize,
        caret: usize,
    ) -> bool {
        let Some(node) = self.doc.get_element_by_id(id) else {
            return false;
        };
        let (anchor, caret) = (edit::byte_at(value, anchor), edit::byte_at(value, caret));
        self.damage.touch(&self.doc, node, self.viewport.2 as f64);
        self.doc.set_text_input(node, value, anchor, caret);
        self.snapshot_focus();
        self.set_dirty();
        true
    }

    /// Does an action in the focused text field; with `extend`, as with
    /// Shift.
    pub(crate) fn text_action(&mut self, action: &str, extend: bool) -> Vec<Event> {
        let Some(id) = self.focused() else {
            return Vec::new();
        };
        let kind = self.control_kind(id);
        if !matches!(kind, Control::Text | Control::TextArea) {
            return Vec::new();
        }
        let key = Key::new(KeyName::Other, Mods::default());
        let watched = self.watch(None);
        let mut events = self.field_action(id, &key, action, kind == Control::TextArea, extend);
        self.set_dirty();
        self.carets(watched, &mut events);
        events
    }

    /// A key the focused element has no use for, in a document that
    /// scrolls (SPEC §5.3): a key a browser scrolls with scrolls the
    /// innermost box, from the focused element outward (from the root when
    /// none is), that can still move that way. Where none can, the key goes
    /// on to the program, as every key the surface does not use does
    /// (§10.2), unless `overscroll-behavior` stops it.
    fn scroll_key(&mut self, key: &Key, focused: Option<NodeId>) -> (bool, Vec<Event>) {
        let Some(k) = scroll::key_scroll(key).filter(|_| self.scroll_axes != 0) else {
            return (false, Vec::new());
        };
        self.resolve();
        match scroll::route(&self.doc, focused, self.scroll_axes, k.axis, k.sign, false) {
            Route::Terminal => (false, Vec::new()),
            Route::Stop => (true, Vec::new()),
            Route::Doc(s) => {
                // The key's step takes over from a coast, at once, and
                // snaps on its own.
                let mut before = self.before_scroll(focused, Pace::Key);
                if before.moved {
                    self.wheel_from.retain(|(w, _)| *w != s);
                }
                if scroll::scroll_key(&mut self.doc, s, self.scroll_axes, k) {
                    self.scrolled_to(&mut before, s, Pace::Key);
                }
                self.scrolls_done(before);
                (true, Vec::new())
            }
        }
    }

    /// Where a wheel at CSS pixel (`x`, `y`) of the surface, scrolling by
    /// (`dx`, `dy`), goes as a gesture begins (SPEC §5.3).
    pub fn wheel_route(&mut self, x: f32, y: f32, dx: f64, dy: f64, stop_at_edge: bool) -> Route {
        if self.scroll_axes == 0 {
            return Route::Terminal;
        }
        self.resolve_for_input();
        let (px, py) = self.page(x, y);
        let from = self.doc.hit(px, py).map(|h| h.node_id);
        let (axis, sign) = scroll::main_axis(dx, dy);
        scroll::route(&self.doc, from, self.scroll_axes, axis, sign, stop_at_edge)
    }

    /// Where a step by (`dx`, `dy`) of a finger's pan that is latched to
    /// `s` goes: to `s`, unless `s` can take none of it, shows nothing past
    /// that edge, and the way outward from it ends at the terminal. Then
    /// it is the terminal's, as a pan past a document's edge was before
    /// pans were latched (SPEC §5.3).
    pub fn pan_route(&mut self, s: Scroller, dx: f64, dy: f64, stop_at_edge: bool) -> Route {
        self.resolve_for_input();
        let (axis, sign) = scroll::main_axis(dx, dy);
        // What it shows past that edge it goes on pulling.
        if self.glide.band(s, axis).is_some() {
            return Route::Doc(s);
        }
        let from = match s {
            Scroller::Viewport => None,
            Scroller::Node(id) => Some(id),
        };
        match scroll::route(&self.doc, from, self.scroll_axes, axis, sign, stop_at_edge) {
            Route::Terminal => Route::Terminal,
            _ => Route::Doc(s),
        }
    }

    /// Scrolls `s`, which the wheel gesture at CSS pixel (`x`, `y`) is
    /// latched to, by (`dx`, `dy`) CSS pixels, as far as it goes. It snaps
    /// when the gesture comes to rest ([`Surface::wheel_rest`]). A pointer's
    /// scroll (`hover`) then hovers what came under it; a finger's hovers
    /// nothing, and what a pointer last hovered stays as it was.
    ///
    /// `band`: the step is a hand's, a touchpad's scroll or a finger's pan
    /// under way. What `s` cannot take of it shows its content past the
    /// edge, where its `overscroll-behavior` lets it (SPEC §5.3), and a
    /// band it shows already takes the step first.
    #[allow(clippy::too_many_arguments)]
    pub fn wheel_scroll(
        &mut self,
        s: Scroller,
        x: f32,
        y: f32,
        dx: f64,
        dy: f64,
        hover: bool,
        band: bool,
    ) {
        let pointer = std::mem::replace(&mut self.pointer_at, hover.then_some((x, y)));
        self.resolve_for_input();
        self.wheel_resolved(s, dx, dy, band);
        if !hover {
            self.pointer_at = pointer;
        }
    }

    /// [`Surface::wheel_scroll`]'s step, on a document resolved for it and
    /// with the pointer where the step has it.
    fn wheel_resolved(&mut self, s: Scroller, dx: f64, dy: f64, band: bool) {
        if !self.wheel_from.iter().any(|(w, _)| *w == s) {
            self.wheel_from.push((s, scroll::state(&self.doc, s, 3).0));
        }
        let (dx, dy) = if band {
            self.pull_bands(s, dx, dy)
        } else {
            (dx, dy)
        };
        let before = scroll::state(&self.doc, s, 3).0;
        if scroll::scroll_by(&mut self.doc, s, self.scroll_axes, dx, dy) {
            self.scrolled(s);
        }
        if band {
            let after = scroll::state(&self.doc, s, 3).0;
            self.stretch_by(s, dx - (after.0 - before.0), dy - (after.1 - before.1));
        }
    }

    /// Whether a wheel gesture scrolled the document and has not come to
    /// rest here yet.
    pub fn wheel_owed(&self) -> bool {
        !self.wheel_from.is_empty()
    }

    /// The wheel gesture that scrolled the document came to rest: what it
    /// scrolled snaps, past where the gesture began, nearest where it ended
    /// (CSS Scroll Snap's intended direction and end position).
    pub fn wheel_rest(&mut self) {
        // The hand is off: what it held past an edge springs back.
        self.release_bands();
        if self.wheel_from.is_empty() {
            return;
        }
        self.resolve();
        // What still moves by itself, a notch's smooth scroll, rests
        // where it goes: on its snap position already.
        let (moving, rests): (Vec<_>, Vec<_>) = std::mem::take(&mut self.wheel_from)
            .into_iter()
            .partition(|(s, _)| self.glide.movers.iter().any(|m| m.scroller == *s));
        self.wheel_from = moving;
        for (s, from) in rests {
            if scroll::snap_at_rest(&mut self.doc, s, from, ScrollSnapIntent::Direction) {
                self.scrolled(s);
            }
        }
    }

    /// After `s` scrolled: what it shows is painted again, its scrollbars
    /// show and then fade, and what the pointer is over is found again, as
    /// a browser finds it after a scroll.
    fn scrolled(&mut self, s: Scroller) {
        let now = Instant::now();
        match s {
            Scroller::Viewport => {
                // Its pixels move at the next render (`blit`).
                self.track_root_scroll();
                self.root_bar.shown = Some(now);
            }
            Scroller::Node(id) => {
                let scale = self.viewport.2 as f64;
                self.damage.touch(&self.doc, id, scale);
                self.fade(id, now);
            }
        }
        self.set_dirty();
        if let Some((x, y)) = self.pointer_at
            && !self.held()
            && self.root_bar.drag.is_none()
        {
            let ev = self.pointer_event(x, y, MouseEventButtons::None, Mods::default());
            self.drive(UiEvent::PointerMove(ev));
        }
    }

    /// Element `id`'s scrollbars showed at `now`: they fade from then.
    fn fade(&mut self, id: NodeId, now: Instant) {
        match self.fading.iter_mut().find(|e| e.0 == id) {
            Some(e) => e.1 = now,
            None => self.fading.push((id, now)),
        }
    }

    fn damage_root_bar(&mut self) {
        for vertical in [true, false] {
            self.damage.add(paint::root_bar_strip(&self.doc, vertical));
        }
        self.set_dirty();
    }

    /// When the scrollbars that fade are next painted: as their fade
    /// begins, then a frame after each frame of it. A fixed instant, so
    /// that it comes due.
    fn fade_due(&self) -> Option<Instant> {
        let frame = self.frame_interval;
        let root = self
            .root_bar
            .shown
            .filter(|_| self.root_bar.hover.is_none() && self.root_bar.drag.is_none());
        root.into_iter()
            .chain(self.fading.iter().map(|e| e.1))
            .map(|t| {
                let start = t + scroll::FADE_DELAY;
                self.faded_at.map_or(start, |p| start.max(p + frame))
            })
            .min()
    }

    /// The tests' clock for the scrollbars of elements: Blitz paints them
    /// as of `at`, and with `shown`, those that fade now fade from then.
    #[cfg(test)]
    pub(crate) fn bars_time(&mut self, at: Instant, shown: Option<Instant>) {
        self.doc.set_frame_time(Some(at));
        if let Some(shown) = shown {
            for e in &mut self.fading {
                e.1 = shown;
            }
        }
    }

    /// For the tests: every scrollbar's fade is over. A fade goes by the
    /// clock, and a test that counts the frames of something else would
    /// count the fade's too wherever the machine took half a second.
    #[cfg(test)]
    pub(crate) fn bars_rest(&mut self) {
        self.fading.clear();
        self.root_bar.shown = None;
    }

    /// Element `id`'s scrollbars paint otherwise, by their fade or by the
    /// pointer over a thumb, and nothing else of it does: the strips they
    /// paint in are damaged ([`paint::bar_strips`]), or its extent where
    /// those cannot be told. True if anything on the surface was.
    fn damage_bars(&mut self, id: NodeId) -> bool {
        let scale = self.viewport.2 as f64;
        #[cfg(test)]
        let strips = (!self.bars_by_touch)
            .then(|| paint::bar_strips(&self.doc, id, scale))
            .flatten();
        #[cfg(not(test))]
        let strips = paint::bar_strips(&self.doc, id, scale);
        let Some(strips) = strips else {
            self.damage.touch(&self.doc, id, scale);
            return true;
        };
        let (w, h) = self.doc.viewport().window_size;
        let mut any = false;
        for strip in strips {
            if strip.to_rect(0.0, w, h).is_some() {
                self.damage.add(strip);
                any = true;
            }
        }
        any
    }

    /// Paints again the scrollbars that are fading at `now`; true if any
    /// of them paints on the surface.
    fn fade_scrollbars(&mut self, now: Instant) -> bool {
        let end = scroll::FADE_DELAY + scroll::FADE_DURATION;
        let mut changed = false;
        if let Some(t) = self.root_bar.shown
            && self.root_bar.hover.is_none()
            && self.root_bar.drag.is_none()
            && now >= t + scroll::FADE_DELAY
        {
            self.damage_root_bar();
            changed = true;
            if now >= t + end {
                self.root_bar.shown = None;
            }
        }
        // A step of a fade that paints nothing, its box scrolled out of
        // view or with nothing to scroll any more, asks for no frame, and
        // is a step all the same: the next is due a frame later.
        let mut due = changed;
        let fading = std::mem::take(&mut self.fading);
        for (id, t) in fading {
            if now >= t + scroll::FADE_DELAY {
                due = true;
                changed |= self.damage_bars(id);
            }
            if now < t + end {
                self.fading.push((id, t));
            }
        }
        if due {
            let interval = self.frame_interval;
            self.faded_at = Some(self.faded_at.map_or(now, |p| on_grid(p, now, interval)));
        }
        if changed {
            self.set_dirty();
        }
        changed
    }

    /// The root's scrollbars take the pointer where a thumb shows, as a
    /// page's do (the document hears nothing of it), and a press there
    /// drags the thumb. True if they took this event.
    fn root_bar_pointer(&mut self, kind: PointerKind, x: f32, y: f32) -> bool {
        use scroll::Axis;
        let now = Instant::now();
        let (x, y) = (x as f64, y as f64);
        let axes = self.scroll_axes;
        if let Some((axis, last)) = self.root_bar.drag {
            if kind == PointerKind::Move {
                let pos = if axis == Axis::X { x } else { y };
                let d = (pos - last) * scroll::root_drag_ratio(&self.doc, axes, axis);
                self.root_bar.drag = Some((axis, pos));
                let (dx, dy) = if axis == Axis::X { (d, 0.0) } else { (0.0, d) };
                if scroll::scroll_by(&mut self.doc, Scroller::Viewport, axes, dx, dy) {
                    self.scrolled(Scroller::Viewport);
                }
                return true;
            }
            self.root_bar.drag = None;
            self.root_bar.shown = Some(now);
            self.damage_root_bar();
            // A thumb let go comes to rest where it was dragged to.
            let at = scroll::state(&self.doc, Scroller::Viewport, 3).0;
            let end = ScrollSnapIntent::EndPosition;
            if scroll::snap_at_rest(&mut self.doc, Scroller::Viewport, at, end) {
                self.scrolled(Scroller::Viewport);
            }
            if kind != PointerKind::Leave {
                return true;
            }
        }
        let shows = self.root_bar.opacity(now) > 0.0;
        let at = match kind {
            PointerKind::Leave => None,
            _ if shows => scroll::root_thumb_at(&self.doc, axes, x, y),
            _ => None,
        };
        if at != self.root_bar.hover {
            // Leaving a thumb starts its fade again.
            if self.root_bar.hover.is_some() {
                self.root_bar.shown = Some(now);
            }
            self.root_bar.hover = at;
            self.damage_root_bar();
        }
        if kind == PointerKind::Down
            && let Some(axis) = at
        {
            self.root_bar.drag = Some((axis, if axis == Axis::X { x } else { y }));
            self.damage_root_bar();
            return true;
        }
        false
    }

    /// Whether a scrollbar has the pointer: a thumb is dragged, the root's
    /// or an element's. Nothing the pointer does then is the document's.
    pub fn on_scrollbar(&self) -> bool {
        self.root_bar.drag.is_some() || self.doc.scrollbar_drag_target().is_some()
    }

    fn drive_key(&mut self, key: &Key) -> Vec<Event> {
        let (k, code, text) = match &key.name {
            KeyName::Char(s) => (
                KbKey::Character(s.clone()),
                Code::Unidentified,
                Some(s.clone()),
            ),
            KeyName::Space => (
                KbKey::Character(" ".into()),
                Code::Space,
                Some(" ".to_string()),
            ),
            KeyName::Enter => (KbKey::Named(NamedKey::Enter), Code::Enter, None),
            KeyName::Tab => (KbKey::Named(NamedKey::Tab), Code::Tab, None),
            KeyName::Backspace => (KbKey::Named(NamedKey::Backspace), Code::Backspace, None),
            KeyName::Delete => (KbKey::Named(NamedKey::Delete), Code::Delete, None),
            KeyName::Escape => (KbKey::Named(NamedKey::Escape), Code::Escape, None),
            KeyName::Left => (KbKey::Named(NamedKey::ArrowLeft), Code::ArrowLeft, None),
            KeyName::Right => (KbKey::Named(NamedKey::ArrowRight), Code::ArrowRight, None),
            KeyName::Up => (KbKey::Named(NamedKey::ArrowUp), Code::ArrowUp, None),
            KeyName::Down => (KbKey::Named(NamedKey::ArrowDown), Code::ArrowDown, None),
            KeyName::Home => (KbKey::Named(NamedKey::Home), Code::Home, None),
            KeyName::End => (KbKey::Named(NamedKey::End), Code::End, None),
            KeyName::PageUp => (KbKey::Named(NamedKey::PageUp), Code::PageUp, None),
            KeyName::PageDown => (KbKey::Named(NamedKey::PageDown), Code::PageDown, None),
            KeyName::Other => return Vec::new(),
        };
        let mk = |state| BlitzKeyEvent {
            key: k.clone(),
            code,
            modifiers: modifiers(key.mods),
            location: Location::Standard,
            is_auto_repeating: false,
            is_composing: false,
            state,
            text: text.clone().map(Into::into),
        };
        let mut events = self.drive(UiEvent::KeyDown(mk(KeyState::Pressed)));
        events.extend(self.drive(UiEvent::KeyUp(mk(KeyState::Released))));
        events
    }

    /// Space or Enter on a button, link, checkbox or summary: a click on it,
    /// as a browser activates a control from the keyboard. Not a press:
    /// the element may be scrolled out of view, and the pointer stays where
    /// it is.
    fn activate(&mut self, id: NodeId) -> Vec<Event> {
        // Blitz makes a checkbox's state at layout.
        self.resolve();
        if !paint::intact(&self.doc, id) {
            return Vec::new();
        }
        let Some(r) = self.doc.get_client_bounding_rect(id) else {
            return Vec::new();
        };
        let (x, y) = ((r.x + r.width / 2.0) as f32, (r.y + r.height / 2.0) as f32);
        let click = self.pointer_event(x, y, MouseEventButtons::None, Mods::default());
        let mut events =
            self.drive_input(Input::Dom(DomEvent::new(id, DomEventData::Click(click))));
        self.keyboard = true;
        self.doc.set_focus_to(id);
        events.retain(|e| e.kind != "focus" && e.kind != "blur");
        events
    }

    /// Records the nodes whose paint changes when the focus moves from `a`
    /// to `b` whatever their style. (The tests' control records both
    /// chains, up to their common ancestor, which is where `:focus-within`
    /// stops changing: the damage as it was.)
    fn touch_chains(&mut self, a: Option<NodeId>, b: Option<NodeId>) {
        if a == b {
            return;
        }
        #[cfg(test)]
        if self.by_touch {
            for n in self.chains(a, b) {
                let scale = self.viewport.2 as f64;
                self.damage.touch(&self.doc, n, scale);
            }
            return;
        }
        // The two ends paint otherwise whatever their style (a caret, a
        // selection). Of those over them, the resolve says which a
        // selector restyled (`:focus-within`), and the tracker has where
        // each painted. With no element focused, Blitz names the root:
        // that end has nothing of its own to paint.
        let root = self.doc.try_root_element().map(|r| r.id);
        for n in [a, b].into_iter().flatten() {
            let scale = self.viewport.2 as f64;
            if Some(n) == root {
                self.damage.touch_style(&self.doc, n, scale);
            } else {
                self.damage.touch(&self.doc, n, scale);
            }
        }
    }

    /// Records the nodes whose paint may change when the hover moves from
    /// `a` to `b`: both chains, up to (not including) their common
    /// ancestor, which is where `:hover` stops changing. A pan may still
    /// move pixels if none of them changes its style (`pan.rs`).
    fn touch_hover_chains(&mut self, a: Option<NodeId>, b: Option<NodeId>) {
        for n in self.chains(a, b) {
            let scale = self.viewport.2 as f64;
            self.damage.touch_hover(&self.doc, n, scale);
        }
    }

    /// The nodes of both chains, `a`'s and `b`'s, up to (not including)
    /// their common ancestor.
    fn chains(&self, a: Option<NodeId>, b: Option<NodeId>) -> Vec<NodeId> {
        if a == b {
            return Vec::new();
        }
        let chain = |doc: &BaseDocument, mut id: Option<NodeId>| {
            let mut out = Vec::new();
            while let Some(n) = id {
                out.push(n);
                id = doc.get_node(n).and_then(|x| x.parent);
            }
            out
        };
        let (ca, cb) = (chain(&self.doc, a), chain(&self.doc, b));
        ca.iter()
            .filter(|n| !cb.contains(n))
            .chain(cb.iter().filter(|n| !ca.contains(n)))
            .copied()
            .collect()
    }

    fn drive(&mut self, ui: UiEvent) -> Vec<Event> {
        self.drive_input(Input::Ui(ui))
    }

    fn drive_input(&mut self, input: Input) -> Vec<Event> {
        let (is_key, is_press, dragging) = match &input {
            Input::Ui(ui) => (
                matches!(
                    ui,
                    UiEvent::KeyDown(_) | UiEvent::KeyUp(_) | UiEvent::Ime(_)
                ),
                // A press changes `:active` along the whole chain, and may
                // toggle a checkbox or a <details>: repaint everything
                // (clicks are rare).
                matches!(ui, UiEvent::PointerDown(_) | UiEvent::PointerUp(_)),
                // A drag extends the selection, which neither hover nor
                // focus shows.
                matches!(ui, UiEvent::PointerMove(_)) && self.buttons != MouseEventButtons::None,
            ),
            // An edit of a field's value (a keymap action, undo, a paste)
            // is a key's: only the field changed. A click from the
            // keyboard is a press. Every edit was a press until gov R-22,
            // and a BackSpace repainted the whole surface.
            Input::Dom(e) => {
                let edit = matches!(e.data, DomEventData::Input(_));
                (edit, !edit, false)
            }
        };
        let bar_before = self.doc.hovered_scrollbar();
        let selected = if dragging {
            self.doc.get_text_selection_ranges()
        } else {
            Vec::new()
        };
        // For damage: Blitz's focused node is the root element when none is,
        // and the chains stop below the root.
        let before = (
            self.doc.get_hover_node_id(),
            self.doc.get_focussed_node_id(),
        );
        // A key or IME edits the focused field: touched before the edit
        // (`paint::Tracker`).
        if is_key && let Some(f) = self.focused() {
            self.damage.touch(&self.doc, f, self.viewport.2 as f64);
        }
        let mut rec = Recorder {
            base: self.base.clone(),
            cell: self.cell,
            slack: self.slack(),
            mods: self.held.bits(),
            revs: std::mem::take(&mut self.revs),
            ..Recorder::default()
        };
        {
            let doc: &mut dyn Document = &mut self.doc;
            let mut driver = EventDriver::new(doc, &mut rec);
            match input {
                Input::Ui(ui) => driver.handle_ui_event(ui),
                Input::Dom(e) => driver.handle_dom_event(e),
            }
        }
        // A click on a label is a click on its control (SPEC §10.1). Blitz
        // clicks only an `input` for its label; the Recorder stopped that.
        if let Some((control, click)) = rec.label.take() {
            let doc: &mut dyn Document = &mut self.doc;
            EventDriver::new(doc, &mut rec)
                .handle_dom_event(DomEvent::new(control, DomEventData::Click(click)));
            rec.label = None;
        }
        for (id, value) in rec.editing_hosts {
            self.doc.commit_editing_host_text(id, &value);
        }
        self.revs = std::mem::take(&mut rec.revs);
        let mut events = std::mem::take(&mut rec.events);
        // What Blitz scrolled itself (an element's thumb dragged) is
        // painted again; an element's scrollbars show while the pointer is
        // on a thumb, and fade from when it leaves.
        let now = Instant::now();
        let root = self.doc.try_root_element().map(|r| r.id);
        for n in std::mem::take(&mut rec.scrolled) {
            self.scrolled_by_blitz(n, root, now);
        }
        let bar_after = self.doc.hovered_scrollbar();
        if bar_before != bar_after {
            // A thumb the pointer came over or left takes another colour
            // and shows in full.
            for b in [bar_before, bar_after].into_iter().flatten() {
                self.damage_bars(b.node_id);
                self.fade(b.node_id, now);
            }
        }
        events.extend(self.submits(rec.form));
        // Text inputs report `change` when focus leaves them (not per keystroke,
        // so typing costs no round trip).
        let focused = self.focused();
        if self.focus_value.as_ref().map(|(n, _)| *n) != focused {
            self.finish_change(&mut events);
            self.snapshot_focus();
        }
        // Events name their element, except focus, blur, and a link without
        // an id: its href is the handle (SPEC §9).
        events.retain(|e| {
            !e.target.is_empty()
                || matches!(e.kind, "focus" | "blur")
                || matches!(e.detail, Some(Detail::Click { href: Some(_), .. }))
        });
        if is_press {
            self.damage.full = true;
        } else {
            let after = (
                self.doc.get_hover_node_id(),
                self.doc.get_focussed_node_id(),
            );
            if before.0 != after.0 {
                self.note_hover();
                if self.doc.hover_may_change_paint() {
                    self.touch_hover_chains(before.0, after.0);
                }
            }
            self.touch_chains(before.1, after.1);
            let scale = self.viewport.2 as f64;
            if is_key && let Some(f) = focused {
                self.damage.touch(&self.doc, f, scale);
            }
            if dragging {
                // The text whose highlight changed, and a text field's own
                // selection (a drag inside the focused field). A focused
                // element that is no field has none.
                let focused = focused.filter(|&f| {
                    self.doc.get_node(f).is_some_and(|n| {
                        n.is_editing_host()
                            || n.element_data()
                                .is_some_and(|e| e.text_input_data().is_some())
                    })
                });
                let now = self.doc.get_text_selection_ranges();
                let changed: Vec<NodeId> = selected
                    .iter()
                    .filter(|r| !now.contains(r))
                    .chain(now.iter().filter(|r| !selected.contains(r)))
                    .map(|r| r.0)
                    .chain(focused)
                    .collect();
                for n in changed {
                    self.damage.touch(&self.doc, n, scale);
                }
            }
        }
        events
    }

    /// Blitz scrolled `n` itself (the root for the viewport).
    fn scrolled_by_blitz(&mut self, n: NodeId, root: Option<NodeId>, now: Instant) {
        if Some(n) == root {
            self.damage.full = true;
            self.root_bar.shown = Some(now);
        } else {
            let scale = self.viewport.2 as f64;
            self.damage.touch(&self.doc, n, scale);
            self.fade(n, now);
        }
        self.set_dirty();
    }

    /// Form submissions arrive as navigations (Blitz submits forms by
    /// navigating). They never navigate here: they become `submit`, of
    /// `form` or else of the focused element's form.
    fn submits(&mut self, form: Option<NodeId>) -> Vec<Event> {
        let navs: Vec<NavigationOptions> = std::mem::take(&mut *self.nav.0.lock().unwrap());
        let mut events = Vec::new();
        for nav in navs {
            let form = form.or_else(|| {
                self.focused()
                    .and_then(|f| self.ancestor_with_tag(f, "form"))
            });
            let Some(form) = form else { continue };
            events.push(Event {
                kind: "submit",
                target: self.id_of(form).unwrap_or_default(),
                detail: Some(Detail::Fields {
                    fields: form_fields(&nav),
                }),
            });
        }
        events
    }

    fn snapshot_focus(&mut self) {
        self.focus_value = self
            .focused()
            .and_then(|id| self.text_value(id).map(|v| (id, v)));
    }

    fn finish_change(&mut self, events: &mut Vec<Event>) {
        if let Some((id, old)) = self.focus_value.take()
            && let Some(new) = self.text_value(id)
            && new != old
            && let Some(target) = self.id_of(id)
        {
            let rev = self.rev(id);
            events.push(Event {
                kind: "change",
                target,
                detail: Some(Detail::Value {
                    value: new,
                    rev,
                    sel: None,
                }),
            });
        }
    }

    fn text_value(&self, id: NodeId) -> Option<String> {
        if self.date_type(id).is_some() {
            // Its every change was sent (surface/date.rs).
            return None;
        }
        let el = self.doc.get_node(id)?.element_data()?;
        el.editor_data().map(|t| t.value())
    }

    fn id_of(&self, id: NodeId) -> Option<String> {
        self.doc
            .get_node(id)?
            .attr(local_name!("id"))
            .map(str::to_string)
    }

    fn ancestor_with_tag(&self, mut id: NodeId, tag: &str) -> Option<NodeId> {
        loop {
            let node = self.doc.get_node(id)?;
            if node.element_data().is_some_and(|e| &*e.name.local == tag) {
                return Some(id);
            }
            id = node.parent?;
        }
    }

    fn focus_order(&self, include: Option<NodeId>) -> Vec<NodeId> {
        let mut order = Vec::new();
        let mut stack = vec![self.doc.root_node().id];
        while let Some(id) = stack.pop() {
            let Some(node) = self.doc.get_node(id) else {
                continue;
            };
            if Some(id) == include || self.can_focus(id, true, true) {
                order.push(id);
            }
            stack.extend(node.children.iter().rev().copied());
        }
        order
    }

    fn control_kind(&self, id: NodeId) -> Control {
        let Some(node) = self.doc.get_node(id) else {
            return Control::None;
        };
        let Some(el) = node.element_data() else {
            return Control::None;
        };
        if node.is_editing_host() {
            return Control::TextArea;
        }
        if self.date_type(id).is_some() {
            return Control::Date;
        }
        match el.name.local.as_ref() {
            "textarea" => Control::TextArea,
            "input" if el.text_input_data().is_some() => Control::Text,
            "button" | "a" | "summary" | "input" => Control::Activatable,
            "select" => Control::Select,
            _ => Control::None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    None,
    Text,
    TextArea,
    Activatable,
    Select,
    /// A date or time input (surface/date.rs).
    Date,
}

impl Control {
    fn reader(self) -> keys::Reader {
        match self {
            Self::Text => keys::Reader::Input,
            Self::TextArea => keys::Reader::Multiline,
            Self::Activatable => keys::Reader::Button,
            Self::Select => keys::Reader::Select,
            Self::Date => keys::Reader::Date,
            Self::None => keys::Reader::Element,
        }
    }
}

/// What a surface hands Blitz's event driver: input from the host, or a
/// DOM event of its own (a click from the keyboard).
enum Input {
    Ui(UiEvent),
    Dom(DomEvent),
}

/// Records what the program must hear about while Blitz runs default actions.
#[derive(Default)]
struct Recorder {
    events: Vec<Event>,
    /// A cell's size in CSS pixels, and half a device pixel, for `area`.
    cell: (f64, f64),
    slack: f64,
    /// The modifier keys held, for a click's `mods` (SPEC §9).
    mods: Option<u8>,
    /// The elements Blitz scrolled (the root for the viewport).
    scrolled: Vec<NodeId>,
    form: Option<NodeId>,
    /// The document's base URL, for links' `url`.
    base: Option<url::Url>,
    /// A click on a label: its control, and the click to give it.
    label: Option<(NodeId, BlitzPointerEvent)>,
    /// The controls' revs (Surface::revs), lent while Blitz runs.
    revs: BTreeMap<NodeId, i64>,
    /// Edits to reflect in the editing host's DOM after event dispatch.
    editing_hosts: Vec<(NodeId, String)>,
    /// Radio buttons clicked while checked already: Blitz checks them
    /// again, which changes nothing the program hears of.
    was_checked: Vec<NodeId>,
}

impl EventHandler for &mut Recorder {
    fn handle_event(
        &mut self,
        chain: &[NodeId],
        event: &mut DomEvent,
        doc: &mut dyn Document,
        state: &mut EventState,
    ) {
        let doc = doc.inner();
        if let DomEventData::Click(click) = &event.data
            && let Some(control) = label_click_control(&doc, Some(event.target))
        {
            // The label's control gets the click (Surface::drive), not
            // Blitz's handling of the label.
            state.prevent_default();
            self.label = Some((control, click.clone()));
        }
        let attr = |id: NodeId, name: &str| -> Option<String> {
            doc.get_node(id)?
                .attrs()?
                .iter()
                .find(|a| &*a.name.local == name)
                .map(|a| a.value.clone())
        };
        let tag = |id: NodeId| -> String {
            doc.get_node(id)
                .and_then(|n| n.element_data())
                .map(|e| e.name.local.to_string())
                .unwrap_or_default()
        };
        let wants = |id: NodeId, what: &str| {
            attr(id, "data-on").is_some_and(|v| v.split_whitespace().any(|w| w == what))
        };
        match &event.data {
            DomEventData::Click(_) | DomEventData::KeyDown(_) => {
                for &id in chain {
                    if tag(id) == "form" {
                        self.form = Some(id);
                        break;
                    }
                }
                if !matches!(event.data, DomEventData::Click(_)) {
                    return;
                }
                let radio = |id: NodeId| {
                    tag(id) == "input"
                        && attr(id, "type").is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                };
                let checked = |id: NodeId| {
                    doc.get_node(id)
                        .and_then(|n| n.element_data())
                        .and_then(|e| e.checkbox_input_checked())
                        == Some(true)
                };
                if radio(event.target) && checked(event.target) {
                    self.was_checked.push(event.target);
                }
                for &id in chain {
                    let t = tag(id);
                    let ty = attr(id, "type");
                    let reportable = matches!(t.as_str(), "button" | "a" | "summary")
                        || (t == "input"
                            && matches!(ty.as_deref(), Some("button" | "submit" | "reset")))
                        || wants(id, "click");
                    if !reportable {
                        continue;
                    }
                    let node = doc.get_node(id);
                    if node.is_some_and(|n| n.element_data().is_some_and(|e| e.is_disabled())) {
                        // A disabled control is not activated.
                        break;
                    }
                    // A link reports without an id: its href is the handle
                    // (SPEC §9), and the target is then empty.
                    let href = attr(id, "href");
                    let link = t == "a" && href.is_some();
                    if node.and_then(|n| hyperlink_url(n, &self.base)).is_some() {
                        // A hyperlink is the terminal's, and not reported.
                        break;
                    }
                    let target = attr(id, "id");
                    if target.is_some() || link {
                        let target = target.unwrap_or_default();
                        // Where the element is (SPEC §9: `area`).
                        let area = crate::scroll::area(&doc, id, self.cell, self.slack);
                        let value = attr(id, "value");
                        let url = href
                            .as_deref()
                            .filter(|_| link)
                            .and_then(|h| link_url(&self.base, h));
                        let some = area.is_some()
                            || self.mods.is_some()
                            || href.is_some()
                            || value.is_some();
                        self.events.push(Event {
                            kind: "click",
                            target,
                            detail: some.then_some(Detail::Click {
                                area,
                                mods: self.mods,
                                href,
                                url,
                                value,
                                count: None,
                                step: None,
                            }),
                        });
                    }
                    break;
                }
            }
            DomEventData::Scroll(_) => self.scrolled.push(event.target),
            DomEventData::Input(input) => {
                let id = event.target;
                if self.was_checked.contains(&id) {
                    return;
                }
                // Each change the user makes is one more of the control's
                // rev, a radio button's group's (SPEC §6.4).
                let rev = field::bump(&mut self.revs, &doc, id);
                if doc
                    .get_node(id)
                    .is_some_and(blitz_dom::Node::is_editing_host)
                {
                    self.editing_hosts.push((id, input.value.clone()));
                }
                let Some(target) = attr(id, "id") else { return };
                let ty = attr(id, "type").map(|t| t.to_ascii_lowercase());
                match ty.as_deref() {
                    Some("checkbox") | Some("radio") => {
                        let checked = doc
                            .get_node(id)
                            .and_then(|n| n.element_data())
                            .and_then(|e| e.checkbox_input_checked())
                            .unwrap_or(input.value == "true");
                        self.events.push(Event {
                            kind: "change",
                            target,
                            detail: Some(Detail::Checked {
                                checked,
                                value: Some(attr(id, "value").unwrap_or_else(|| "on".to_string())),
                                rev,
                            }),
                        });
                    }
                    _ if wants(id, "input") => {
                        // With `data-on~=caret`, where the edit left the
                        // selection (SPEC §9).
                        let sel = wants(id, "caret")
                            .then(|| doc.text_input_selection(id))
                            .flatten()
                            .map(|(_, a, f)| (a as i64, f as i64));
                        self.events.push(Event {
                            kind: "input",
                            target,
                            detail: Some(Detail::Value {
                                value: input.value.clone(),
                                rev,
                                sel,
                            }),
                        });
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// A form's fields, each its name and its value, in tree order (SPEC §9):
/// two of one name are two.
fn form_fields(nav: &NavigationOptions) -> Vec<(String, String)> {
    let mut fields = Vec::new();
    let mut add = |k: String, v: String| {
        fields.push((k, v));
    };
    match &nav.document_resource {
        Body::Form(data) => {
            for e in data.iter() {
                add(e.name.clone(), e.value.as_ref().to_string());
            }
        }
        Body::Bytes(b) => {
            for (k, v) in url_pairs(&String::from_utf8_lossy(b)) {
                add(k, v);
            }
        }
        Body::Empty => {
            for (k, v) in url_pairs(nav.url.query().unwrap_or("")) {
                add(k, v);
            }
        }
    }
    fields
}

fn url_pairs(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (url_decode(k), url_decode(v))
        })
        .collect()
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn push_row(rows: &mut [String], doc: &BaseDocument, element: NodeId, text: &str, m: &Metrics) {
    let Some(node) = doc.get_node(element) else {
        return;
    };
    if !paint::intact(doc, element) {
        return;
    }
    let pos = node.absolute_position(0.0, 0.0);
    let row = ((pos.y * m.scale) / m.cell_h as f32).floor().max(0.0) as usize;
    if let Some(r) = rows.get_mut(row) {
        if !r.is_empty() {
            r.push(' ');
        }
        r.push_str(text);
    }
}

/// Whether the root element contains a `position: fixed` box, one that
/// stays put as the viewport scrolls. Layout hoists such a box, however deep
/// in the document, into the root's `hoisted_children` (as it hoists every
/// out-of-flow box into its containing block's), so those are the ones to
/// look at. Not the root's paint children: a fixed box with a `z-index`
/// paints from the root's stacking context instead, or from a nearer one
/// (an ancestor with `opacity`), and Blitz holds it still all the same. A
/// fixed box inside a transformed ancestor is contained there, and scrolls
/// with it.
fn has_fixed_root_children(doc: &BaseDocument) -> bool {
    let Some(root) = doc.try_root_element() else {
        return false;
    };
    let fixed = |ids: &[NodeId]| {
        ids.iter().any(|&id| {
            doc.get_node(id)
                // hotty-blitz does not depend on taffy for its `Position`.
                .is_some_and(|n| format!("{:?}", n.taffy_position()) == "Fixed")
        })
    };
    if fixed(&root.hoisted_children.borrow()) {
        return true;
    }
    match &*root.paint_children.borrow() {
        Some(children) => fixed(children),
        // Not laid out yet: what layout would hoist.
        None => fixed(&root.children),
    }
}

fn viewport(w: u32, h: u32, scale: f32, dark: bool, media: Media) -> Viewport {
    let mut v = Viewport::new(w, h, scale, scheme(dark));
    v.reduced_motion = media.reduced_motion;
    let caps = |d: crate::Device| match d {
        crate::Device::Mouse | crate::Device::Touchpad | crate::Device::Pen => PointerCaps::MOUSE,
        crate::Device::Touch => PointerCaps::TOUCH,
    };
    let p = media.pointers;
    v.primary_pointer = p.primary.map_or(PointerCaps::NONE, caps);
    let fine = p.mouse || p.pen;
    v.any_pointer = PointerCaps {
        coarse: p.touch || v.primary_pointer.coarse,
        fine: fine || v.primary_pointer.fine,
        hover: fine || v.primary_pointer.hover,
    };
    v
}

/// What a surface's media features follow besides its size and scheme
/// (SPEC §8): the user's reduced motion, and the device's pointers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Media {
    pub reduced_motion: bool,
    pub pointers: crate::Pointers,
}

fn scheme(dark: bool) -> ColorScheme {
    if dark {
        ColorScheme::Dark
    } else {
        ColorScheme::Light
    }
}

fn modifiers(m: Mods) -> Modifiers {
    let mut out = Modifiers::empty();
    out.set(Modifiers::SHIFT, m.shift);
    out.set(Modifiers::CONTROL, m.ctrl);
    out.set(Modifiers::ALT, m.alt);
    out.set(Modifiers::META, m.super_);
    out
}

/// vello_cpu renders premultiplied RGBA; kitty and GPU uploads want straight
/// alpha. Most surfaces are opaque, so rows with no translucent pixel are
/// skipped after one pass over their alpha bytes.
fn unpremultiply(buf: &mut [u8]) {
    let (px, _) = buf.as_chunks_mut::<4>();
    for row in px.chunks_mut(256) {
        if row.iter().all(|p| p[3] == 255) {
            continue;
        }
        for p in row {
            let a = p[3] as u32;
            if a != 0 && a != 255 {
                p[0] = ((p[0] as u32 * 255 + a / 2) / a).min(255) as u8;
                p[1] = ((p[1] as u32 * 255 + a / 2) / a).min(255) as u8;
                p[2] = ((p[2] as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Renderers;

    #[test]
    fn filter_hint_reuses_single_threaded_paints_until_a_filter_free_frame() {
        let metrics = crate::Metrics {
            cell_w: 10,
            cell_h: 20,
            scale: 1.0,
        };
        let mut host = crate::Host::new(crate::Config {
            metrics,
            ..Default::default()
        });
        let command = |pairs: &[(&str, &str)], payload: &str| {
            hotty::Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
        };
        host.handle(&command(
            &[("a", "doc"), ("s", "x")],
            "<div id='box' style='width:80px;height:80px;background:red;filter:invert(1)'></div>",
        ));
        host.handle(&command(
            &[("a", "place"), ("s", "x"), ("c", "80"), ("r", "30")],
            "",
        ));
        host.render_dirty(&mut |_, _, _| {});
        assert_eq!(host.surfaces["x"].paint_modes, [false, true]);
        for _ in 0..3 {
            host.repaint();
            host.render_dirty(&mut |_, _, _| {});
            assert_eq!(host.surfaces["x"].paint_modes, [true]);
        }
        host.surfaces
            .get_mut("x")
            .unwrap()
            .apply(
                &[hotty::Op {
                    op: "attr".into(),
                    target: "box".into(),
                    key: "style".into(),
                    value: Some("width:80px;height:80px;background:red".into()),
                }],
                &metrics,
            )
            .unwrap();
        host.repaint();
        host.render_dirty(&mut |_, _, _| {});
        assert_eq!(host.surfaces["x"].paint_modes, [true]);
        host.repaint();
        host.render_dirty(&mut |_, _, _| {});
        assert_eq!(host.surfaces["x"].paint_modes, [false]);
    }

    fn host_at(scale: f32) -> crate::Host {
        crate::Host::new(crate::Config {
            metrics: crate::Metrics {
                cell_w: 10,
                cell_h: 20,
                scale,
            },
            ..Default::default()
        })
    }

    fn command(pairs: &[(&str, &str)], payload: &str) -> hotty::Message {
        hotty::Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
    }

    /// Scrolls two hosts showing `html` by each of `moves` (device
    /// pixels, a wheel's at the middle of the surface): one renders what
    /// changed, which a root's scroll moves rather than paints, and one
    /// paints in full every time. Every frame must be the same. Returns
    /// how many renders moved pixels.
    fn scrolls_as_a_full_paint(scale: f32, scroll: &str, html: &str, moves: &[(f32, f32)]) -> u32 {
        // Large enough that a few strips cost less than one full paint.
        let (c, r) = ("120", "50");
        let (x, y) = (600.0, 500.0);
        let mut moved = host_at(scale);
        let mut full = host_at(scale);
        for h in [&mut moved, &mut full] {
            h.handle(&command(
                &[("a", "doc"), ("s", "x"), ("scroll", scroll)],
                html,
            ));
            h.handle(&command(
                &[("a", "place"), ("s", "x"), ("c", c), ("r", r)],
                "",
            ));
            h.render_dirty(&mut |_, _, _| {});
            h.pointer("x", crate::PointerKind::Move, x, y, crate::Mods::default());
            h.render_dirty(&mut |_, _, _| {});
        }
        for (i, &(dx, dy)) in moves.iter().enumerate() {
            for h in [&mut moved, &mut full] {
                h.wheel("x", x, y, dx, dy, crate::Mods::default());
                hold_root_bar(h);
            }
            let before = moved.surfaces["x"].blits;
            moved.render_dirty(&mut |_, _, _| {});
            let s = &moved.surfaces["x"];
            let area = s.frame.width as u64 * s.frame.height as u64;
            // A move of a few rows paints a few rows, the scrollbar's
            // strip and what the pointer now hovers, not the frame.
            if s.blits > before && (dx.abs() + dy.abs()) * scale < 40.0 {
                assert!(
                    s.painted * 3 < area,
                    "scale {scale}, move {i} ({dx}, {dy}) painted {} of {area} pixels",
                    s.painted
                );
            }
            full.repaint();
            full.render_dirty(&mut |_, _, _| {});
            same_frames(
                &moved,
                &full,
                &format!("scale {scale}, move {i} ({dx}, {dy})"),
            );
        }
        moved.surfaces["x"].blits
    }

    /// Sprites move every frame over a varied page: glowing dots, a
    /// bordered box, text, one blurred by a filter and some inside a
    /// rounded clip. One host paints what changed, drawn from one recording
    /// over the damage culled per rectangle, and one paints in full: every
    /// frame must be the same.
    #[test]
    fn many_moving_sprites_paint_as_a_full_paint() {
        let mut sprites = String::new();
        for i in 0..24 {
            let class = match i % 6 {
                0 => "s b",
                1 => "s t",
                2 => "s f",
                _ => "s",
            };
            let text = if i % 6 == 1 { "label" } else { "" };
            sprites.push_str(&format!("<b id=s{i} class=\"{class}\">{text}</b>"));
        }
        let mut clipped = String::new();
        for i in 0..4 {
            clipped.push_str(&format!("<b id=c{i} class=s></b>"));
        }
        let html = format!(
            "<style>
              body {{ margin: 0; background: #101820; font: 14px monospace; color: #eee; }}
              .s {{ position: absolute; left: 0; top: 0; width: 18px; height: 18px;
                    border-radius: 50%; background: #fc6; box-shadow: 0 0 6px #fc6;
                    transform: var(--t, translate(-50px, -50px)); }}
              .b {{ border: 2px solid #8cf; border-radius: 4px; background: none; box-shadow: none; }}
              .t {{ width: auto; height: auto; border-radius: 0; background: none; box-shadow: none; }}
              .f {{ filter: blur(2px); }}
              .clip {{ position: absolute; left: 300px; top: 40px; width: 200px; height: 120px;
                       overflow: hidden; border-radius: 12px; background: #203040; }}
            </style>
            <div class=clip>inside{clipped}</div>{sprites}"
        );
        for (scale, union) in [(1.0, false), (1.0, true), (1.5, false), (1.5, true)] {
            let mut partial = host_at(scale);
            let mut full = host_at(scale);
            for h in [&mut partial, &mut full] {
                h.handle(&command(&[("a", "doc"), ("s", "x")], &html));
                h.handle(&command(
                    &[("a", "place"), ("s", "x"), ("c", "120"), ("r", "50")],
                    "",
                ));
                h.render_dirty(&mut |_, _, _| {});
            }
            partial.surfaces.get_mut("x").unwrap().union = Some(union);
            for f in 0..8 {
                let mut ops = Vec::new();
                for i in 0..24 {
                    // A third of them move each frame, each on its circle.
                    if (i + f) % 3 != 0 {
                        continue;
                    }
                    let (cx, cy) = (40.0 + (i % 8) as f64 * 140.0, 60.0 + (i / 8) as f64 * 300.0);
                    let a = i as f64 + f as f64 * 0.7;
                    ops.push(serde_json::json!({
                        "op": "var", "t": format!("s{i}"), "k": "t",
                        "v": format!("translate({:.1}px, {:.1}px)", cx + 25.0 * a.cos(), cy + 25.0 * a.sin()),
                    }));
                }
                for i in 0..4 {
                    let a = i as f64 * 1.3 + f as f64 * 0.9;
                    ops.push(serde_json::json!({
                        "op": "var", "t": format!("c{i}"), "k": "t",
                        "v": format!("translate({:.1}px, {:.1}px)", 90.0 + 110.0 * a.cos(), 50.0 + 60.0 * a.sin()),
                    }));
                }
                let body = rmp_serde::to_vec_named(&serde_json::json!({ "ops": ops })).unwrap();
                for h in [&mut partial, &mut full] {
                    h.handle(&hotty::Message::new(
                        [("a", "delta"), ("s", "x")].into_iter().collect(),
                        body.clone(),
                    ));
                }
                let before = partial.surfaces["x"].shared_paints;
                partial.render_dirty(&mut |_, _, _| {});
                let s = &partial.surfaces["x"];
                let area = s.frame.width as u64 * s.frame.height as u64;
                assert!(
                    s.painted * 2 < area,
                    "scale {scale}, union {union}, frame {f} painted {} of {area} pixels",
                    s.painted
                );
                assert_eq!(
                    s.shared_paints,
                    before + 1,
                    "scale {scale}, union {union}, frame {f}: not drawn from one recording"
                );
                full.repaint();
                full.render_dirty(&mut |_, _, _| {});
                same_frames(
                    &partial,
                    &full,
                    &format!("scale {scale}, union {union}, frame {f}"),
                );
            }
        }
    }

    /// Keeps the root's scrollbars shown whatever the clock says: they fade
    /// from half a second after a scroll (`scroll::FADE_DELAY`), at the time
    /// each host paints, and a host painting after another on a loaded
    /// machine would paint them fainter.
    fn hold_root_bar(h: &mut crate::Host) {
        let s = h.surfaces.get_mut("x").unwrap();
        s.root_bar.shown = Some(std::time::Instant::now() + std::time::Duration::from_secs(3600));
    }

    /// Asserts that `partial`'s frame is `full`'s, ±1 per channel on
    /// anti-aliased edges.
    fn same_frames(partial: &crate::Host, full: &crate::Host, what: &str) {
        let (a, b) = (partial.frame("x").unwrap(), full.frame("x").unwrap());
        assert_eq!((a.width, a.height), (b.width, b.height));
        let off: Vec<(u32, u32)> = a
            .rgba
            .chunks(4)
            .zip(b.rgba.chunks(4))
            .enumerate()
            .filter(|(_, (p, q))| p.iter().zip(q.iter()).any(|(a, b)| a.abs_diff(*b) > 1))
            .map(|(k, _)| (k as u32 % a.width, k as u32 / a.width))
            .collect();
        let bounds = off
            .iter()
            .fold(None, |b: Option<(u32, u32, u32, u32)>, &(x, y)| {
                Some(b.map_or((x, y, x, y), |(x0, y0, x1, y1)| {
                    (x0.min(x), y0.min(y), x1.max(x), y1.max(y))
                }))
            });
        assert!(
            off.is_empty(),
            "{what}: {} pixels differ, within {bounds:?} of {}x{}",
            off.len(),
            a.width,
            a.height
        );
    }

    /// Fractional moves both ways, small and large, and one past the
    /// whole surface, which paints in full.
    const MOVES: &[(f32, f32)] = &[
        (0.0, 13.3),
        (0.0, 7.7),
        (0.0, 0.4),
        (0.0, 0.4),
        (0.0, 25.0),
        (0.0, -9.1),
        (0.0, -30.6),
        (0.0, 300.0),
        (0.0, -2.2),
        (0.0, 900.0),
        (0.0, 61.0),
        (0.0, -45.5),
    ];

    fn rows(style: &str, top: &str) -> String {
        let mut html = format!(
            "<style>body{{margin:0;font:14px sans-serif;color:#ddd;background:#111}}\
             .r{{height:31px;border-bottom:1px solid #444;padding:0 8px;display:flex;align-items:center;gap:8px}}\
             .r:nth-child(odd){{background:#1b1b1b}}\
             .b{{border-radius:6px;background:linear-gradient(90deg,#246,#642);padding:2px 6px;box-shadow:0 1px 3px #000}}\
             {style}</style>{top}"
        );
        for i in 0..80 {
            html.push_str(&format!(
                "<div class=r id=r{i}><input type=checkbox><span class=b>TASK-{i}</span>\
                 <svg width=12 height=12><circle cx=6 cy=6 r=5 fill=#8c8 /></svg>\
                 We need to index the neural TCP card number {i}!</div>"
            ));
        }
        html
    }

    #[test]
    fn a_root_scroll_moves_its_pixels_and_they_are_a_full_paints() {
        for scale in [1.0, 1.6, 2.0] {
            let blits = scrolls_as_a_full_paint(scale, "1", &rows("", ""), MOVES);
            assert!(blits >= 9, "scale {scale}: {blits} moves");
        }
    }

    #[test]
    fn hover_and_sticky_boxes_move_with_the_scroll_as_a_full_paint_draws_them() {
        let html = rows(
            ".r:hover{background:#a33} .s{position:sticky;top:0;height:30px;background:#335;z-index:1}",
            "<div class=s>Tasks</div>",
        );
        for scale in [1.0, 1.6] {
            let blits = scrolls_as_a_full_paint(scale, "1", &html, MOVES);
            assert!(blits >= 9, "scale {scale}: {blits} moves");
        }
    }

    #[test]
    fn a_box_fixed_to_the_viewport_paints_the_scroll_in_full() {
        let html = rows(
            ".f{position:fixed;top:4px;right:4px;background:#a60}",
            "<div class=f>fixed</div>",
        );
        assert_eq!(scrolls_as_a_full_paint(1.6, "1", &html, MOVES), 0);
    }

    #[test]
    fn a_box_fixed_to_the_viewport_deep_inside_paints_the_scroll_in_full() {
        let html = rows(
            ".f{position:fixed;bottom:4px;left:40px;background:#a60}",
            "<main><section><div><p class=f>a toast</p></div></section></main>",
        );
        assert_eq!(scrolls_as_a_full_paint(1.6, "1", &html, MOVES), 0);
    }

    /// A bar fixed to the viewport over rows that light up under the
    /// pointer, its buttons lighting up too (a table's bulk actions). The
    /// root's scrollbar is hidden: it fades in time, which two hosts would
    /// paint at different instants.
    fn bar(z: &str, wrap: bool) -> String {
        rows(
            &format!(
                "html{{scrollbar-width:none}}.r:hover{{background:#a33}}\
                 .bar{{position:fixed;left:0;right:0;bottom:24px;margin:0 auto;width:fit-content;\
                 display:flex;align-items:center;gap:8px;{z}background:#222;border:1px solid #555;\
                 border-radius:8px;padding:8px 12px;box-shadow:0 4px 12px #000}}\
                 .bar button{{font:inherit;padding:4px 40px;background:#333;color:#eee;border:0;border-radius:6px}}\
                 .bar button:hover{{background:#c33;color:#fff}}"
            ),
            &format!(
                "{}<div class=bar><span>1 selected</span><button>Status</button>\
                 <button>Delete</button><button>Clear</button></div>{}",
                if wrap { "<div style=opacity:.99>" } else { "" },
                if wrap { "</div>" } else { "" },
            ),
        )
    }

    /// Moves the pointer over each of `points` (fractions of the frame) on
    /// two hosts showing `html`, the root scrolled by `scroll` (device
    /// pixels) first: one renders what changed, one paints in full. Every
    /// frame must be the same.
    fn hovers_as_a_full_paint(scale: f32, html: &str, scroll: f32, points: &[(f32, f32)]) {
        let (c, r) = ("120", "50");
        let mut partial = host_at(scale);
        let mut full = host_at(scale);
        for h in [&mut partial, &mut full] {
            h.handle(&command(&[("a", "doc"), ("s", "x"), ("scroll", "1")], html));
            h.handle(&command(
                &[("a", "place"), ("s", "x"), ("c", c), ("r", r)],
                "",
            ));
            h.render_dirty(&mut |_, _, _| {});
            if scroll != 0.0 {
                h.wheel("x", 600.0, 500.0, 0.0, scroll, crate::Mods::default());
                h.render_dirty(&mut |_, _, _| {});
            }
        }
        let (w, hh) = {
            let f = partial.frame("x").unwrap();
            (f.width as f32, f.height as f32)
        };
        for (i, &(fx, fy)) in points.iter().enumerate() {
            for h in [&mut partial, &mut full] {
                h.pointer(
                    "x",
                    crate::PointerKind::Move,
                    fx * w,
                    fy * hh,
                    crate::Mods::default(),
                );
            }
            partial.render_dirty(&mut |_, _, _| {});
            full.repaint();
            full.render_dirty(&mut |_, _, _| {});
            same_frames(
                &partial,
                &full,
                &format!("scale {scale}, scroll {scroll}, point {i} ({fx}, {fy})"),
            );
        }
    }

    /// Over the rows, then along the bar from one end to the other.
    fn bar_points(scale: f32) -> Vec<(f32, f32)> {
        // The bar's middle: 24px up, half its ~44px height.
        let y = 1.0 - (24.0 + 20.0) * scale / 1000.0;
        let mut p = vec![(0.5, 0.2), (0.5, 0.25), (0.3, 0.5), (0.5, 0.9), (0.5, 0.95)];
        p.extend((2..=18).map(|i| (i as f32 / 20.0, y)));
        p.extend([(0.5, 0.3), (0.5, y)]);
        p
    }

    /// A fixed box with a `z-index` paints from a stacking context, not
    /// from the root's paint children, under an ancestor with `opacity`
    /// from that ancestor's: it stays put all the same.
    #[test]
    fn a_fixed_bar_stays_over_rows_hovered_under_it() {
        for (z, wrap) in [("", false), ("z-index:50;", false), ("z-index:50;", true)] {
            for scale in [1.0, 1.6] {
                for scroll in [0.0, 37.0] {
                    hovers_as_a_full_paint(scale, &bar(z, wrap), scroll, &bar_points(scale));
                }
            }
        }
    }

    #[test]
    fn a_fixed_bar_with_a_z_index_paints_the_scroll_in_full() {
        for wrap in [false, true] {
            assert_eq!(
                scrolls_as_a_full_paint(1.6, "1", &bar("z-index:50;", wrap), MOVES),
                0
            );
        }
    }

    #[test]
    fn a_sideways_root_scroll_moves_its_pixels_too() {
        let html = rows(".r{width:1400px}", "");
        let moves: Vec<(f32, f32)> = MOVES.iter().map(|&(_, d)| (d / 2.0, d)).collect();
        let blits = scrolls_as_a_full_paint(1.6, "3", &html, &moves);
        assert!(blits >= 9, "{blits} moves");
    }

    /// `Renderers::get` on bucket sizes alone: whether each was kept.
    fn run(seq: &[(u32, u32)]) -> (Vec<(u32, u32)>, Vec<bool>) {
        let mut kept: Vec<(u32, u32)> = Vec::new();
        let mut hits = Vec::new();
        for &b in seq {
            match kept.iter().position(|k| *k == b) {
                Some(i) => {
                    kept.remove(i);
                    hits.push(true);
                }
                None => {
                    if let Some(i) = Renderers::evicted(&kept, b) {
                        kept.remove(i);
                    }
                    hits.push(false);
                }
            }
            kept.push(b);
            assert!(kept.len() <= Renderers::KEPT);
            assert!(kept.iter().filter(|k| Renderers::large(**k)).count() <= Renderers::LARGE_KEPT);
        }
        (kept, hits)
    }

    #[test]
    fn the_palette_s_contexts_outlast_the_chrome_between_openings() {
        // plx's E7 in hottyterm (gov R-22's rig): between two openings of
        // the palette (960x704) and its box (960x768), the chrome paints a
        // pane ring's strips in six sizes and an overlay (1152x512).
        let strips = [(1216, 64), (64, 1408), (64, 64), (1152, 64)];
        let edges = [(64, 64), (2304, 64), (2432, 64)];
        let mut cycle = vec![(1152, 512)];
        for _ in 0..3 {
            cycle.extend(strips);
            cycle.extend(strips);
            cycle.extend([(1152, 512), (1152, 512)]);
        }
        cycle.extend(edges);
        cycle.extend([(960, 704), (960, 704), (960, 768), (1152, 512)]);
        let seq: Vec<(u32, u32)> = cycle
            .iter()
            .copied()
            .cycle()
            .take(cycle.len() * 4)
            .collect();
        let (_, hits) = run(&seq);
        // After the first cycle, every paint finds its context.
        for (i, (b, hit)) in seq.iter().zip(&hits).enumerate().skip(cycle.len()) {
            assert!(hit, "paint {i} of {b:?} made a context");
        }
    }

    #[test]
    fn small_paints_in_many_sizes_leave_the_large_contexts_alone() {
        let large = [(960, 704), (960, 768), (1152, 512)];
        let mut seq = large.to_vec();
        seq.extend((1..=20).map(|i| (64 * i, 64)));
        seq.extend(large);
        let (_, hits) = run(&seq);
        assert!(hits[hits.len() - 3..].iter().all(|h| *h));
    }

    #[test]
    fn a_large_paint_takes_a_large_context_s_place_past_four() {
        let large = [
            (1024, 1024),
            (2048, 512),
            (960, 704),
            (960, 768),
            (1152, 512),
        ];
        let (kept, _) = run(&[(64, 64), large[0], large[1], large[2], large[3], large[4]]);
        // The least recently used large one went; the small one stayed.
        assert_eq!(kept, vec![(64, 64), large[1], large[2], large[3], large[4]]);
        // Small paints alone keep the ten most recent.
        let small: Vec<(u32, u32)> = (1..=12).map(|i| (64 * i, 64)).collect();
        let (kept, _) = run(&small);
        assert_eq!(kept, small[2..].to_vec());
    }

    #[test]
    fn sprite_deltas_rebuild_only_dependent_svgs() {
        use blitz_dom::node::ImageData;
        use std::sync::Arc;

        fn svg(host: &crate::Host, id: &str) -> ImageData {
            let doc = &host.surfaces.get("x").unwrap().doc;
            let id = doc.get_element_by_id(id).unwrap();
            doc.get_node(id)
                .unwrap()
                .element_data()
                .unwrap()
                .image_data()
                .unwrap()
                .clone()
        }
        fn rebuilt(before: &ImageData, after: &ImageData) -> bool {
            match (before, after) {
                (ImageData::Svg(a), ImageData::Svg(b)) => !Arc::ptr_eq(&a.tree, &b.tree),
                _ => panic!("expected SVG images"),
            }
        }
        fn command(pairs: &[(&str, &str)], payload: &str) -> hotty::Message {
            hotty::Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
        }
        let config = crate::Config::default();
        let metrics = config.metrics;
        let mut host = crate::Host::new(config);
        let html = "<style>body{margin:0}</style><svg style='display:none'><symbol id='a'><rect id='a-shape' width='20' height='20' fill='red'/></symbol><symbol id='b'><rect id='b-shape' width='20' height='20' fill='red'/></symbol></svg><svg id='first' width='20' height='20'><use href='#a'/></svg><svg id='second' width='20' height='20'><use href='#b'/></svg><p id='unrelated'>old</p>";
        host.handle(&command(&[("a", "doc"), ("s", "x")], html));
        host.handle(&command(
            &[("a", "place"), ("s", "x"), ("c", "40"), ("r", "10")],
            "",
        ));
        host.render_dirty(&mut |_, _, _| {});
        let before = [svg(&host, "first"), svg(&host, "second")];

        let change = |host: &mut crate::Host, op: &str, target: &str, key: &str, value: &str| {
            host.surfaces
                .get_mut("x")
                .unwrap()
                .apply(
                    &[hotty::Op {
                        op: op.into(),
                        target: target.into(),
                        key: key.into(),
                        value: Some(value.into()),
                    }],
                    &metrics,
                )
                .unwrap();
            host.render_dirty(&mut |_, _, _| {});
        };
        change(&mut host, "text", "unrelated", "", "new");
        let after_unrelated = [svg(&host, "first"), svg(&host, "second")];
        assert_eq!(
            before
                .iter()
                .zip(&after_unrelated)
                .filter(|(a, b)| rebuilt(a, b))
                .count(),
            0
        );

        change(&mut host, "attr", "a-shape", "fill", "blue");
        let after_sprite = [svg(&host, "first"), svg(&host, "second")];
        assert_eq!(
            after_unrelated
                .iter()
                .zip(&after_sprite)
                .filter(|(a, b)| rebuilt(a, b))
                .count(),
            1
        );
        assert!(rebuilt(&after_unrelated[0], &after_sprite[0]));
        assert!(!rebuilt(&after_unrelated[1], &after_sprite[1]));

        change(&mut host, "attr", "a", "id", "renamed");
        let after_rename = [svg(&host, "first"), svg(&host, "second")];
        assert_eq!(
            after_sprite
                .iter()
                .zip(&after_rename)
                .filter(|(a, b)| rebuilt(a, b))
                .count(),
            1
        );
        change(&mut host, "attr", "renamed", "id", "a");
        let after_restore = [svg(&host, "first"), svg(&host, "second")];
        assert_eq!(
            after_rename
                .iter()
                .zip(&after_restore)
                .filter(|(a, b)| rebuilt(a, b))
                .count(),
            1
        );
        assert!(rebuilt(&after_rename[0], &after_restore[0]));
    }
}

/// Whether a frame was played from the loops kept, or why not (the trace's
/// `blitz.deliver` `loop`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Why {
    /// From memory: nothing resolved or painted.
    Played = 0,
    /// Something besides a CSS animation asked for the frame: a command, input, an image.
    Changed = 1,
    /// The whole frame is delivered again.
    Redeliver = 2,
    /// Its size, scale, colour scheme or reduced motion changed.
    Viewport = 3,
    /// Damage is pending.
    Damage = 4,
    /// Watching a period before it can play.
    Watching = 5,
    /// Backing off after a stop (`blitz.loops.stop`).
    Waiting = 6,
    /// Handed to the embedder, which plays it (`Host::set_hand_over`).
    Handed = 7,
}

/// What a rectangle drawn from a shared recording costs besides its
/// pixels, in pixels of a whole paint: its renderer reset and dispatched,
/// the recording culled again, the tile copied out.
pub(crate) const SHARED_RECT_PX: u64 = 4096;

/// How many tiles a pipe keeps for the next frame, with their buffers.
const SPARE_TILES: usize = 64;

/// From how many rectangles a frame's damage is recorded once, over their
/// bounds, and each drawn from that recording, culled: below it, each is
/// walked on its own, which costs less than recording what lies between.
const SHARED_FROM: usize = 3;

/// Whether a frame's rectangles drawn from one recording are drawn in one
/// render of their bounds rather than one each: once they cover a sixth of
/// the surface. Each rectangle's render has one thread, where a render
/// that large has vello_cpu's workers; on the sprites example (2560x1428)
/// the one render was slower up to ~500k pixels painted and faster from
/// ~800k.
fn union_pays(rects: &[Rect], w: u32, h: u32) -> bool {
    let px: u64 = rects.iter().map(|r| r.w as u64 * r.h as u64).sum();
    px * UNION_FROM >= w as u64 * h as u64
}

/// See `union_pays`.
const UNION_FROM: u64 = 6;

/// The smallest rectangle holding all of `rects`.
pub(crate) fn bounds_of(rects: &[Rect]) -> Rect {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for r in rects {
        x0 = x0.min(r.x);
        y0 = y0.min(r.y);
        x1 = x1.max(r.x + r.w);
        y1 = y1.max(r.y + r.h);
    }
    if x0 > x1 {
        return Rect {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        };
    }
    Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}

/// Traces the painting of `r`, from `p0`, its scene built by `scened`.
fn trace_paint(r: Rect, p0: u64, scened: u64) {
    if trace::on() {
        // The closure builds the scene; vello_cpu's workers raster it
        // after (gov R-22).
        let px = trace::Arg::U(r.w as u64 * r.h as u64);
        trace::span_to("blitz.scene", p0, scened, &[]);
        trace::span("blitz.raster", scened, &[("px", px)]);
    }
}

/// Draws rectangle `r` of the document into `scene`, whose origin is the
/// rectangle's corner and whose size is `size`, with the root's scrollbars
/// (Blitz draws elements'): whether it holds a filter.
#[allow(clippy::too_many_arguments)]
fn draw_rect<S: PaintScene>(
    doc: &mut BaseDocument,
    bars: &paint::RootBars,
    scene: &mut S,
    ink: &mut paint::Ink,
    r: Rect,
    size: (u32, u32),
    scale: f64,
    (w, h): (u32, u32),
) -> bool {
    let mut inked = paint::Inked::new(scene, ink);
    if has_fixed_root_children(doc) {
        // Blitz cancels viewport scroll for fixed boxes, so the scroll
        // window below would misplace them: translate instead (slower:
        // Blitz then walks everything on screen, and Window drops what
        // falls outside).
        let mut window = paint::Window::new(&mut inked, r.x, r.y, size.0, size.1);
        paint_scene(&mut window, doc, scale, w, h, 0, 0);
        bars.paint(&mut window, kurbo::Affine::IDENTITY);
    } else {
        // Paint the rectangle as a viewport scrolled on to its corner: the
        // painter then culls against exactly this rectangle, so the cost is
        // what lies inside it. The scroll is put back before anything else
        // reads it.
        let saved = doc.viewport_scroll();
        doc.set_viewport_scroll(blitz_dom::Point {
            x: saved.x + r.x as f64 / scale,
            y: saved.y + r.y as f64 / scale,
        });
        paint_scene(&mut inked, doc, scale, size.0, size.1, 0, 0);
        let shift = kurbo::Affine::translate((-(r.x as f64), -(r.y as f64)));
        bars.paint(&mut inked, shift);
        doc.set_viewport_scroll(saved);
    }
    inked.filtered
}

/// Damage of two frames delivered as one.
fn merge(a: Option<Damage>, b: Option<Damage>) -> Option<Damage> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(Damage::Rects(mut x)), Some(Damage::Rects(y))) => {
            x.extend(y);
            Some(Damage::Rects(x))
        }
        _ => Some(Damage::Full),
    }
}
