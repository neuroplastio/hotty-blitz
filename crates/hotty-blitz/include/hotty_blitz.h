/* hotty-blitz C ABI (PoC-2). See crates/hotty-blitz/src/ffi.rs for the contract.
 * One host per terminal, used from one thread at a time.
 *
 * No call unwinds into the caller. A panic costs the surface whose document
 * the host was working in (all of them when it was in none): it is deleted,
 * and its remove comes with the next hotty_host_events, which
 * hotty_host_has_dirty asks for. The host carries on; only a panic while
 * recovering stops it for good, and every call then does nothing. */
#ifndef HOTTY_BLITZ_H
#define HOTTY_BLITZ_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef struct hotty_host hotty_host;

typedef struct {
  uint32_t cell_w, cell_h; /* device pixels */
  float scale;             /* device pixels per CSS pixel */
  uint32_t fg, bg;         /* 0xRRGGBB */
  uint32_t palette[16];
  bool dark;
  const char *font_family; /* UTF-8, may be NULL */
  float font_size;         /* the terminal's, in CSS pixels; 0: from cell_h */
} hotty_config;

typedef struct {
  void *ctx;
  void (*reply)(void *ctx, const uint8_t *data, size_t len);
  /* The surface is cols x rows cells; the placement shows the window
   * x, y, w x h of it, over w x h cells at the cursor, above or below
   * overlapping placements by z (SPEC 5.2: greater above; among equals, the
   * one whose surface was created later, a greater `created`, above). A
   * backdrop (hotty 0.6, V6-06), which only a terminal that called
   * hotty_host_set_backdrops is given, is drawn under the cells instead:
   * below every other placement, among backdrops by z and created, a cell
   * with the default background transparent over it. It takes no pointer:
   * leave it out of the hit test. */
  void (*place)(void *ctx, const char *surface, uint16_t cols, uint16_t rows,
                uint16_t x, uint16_t y, uint16_t w, uint16_t h, int32_t z, uint32_t created,
                bool move_cursor, bool backdrop);
  void (*remove)(void *ctx, const char *surface); /* the surface is gone */
  /* The surface is hidden (SPEC 5.4): remove its placement, and keep what
   * shows it again cheaply. Its document stays. */
  void (*hide)(void *ctx, const char *surface);
  /* Put the UTF-8 text on the clipboard: a text field's cut (SPEC 10.2). */
  void (*clipboard)(void *ctx, const uint8_t *text, size_t len);
  /* A text field's paste (SPEC 10.2): read the clipboard and give its text
   * to hotty_host_paste. NULL: the terminal does not read it, and the key
   * reaches the program. */
  void (*paste)(void *ctx);
  /* a=edit (SPEC 10.6): the edit commands the program takes on the screen
   * it is on, in place of the last ones, comma-separated (empty: none).
   * Keep them per screen; a key of one goes to the program as
   * hotty_host_command. */
  void (*edit)(void *ctx, const uint8_t *names, size_t len);
  /* Show the level of the program's menu that its keys reach, the surface
   * `surface`, cols x rows cells, at the bottom right of the screen, above
   * everything (SPEC 10.7). Its pixels come from hotty_host_render; remove
   * hides it. */
  void (*menu)(void *ctx, const char *surface, uint16_t cols, uint16_t rows);
  /* The cells surface `surface` was placed at the cursor (SPEC 5.6), given
   * only to a terminal that called hotty_host_set_native_cells. It has no
   * pixels: make no image of it. With move_cursor, move the cursor as place
   * does for `rows` rows. */
  void (*cells)(void *ctx, const char *surface, uint16_t cols, uint16_t rows, bool move_cursor);
} hotty_effects;

typedef struct { uint32_t x, y, w, h; } hotty_rect;

/* rgba: the whole frame, premultiplied RGBA8, `stride` bytes per row, valid
 * only during the call. Only `rects` changed; `full` when all of it did. */
typedef void (*hotty_frame_fn)(void *ctx, const char *surface, uint32_t w, uint32_t h,
                                const uint8_t *rgba, size_t stride, const hotty_rect *rects,
                                size_t nrects, bool full);

hotty_host *hotty_host_new(const hotty_config *cfg);
void hotty_host_free(hotty_host *h);
/* New cell size, theme or font. A new font changes a cell in CSS pixels
 * (SPEC 5.3), as can a zoom or another display by rounding the cell's device
 * pixels, and a program that asked for the capabilities hears it, as it hears
 * a new theme, as a caps event (SPEC 4, 9) through the next
 * hotty_host_events. A zoom that keeps the cell's CSS size tells it nothing. */
void hotty_host_configure(hotty_host *h, const hotty_config *cfg);
/* A drag target at the centre of a cell of this surface (SPEC 9.7), from
 * its own document even beneath other surfaces or the cells. No input state
 * changes and no events. t is empty for no target; tx and ty are -1 when
 * absent. t is borrowed until the next hit call or host destruction.
 * False for a missing/detached surface, null output, or unavailable host;
 * out is then unchanged. Hidden/unplaced surfaces succeed with no target.
 * Wire a=hit also goes through hotty_host_osc, preserving n and q. */
typedef struct { const char *t; int64_t tx, ty; } hotty_hit;
bool hotty_host_hit(hotty_host *h, const char *surface, int64_t c, int64_t r, hotty_hit *out);
/* One OSC 7279 body (after "7279;"); chunks join across calls. Commands an
 * inlet held are handled first; a null body handles only those. */
void hotty_host_osc(hotty_host *h, const uint8_t *body, size_t len, const hotty_effects *fx);
/* The host's inlet, for a stream thread to use while another thread has the
 * host (a paint): it outlives the host harmlessly; free it once. */
typedef struct hotty_inlet hotty_inlet;
hotty_inlet *hotty_host_inlet(const hotty_host *h);
void hotty_inlet_free(hotty_inlet *i);
/* One OSC 7279 body without the host: true if the host need not see it now
 * (a chunk, a malformed command, an a=ready that only answers, or a
 * delta: queued for a surface rendering away, else held for the next
 * hotty_host_osc or render, as hotty_host_has_dirty reports). False if a
 * command waits for the host: call hotty_host_osc(h, NULL, 0, fx) before
 * any other call on it. Every command's ack is heard here (SPEC 9.10). */
bool hotty_inlet_osc(const hotty_inlet *i, const uint8_t *body, size_t len);
/* What the program's answers (ack, SPEC 9.10) released of what paced
 * surfaces and the terminal's stream held, sent through fx's reply without
 * the host: call it after hotty_inlet_osc, so that a paint under way holds
 * no event back. */
void hotty_inlet_replies(const hotty_inlet *i, const hotty_effects *fx);
/* Whether a synchronized update (DEC mode 2026) is open: as the stream
 * reads its begin and its end, and before a command if it wasn't said yet.
 * At an end: the update's number, from 1; otherwise 0. */
uint64_t hotty_inlet_set_updating(const hotty_inlet *i, bool open);
/* The oldest update with a number above `after` that ended and isn't all
 * drawn: its number, and in *waited_us how long ago it ended; 0 when none
 * is left. Only an update that changed a layout counts (a surface placed
 * anew, moved, resized, hidden or deleted); one of content alone is never
 * owed. It is drawn when each placed surface on the screen that a
 * command inside it named has given a frame of its state at the update's
 * end. Until then the terminal holds its picture, and shows no state from
 * inside the update (SPEC 6.3). When it stops waiting, it passes the number
 * of the last update that ended as `after` from then on. */
uint64_t hotty_host_update_owed(hotty_host *h, uint64_t after, uint64_t *waited_us);
bool hotty_host_has_dirty(const hotty_host *h);
/* Milliseconds until an animated image (GIF, APNG, WebP) on a placed surface
 * shows its next frame, scrollbars that fade are drawn again, a CSS animation
 * or transition on one is mid-flight (at the display's rate,
 * hotty_host_set_refresh_rate), a scroll that held a view back comes
 * to rest (SPEC 9.5), a coast, an ease or a held pointer's aim goes on or
 * the wheel comes to rest (SPEC 9.11), a move waits for the next frame (SPEC 9.4), or what a
 * paced surface holds may go (SPEC 9.10): render then, and take the
 * events (hotty_host_has_dirty is true by that time). 0 when one is due now, -1 when nothing plays or
 * nothing that plays is in a placement's window, no scrollbar fades and no
 * view waits. Ask again after every call that renders, handles commands or
 * hands the host input, and keep one timer. */
int64_t hotty_host_next_frame(hotty_host *h);
/* The next render delivers the surface's whole frame, for an adapter that
 * must show it anew and no longer has its pixels. Loops it played on the
 * surface (hotty_host_set_loops) end with that, without a call. */
void hotty_host_redeliver(hotty_host *h, const char *surface);
void hotty_host_render(hotty_host *h, void *ctx, hotty_frame_fn cb);

/* A surface's infinite CSS animations, handed to a terminal that plays
 * them itself (hottyterm's docs/compositor.md, stage 2a): one region of
 * the surface's frame that repeats every `period` seconds, seen through
 * whole and checked against full paints. When the call is made it is
 * `now` seconds into its period.
 *
 * A flipbook (!fade): key k shows images[index[k]] from at[k] seconds into
 * the period until at[k + 1], the last key until the period ends; at[0] is
 * 0 and the keys ascend. Each image is rect.w x rect.h premultiplied
 * RGBA8, rect.w * 4 bytes a row: what the frame holds there at that
 * phase, in place of the frame's pixels (not drawn over them).
 *
 * A fade: images[1] over images[0] at opacity weight[k] at at[k], linearly
 * between keys; at[0] is 0 and at[nkeys - 1] is the period, with at[0]'s
 * weight. images[1] is opaque on every pixel, so over images[0] at
 * opacity u it is (1 - u) of images[0] and u of images[1], as hotty-blitz
 * draws it. index is NULL.
 *
 * Every pointer is valid only during the call: copy what is kept. */
typedef struct {
  hotty_rect rect; /* in the surface's frame, device pixels */
  double period;   /* seconds */
  double now;      /* seconds into the period when the call is made */
  bool fade;
  size_t nimages;
  const uint8_t *const *images;
  size_t nkeys;
  const double *at;      /* seconds into the period of each key */
  const uint32_t *index; /* flipbook: the image key k shows */
  const float *weight;   /* fade: images[1]'s opacity at key k */
} hotty_loop;

/* Called during hotty_host_render, with its ctx, after the surface's frame
 * (when one is delivered). n > 0: an offer. Taken (true), the surface's
 * frame stays what the last hotty_frame_fn delivered for it, and the
 * terminal plays `loops` in it, each in place of the frame's pixels in its
 * rect, until the next call for the surface; while it does, nothing plays
 * on the surface in hotty-blitz, and hotty_host_next_frame asks for no
 * frames for it. Not taken (false: the terminal cannot play loops on that
 * surface, as a kitty image), hotty-blitz goes on drawing them, and offers
 * them again once something else changes or the whole frame is delivered
 * again (hotty_host_redeliver). n == 0: the terminal takes them off (the
 * result is ignored); the surface's next frame follows in the same
 * hotty_host_render, and the terminal shows the two together (one
 * transaction), so no frame shows the loops stopped over stale pixels.
 * Without a call, a surface loses its loops with its placement (removed,
 * hidden, unplaced), and with hotty_host_redeliver, whose whole frame
 * follows. */
typedef bool (*hotty_loops_fn)(void *ctx, const char *surface, const hotty_loop *loops, size_t n);
/* The terminal plays loops itself: hotty_host_render offers a surface's
 * through `fn` once they are seen whole, and draws no frames of those it
 * takes.
 * NULL, as a new host starts: hotty-blitz draws them. Turned off while loops
 * are handed over, the old fn hears n == 0 for each such surface at the
 * next hotty_host_render. */
void hotty_host_set_loops(hotty_host *h, hotty_loops_fn fn);

/* Native cells in a motion stage (SPEC 5.6), for a terminal that can draw
 * some of its own cells again elsewhere. Optional: a host that never calls
 * hotty_host_set_native_cells says nothing of `cells` to programs, and
 * motion and every placement work without it.
 *
 * A stage's frame then has a hole for the cells, transparent. The callback
 * runs during hotty_host_render, with its ctx, just before the
 * hotty_frame_fn of the frame with the hole: present the two together. A
 * frame with no call before it has no hole. Both boxes are x, y, width and
 * height in device pixels from the stage's top left.
 *
 * live: the hole is over the cells themselves, so they show through it.
 * Not live: the stage covers them, and the hole, anywhere and of any size,
 * shows `source` as it was in the last live frame, however the cells have
 * changed since. Draw that copy under the stage's frame, scaled to dest. */
typedef struct {
  uint32_t source[4];
  float dest[4];
  bool live;
} hotty_cell_pose;
typedef void (*hotty_cells_fn)(void *ctx, const hotty_cell_pose *pose);
/* Before the program's first query, or with NULL to stop. */
void hotty_host_set_native_cells(hotty_host *h, hotty_cells_fn fn);
/* The cursor's column and row on the screen, from 0, before each
 * hotty_host_osc: where a stage or cells are placed (SPEC 5.6).
 * hotty_host_set_screen says which screen it is. */
void hotty_host_set_cursor(hotty_host *h, uint16_t col, uint16_t row);

/* For a terminal that draws several parts of its cells in a stage at once
 * (`parts`). cols and rows are the screen's, 0 where it draws no parts. */
void hotty_host_set_parts(hotty_host *h, uint16_t cols, uint16_t rows);
/* Whether a synchronized update is open: before each hotty_host_render. */
void hotty_host_set_updating(hotty_host *h, bool open);
/* Whether the terminal says what is on the screen with the two below: a
 * move then begins with its first scene shown, and a view shows live cells
 * once those that the program wrote for it are drawn. */
void hotty_host_set_tells_shown(hotty_host *h, bool on);
/* This scene of views of the surface, or a later one, is on the screen. */
void hotty_host_scene_shown(hotty_host *h, const char *surface, uint64_t generation, uint64_t sequence);
/* Whether the terminal says WHEN a scene is on the screen, with the call
 * below, and not only that it is (hotty_host_set_tells_shown stays on with
 * it). A move then stands in its first pose until that call comes, so that
 * no pose runs ahead of a frame that is not out. Off, as it is at first, a
 * move goes on for two frames and then waits for hotty_host_scene_shown. */
void hotty_host_set_tells_shown_time(hotty_host *h, bool on);
/* hotty_host_scene_shown with the time, and in its place: this scene of the
 * surface, or a later one, is on the screen `us` microseconds from now, or
 * was that long ago: `us` is signed because the time may lie in the past
 * (negative), where a terminal learns it only after the frame is presented.
 * A move begins when its first scene is on the screen (SPEC 9.14): that
 * scene's pose then counts as the pose of that time, the move's start moves
 * by what lies between it and the time the pose was made for, either way,
 * and the frame after it shows the pose one frame of the display on, however
 * long the first took to the screen. The length stays whole and `landed`
 * moves along. A plan's first scene in the middle of a move is one too.
 * Call it as soon as a time is known: at the swap that carries the scene,
 * with the display's predicted presentation time, before the next
 * hotty_host_frame_shown_in. It may come again for the same scene with a
 * better time, what the display did after what was predicted: the last
 * call counts, and the move's start and the time of the last pose made
 * move by the difference, so that a prediction a frame off costs neither a
 * pose that stands nor one that jumps. For a scene that is no move's first
 * it says nothing, and may be made all the same. */
void hotty_host_scene_shown_in(hotty_host *h, const char *surface, uint64_t generation, uint64_t sequence, int64_t us);
/* For a terminal that draws by its display's clock. A frame of the display
 * begins, and what the next hotty_host_render makes is shown `us`
 * microseconds from now (GTK: the frame clock's predicted presentation time
 * less the time now; 0: it is shown now). Call it with the host in hand,
 * right before that hotty_host_render. A stage that a clock moves (below)
 * is then due at once, and its pose in that render is the one of that time:
 * one pose for each frame that is shown. Naming a frame again, within a
 * millisecond, asks for nothing; a time before the last pose is taken as
 * that pose's; and a time that no hotty_host_render used counts for
 * nothing once it is an interval past. Returns whether a stage moves: call it at every
 * frame of the display while it does. hotty_host_next_frame stays safe to
 * arm a timer from at all times: after a pose of a named time it asks for
 * the stage no sooner than 4 intervals and 50 ms on, so the timer does not
 * fire while the calls come, and when they stop (a window that is not
 * drawn) the move goes on by the grid and lands. The last pose of a move
 * is made ahead of its time like any other, and the program hears that the
 * move is over (`landed`) when that time has come: hotty_host_next_frame
 * asks for that moment, and the render then makes no picture.
 * A terminal that never calls it gets a stage's poses on a grid of the
 * display's frames (hotty_host_set_refresh_rate): each is due half an
 * interval before its time, a call up to an interval late still makes that
 * pose and moves no other, and one later than that skips to its time.
 * While no stage moves the call names no frame, and `us` is then how long a
 * pose that no call names waits for its frame (0 before any such call):
 * poses that no call named, a move's first and a new plan's in the middle
 * of a move, are of the time now and that `us`. A call while a stage moves
 * leaves it alone. */
bool hotty_host_frame_shown_in(hotty_host *h, uint64_t us);
/* Whether a clock moves a stage that is placed and seen: a plan's move that
 * has begun, a scrub's with a time, a release that settles, or the camera's
 * coast. Not a move that still waits for its cells to be shown. */
bool hotty_host_stage_moves(const hotty_host *h);
/* Read with the cells that the terminal is about to draw, and said back
 * before each hotty_host_render, once they are on the screen. Read again
 * after each hotty_host_render: a surface that the program changed with
 * those cells may have come with it. */
uint64_t hotty_host_cells_mark(hotty_host *h);
void hotty_host_cells_shown(hotty_host *h, uint64_t mark);

/* Optional feedback layers within one placed surface. A host that never
 * registers this capability continues to receive ordinary flat frames.
 * Register once for the lifetime of the presenter, or unregister with NULL.
 * Versions 1 through 5 are supported. An unsupported version returns false
 * and leaves the presenter unchanged. */
#define HOTTY_FEEDBACK_VERSION 5u
#define HOTTY_FEEDBACK_PROMOTE 1u
#define HOTTY_FEEDBACK_POSE 2u
#define HOTTY_FEEDBACK_TILES 3u
#define HOTTY_FEEDBACK_PATCH_RUNS 4u
#define HOTTY_FEEDBACK_VIEWS 5u
typedef struct {
  uint32_t width, height;
  const uint8_t *rgba; /* premultiplied RGBA8, tightly packed */
} hotty_feedback_pixels;
typedef struct {
  const hotty_rect *damage;
  size_t nrects;
} hotty_feedback_damage;
typedef struct { float x, y; } hotty_feedback_pane;
typedef struct {
  uint64_t key, revision;
  hotty_feedback_pixels pixels;
  float dest[4]; /* left, top, width, height in device pixels */
  hotty_rect clip;
  float alpha;
  uint32_t cells[4]; /* source in terminal pixels for the snapshot */
} hotty_feedback_view;
typedef struct {
  size_t size;
  uint64_t generation, sequence;
  uint32_t kind;
  hotty_rect clip; /* fixed clip in surface device pixels */
  int32_t origin_x, origin_y; /* moving texture's top left at promotion */
  int32_t dx, dy; /* absolute translation from the raster-time position */
  hotty_feedback_pixels runs[3]; /* below, moving, above */
  const hotty_rect *damage;
  size_t nrects;
  /* Available with registration version 2. */
  uint32_t changed_runs; /* bit by run index, for PATCH_RUNS */
  hotty_feedback_damage run_damage[3];
  /* Version 3. Zero for the ordinary single mover. With two panes,
   * PROMOTE supplies a fixed background and two full-size images in
   * paint order. PROMOTE and POSE position runs 1 and 2 independently
   * in fractional device pixels, clipped to the surface. No patches. */
  uint32_t pane_count;
  hotty_feedback_pane panes[2];
  /* Version 4, VIEWS only. Draw ground then views in order. Within
   * a generation, equal (key, revision) names the same immutable
   * source image. Its borrowed bytes need only be read on a cache
   * miss. Key zero draws the frozen terminal region instead. */
  const hotty_feedback_view *views;
  size_t nviews;
  uint8_t ground[4];
  /* Version 5, VIEWS only. Not 0: the group belongs to the cells of this
   * mark (hotty_host_cells_mark). Take it, but keep showing what was
   * there until the terminal's frame with those cells or later ones is
   * shown, and change both in that frame. A newer group replaces one
   * that still waits. */
  uint64_t needs;
} hotty_feedback_update;
/* Called during render with its ctx. All pointers are borrowed for this
 * call only. PROMOTE installs a new generation and all its nonempty runs.
 * POSE references the accepted generation and carries no pixels. TILES
 * updates only the damage in runs[1], in that texture's coordinates,
 * at the given pose. PATCH_RUNS applies all marked runs at that same pose.
 * Each marked run supplies its full backing and a damage list in its
 * own texture coordinates. An empty list means the entire run, and zero
 * dimensions with a NULL pointer remove it. Take each update atomically.
 * Returning false declines the update and requests a complete flat frame,
 * which replaces the old group when presented. This applies to margin
 * misses and answers as well. */
typedef bool (*hotty_feedback_fn)(void *ctx, const char *surface, const hotty_feedback_update *);
bool hotty_host_set_feedback_layers(hotty_host *h, uint32_t version, hotty_feedback_fn fn);
/* What rendering and the terminal's settings found for the program, through
 * fx->reply: caps events (SPEC 4, 9) after hotty_host_configure,
 * hotty_host_set_network, hotty_host_set_passthrough, hotty_host_set_counts or
 * hotty_host_set_backdrops changed what the capabilities say; fit events (SPEC 5.2: a surface with
 * f=1 hears the rows its document needs), with the rows of the last frame
 * drawn, and view events (SPEC 9.5: which elements with data-on~=view are in
 * view), with what it shows, at most one of each per surface; a caret
 * event (SPEC 9) held back to this frame, as a field hears one at most a
 * frame; and, through fx->remove, the surfaces a panic cost (above). Call after
 * hotty_host_render. */
void hotty_host_events(hotty_host *h, const hotty_effects *fx);
/* Full reset (RIS): every surface goes, with the program's menus and the
 * touch areas of both screens (SPEC 9.6). Deletions arrive through fx. */
void hotty_host_reset(hotty_host *h, const hotty_effects *fx);
/* The terminal removed the surface's placement on its own and keeps the
 * surface (SPEC 5.4): the line it was placed on left the scrollback, or the
 * terminal left the alternate screen it was placed on. As a=hide, but for the
 * placement, which is gone already: the keyboard goes back to the terminal
 * (blur, through fx), a drag ends, view stops, and the surface is no backdrop
 * until a placement makes it one again. A terminal that deletes the surface
 * instead (a=del) need not call it. */
void hotty_host_unplaced(hotty_host *h, const char *surface, const hotty_effects *fx);
/* Input: one call for each kind of input from a pointing device.
 *
 * hotty_host_input takes a mouse's, a pen's, a touchpad's pointer and
 * buttons, and each finger on a touchscreen; hotty_host_scroll a wheel, a
 * touchpad's scroll, and a finger's pan the terminal scrolls with;
 * hotty_host_pinch a touchpad's pinch and rotation. The session's version
 * decides what the program hears (SPEC 15): in a 0.11 session no local
 * feedback, none of its events and none of 0.12's fields.
 * hotty_host_set_pointers tells which pointers the device has, for the
 * media features (SPEC 8), in every session.
 *
 * Positions are device pixels from the top left of the surface the input
 * is over or held by, even outside it (negative, or past its size), or from
 * the top left of the screen's cells for surface NULL. mods are bits: 1
 * shift, 2 ctrl, 4 alt, 8 super. Events for the program come through fx. */

/* The kind of pointer, as the program hears it (SPEC 9: pointer). A
 * touchpad is "mouse", its clicks, scrolls and pinches. */
#define HOTTY_POINTER_MOUSE 0    /* a mouse or a trackpoint */
#define HOTTY_POINTER_PEN 1      /* a pen or a stylus, its tip and barrel */
#define HOTTY_POINTER_TOUCH 2    /* a finger on a touchscreen */
#define HOTTY_POINTER_TOUCHPAD 3 /* a touchpad's pointer and buttons */
#define HOTTY_POINTER_NONE 255   /* no pointer (hotty_host_set_pointers) */

/* A pointer's phase. */
#define HOTTY_PHASE_DOWN 0   /* a button pressed, or a finger touched */
#define HOTTY_PHASE_MOVE 1   /* it moved */
#define HOTTY_PHASE_UP 2     /* the button released, or the finger lifted */
#define HOTTY_PHASE_CANCEL 3 /* the platform cancelled the finger, or the
                                host lost the pointer before the release */
#define HOTTY_PHASE_HOLD 4   /* the terminal took a finger for a long press */
#define HOTTY_PHASE_LEAVE 5  /* the mouse or the pen left the surface */

/* hotty_input.flags */
#define HOTTY_INPUT_CONTEXT 1   /* a secondary down/up is the platform's
                                   context gesture, not a button: a pen's
                                   barrel, or Control with the primary on
                                   macOS (clear ctrl from mods then) */
#define HOTTY_INPUT_REPORTS 2   /* a finger's down on the cells: the program
                                   has the terminal report the mouse's
                                   buttons, in any mode (SPEC 9.6) */
#define HOTTY_INPUT_AT_SCREEN 4 /* a finger's down on the cells: the
                                   terminal shows the screen, not its
                                   scrollback */

typedef struct {
  uint32_t kind;  /* HOTTY_POINTER_MOUSE, _PEN, _TOUCH or _TOUCHPAD */
  uint64_t id;    /* a finger's id, the same from its touch to its lift:
                     GDK's event sequence, AppKit's NSTouch identity, as a
                     number of the terminal's own; 0 for the mouse, the
                     pen and the touchpad */
  uint32_t phase; /* HOTTY_PHASE_* */
  float x, y;     /* device pixels (above) */
  uint32_t button;/* down and up of a mouse, pen or touchpad: the button as
                     the DOM numbers it, 0 primary, 1 middle, 2 secondary,
                     3 back, 4 forward; 0 for a finger */
  uint32_t mods;  /* the modifier keys held (above); for a finger, those
                     held when it touched, then as for a mouse */
  uint32_t count; /* down and up: the platform's count of the press in a run
                     of clicks (GTK's n_press, AppKit's clickCount), 1 for
                     a single one, which the clicks the release makes carry
                     (SPEC 9); 0 when it does not know (and see
                     hotty_host_set_counts) */
  uint32_t flags; /* HOTTY_INPUT_* */
  uint32_t time;  /* the platform's event time in milliseconds (GTK's
                     gdk_event_get_time, AppKit's timestamp), on any clock of
                     its own; 0 when it does not know. A precise drag's
                     points count from its press on it, else on the host's
                     clock (SPEC 9.1). */
  float pressure; /* a pen's pressure from 0 to 1; negative when unknown */
} hotty_input;

/* A report of the mouse's primary button for a finger in the cells (SPEC
 * 9.6), which the terminal makes as it reports the mouse's: in the
 * program's mode and encoding, selecting nothing. */
typedef struct {
  uint32_t kind; /* 0 a move with the button held, 1 the press, 2 the release */
  float x, y;    /* device pixels from the top left of the screen's cells */
  int32_t c, r;  /* the screen's cell, from 0 at its top left; off it,
                    negative or past the screen */
  uint32_t mods; /* as for pointer events; leave out one with which the
                    terminal keeps a press for itself, such as shift where
                    shift and a press select (SPEC 9.6) */
} hotty_mouse;
/* The most reports one call of hotty_host_input makes. */
#define HOTTY_MOUSE_MAX 4

/* One pointer input (SPEC 9, 9.1). surface: the surface it is over, or the
 * one that holds it (below); NULL over the cells, or for a finger that
 * began there. Returns whose the input is:
 *   0 the terminal's;
 *   1 undecided (a finger only): it may still drag or be part of a
 *     gesture, so hold its moves, neither scrolling nor taking a long press;
 *   2 the surface's, or the program's: do nothing else with it.
 *
 * The mouse, the pen and a touchpad's pointer: pass every move, down, up and
 * leave. The primary button's down and up are a click's (SPEC 10.1);
 * another button, by its DOM number, is the surface's where an element takes
 * it (SPEC 9: aux, rightbutton, contextmenu), and with HOTTY_INPUT_CONTEXT a
 * secondary press is the context gesture. From a press the surface takes to
 * its release the pointer is the surface's: pass it every move, wherever
 * the pointer is, for drags (SPEC 9.1), and cancel or leave if it is lost
 * before the release, which ends a drag. A surface with v=1 hears hover
 * (SPEC 9.4): pass leave when the pointer goes off it (onto the cells,
 * another surface, a part it lets through, or out of the window). A press
 * with Alt held is the program's (SPEC 9.2): report it as over the cells.
 * Down and up return 2 when a surface owns or swallows the button. Pass a
 * press on the cells too, with surface NULL: it ends what a surface held,
 * and gives the keyboard back. If fx->paste runs, read what the middle
 * press pastes and call hotty_host_paste.
 *
 * A finger on a surface, where hotty_host_takes_pointer is true: every
 * phase of it, by its id, down first, with x and y counted from the
 * surface it touched. Each finger is decided on its own (SPEC 9.1):
 *   down: 1 where it may drag or make a gesture (SPEC 9.8); 0 where the
 *     terminal may scroll with it; 2 where it does nothing until it lifts
 *     (beside a gesture, or a drag).
 *   move: 1 until it goes past the 8 CSS px tap slop; then 2 if it drags
 *     (the touched element opts in to drags and its touch-action allows no
 *     pan along the move, a tie a pan where either pan is allowed) or is a
 *     gesture's, else 0, a pan, which the terminal scrolls with from where
 *     it began (hotty_host_scroll, HOTTY_POINTER_TOUCH). A finger the
 *     terminal scrolls with returns 2 once a gesture takes it over: stop
 *     its scroll there, with no momentum. Once one finger pans, every other
 *     finger down is the terminal's (0), to pinch-zoom or pan with.
 *   up: 2 after a drag, a gesture or a tap (a click where it lifted);
 *     0 after a pan or a long press.
 *   cancel: the platform cancelled it; its drag ends (dragend with cut),
 *     and a gesture it was in ends. The finger is gone.
 *   hold: the terminal took it for a long press, before it dragged; over an
 *     element with contextmenu in its data-on, or inside one, with neither
 *     Shift nor Alt held, it is a contextmenu at the finger's cell and
 *     returns 2, and the lift makes no click. Over an element with drag in
 *     its data-on and hold in its data-drag (SPEC 9.1), unless one with
 *     contextmenu is nearer the touched element, it begins the drag and
 *     returns 2: go on passing the finger's moves and its lift, which are
 *     the drag's (2), and scroll nothing with them. Elsewhere it is 0.
 * Two fingers on an element with gesture in its data-on, one of them past
 * the slop, are a gesture: 2 for both, and neither pinch-zooms nor scrolls.
 *
 * A finger on the cells (outside every surface, or where one lets the
 * pointer through), surface NULL: an area the program named with a=touch
 * applies to a first finger that touches in it with HOTTY_INPUT_REPORTS
 * and HOTTY_INPUT_AT_SCREEN set and no Alt (SPEC 9.6). Then 1 until the
 * slop, and 2, the program's mouse, if it went the way the area drags, or
 * 0, a pan. The reports to make, in order, at most HOTTY_MOUSE_MAX, are
 * written to mouse (NULL: none) and their count to *nmouse: a drag's press
 * where the touch began, its moves and its release where the finger lifts;
 * a tap's press and release where it lifted; the release a cancel, or a
 * second finger, makes on the cell the finger was last on. Make them as
 * the terminal reports the mouse's, in the program's mode and encoding,
 * selecting nothing. Other fingers on the cells are the terminal's (0).
 *
 * The program hears pointer (SPEC 9) before what a down makes when the kind
 * of pointer is another than it last heard of; a press and a click carry
 * their kind. */
uint32_t hotty_host_input(hotty_host *h, const char *surface, const hotty_input *input,
                          hotty_mouse *mouse, size_t *nmouse, const hotty_effects *fx);
/* The moves of one pointer since the last call, oldest first, as one: for a
 * device that reports more often than the display shows frames (a 1000 Hz
 * mouse), pass a frame's moves together, as a browser coalesces them, rather
 * than each through hotty_host_input. Each but the last only adds its point,
 * at its own time and pressure, to what needs every point the platform
 * reported: a precise drag's pts and pressure (SPEC 9.1), its ink, and the
 * velocity at its release (SPEC 9.11). The last is handled as
 * hotty_host_input handles a move, once for all of them: the hit test, hover,
 * what the host shows, and the events. surface is as for the last one; every
 * x and y counts from its top left.
 *
 * One pointer: the mouse, the pen and a touchpad's pointer are one; a finger
 * is its own, by its id. Inputs that are not all moves of one pointer are
 * handled one by one, as hotty_host_input handles each, in order. Pass the
 * moves before a down, an up, a leave or a cancel first, then that input:
 * nothing waits here between calls. Returns what hotty_host_input returns
 * for the last input; the mouse reports all of them made go to mouse, at
 * most HOTTY_MOUSE_MAX. n == 1 is hotty_host_input. */
uint32_t hotty_host_input_moves(hotty_host *h, const char *surface, const hotty_input *moves,
                                size_t n, hotty_mouse *mouse, size_t *nmouse,
                                const hotty_effects *fx);
void hotty_host_set_middle_paste(hotty_host *h, bool enabled);
void hotty_host_set_context_menu_on_release(hotty_host *h, bool on_release);
/* For ContextMenu or Shift+F10 that remains ordinary input after surface
 * key routing, terminal selection shortcuts and the current screen's
 * taken edit commands (SPEC 9 and 10.6). */
bool hotty_host_menu_key(hotty_host *h, const char *surface, bool shift_f10,
                         const hotty_effects *fx);

/* hotty_scroll.unit */
#define HOTTY_SCROLL_PIXELS 0 /* CSS pixels */
#define HOTTY_SCROLL_LINES 1  /* lines: a cell's height down, its width across */
#define HOTTY_SCROLL_PAGES 2  /* pages: the height or the width of what the
                                 wheel is over */
/* hotty_scroll.phase */
#define HOTTY_SCROLL_NONE 0     /* a wheel's notch, with no phase */
#define HOTTY_SCROLL_BEGIN 1    /* the fingers touched the touchpad */
#define HOTTY_SCROLL_UPDATE 2
#define HOTTY_SCROLL_END 3      /* the fingers lifted */
#define HOTTY_SCROLL_MOMENTUM 4 /* the platform's momentum after a fling */
/* The platform's momentum is over or was cancelled; dx and dy are not read.
 * A stage's camera says "rest" then (SPEC 9.12). An embedder that never
 * sends it is taken to have stopped 100 ms after its last momentum. */
#define HOTTY_SCROLL_MOMENTUM_END 5

typedef struct {
  uint32_t kind;    /* HOTTY_POINTER_MOUSE for a wheel, _TOUCHPAD for its
                       scroll, _TOUCH for a finger's pan */
  float x, y;       /* the pointer, or the finger, in device pixels */
  double dx, dy;    /* positive towards the content's end: right, down */
  uint32_t unit;    /* HOTTY_SCROLL_PIXELS, _LINES or _PAGES */
  bool precise;     /* the device scrolls by pixels (a touchpad, a wheel
                       that turns freely), not by notches; guess where the
                       platform does not say */
  uint32_t phase;   /* HOTTY_SCROLL_* */
  float vx, vy;     /* at HOTTY_SCROLL_END, the fingers' velocity as they
                       lifted, CSS px a second; 0 otherwise. The host adds
                       no momentum of its own (SPEC 9.9) */
  uint32_t mods;
} hotty_scroll;

/* A wheel's turn, a touchpad's scroll or a finger's pan over surface (NULL
 * or "": over the cells, which makes the gesture the terminal's even where
 * it goes on over a surface). Returns true if the surface took it: its
 * document scrolled, overscroll-behavior stopped it there (SPEC 5.3), or
 * an element with wheel in its data-on took it (SPEC 9.9), which the
 * program hears summed, at most once a frame, in CSS pixels. Otherwise
 * handle it as over the cells beneath (SPEC 9): scrollback, or the
 * program's wheel input. Offer a scroll with Ctrl held here first, and zoom
 * only when it is not taken. A gesture goes where its first scroll went:
 * scrolls with no phase within 150 ms of each other are one, a press or the
 * pointer leaving ends one, and so does HOTTY_SCROLL_END. Shift turns a
 * wheel's vertical delta horizontal but for an element's wheel. Its events
 * (hover) come through fx; the view it changes (SPEC 9.5) waits for it to
 * come to rest (hotty_host_next_frame). A step of a gesture over a surface
 * rendering away waits for it, and the call returns without waiting. */
bool hotty_host_scroll(hotty_host *h, const char *surface, const hotty_scroll *scroll,
                       const hotty_effects *fx);

/* hotty_pinch.phase: 0 begin, 1 update, 2 end, 3 cancel. */
typedef struct {
  uint32_t phase;
  float x, y;       /* the pointer, in device pixels of the surface */
  double scale;     /* since the begin: the fingers' spread over their spread
                       then, 1 at the begin (GTK's scale; AppKit: each
                       event's 1 plus magnification multiplied since the
                       begin), always above 0 */
  double angle;     /* since the begin, in degrees, clockwise as the user
                       sees it, counted on past a whole turn (GTK's angle
                       delta summed, in degrees; AppKit: minus the rotation
                       summed, since it counts counter-clockwise) */
  float dx, dy;     /* how far the fingers' centre moved since the last call,
                       in device pixels, where the platform says (GTK's
                       touchpad pinch); 0 where it does not (AppKit) */
  uint32_t mods;
} hotty_pinch;

/* A touchpad's pinch or rotation over surface (SPEC 9.8): pass each of its
 * phases, begin first. Returns true if it is the program's: at the begin,
 * the pointer is over an element with gesture in its data-on, or inside
 * one, which hears gesturestart, a gesture at most once a frame, and
 * gestureend. The pointer is the gesture's until the end. Returns false
 * when it is the terminal's (a zoom, where it zooms): over any other
 * element, or after a begin that was not taken. */
bool hotty_host_pinch(hotty_host *h, const char *surface, const hotty_pinch *pinch,
                      const hotty_effects *fx);

/* What the terminal tells of a scroll or a pinch for the input over cells
 * (SPEC 9.13), beside hotty_scroll and hotty_pinch, whose layout stays.
 * flags:
 *   HOTTY_CELLS_DIRECT     a touchpad's scroll whose begin and stop the
 *                          platform tells (a begin after the fingers came
 *                          down, an end when they lift), never guessed from
 *                          a pause: it may swipe in a zone (padswipe);
 *   HOTTY_CELLS_CANCEL     with HOTTY_SCROLL_END or pinch phase 2: the
 *                          platform cancelled it, and a swipe or a gesture
 *                          over cells ends cut;
 *   HOTTY_CELLS_SCROLLBACK the terminal shows its scrollback: no zone takes
 *                          it;
 *   HOTTY_CELLS_SCREEN     over a surface, sx, sy are where the pointer is in
 *                          device pixels of the screen's cells, for the zones
 *                          beneath. Over the cells, x and y are that. */
#define HOTTY_CELLS_DIRECT 1
#define HOTTY_CELLS_CANCEL 2
#define HOTTY_CELLS_SCROLLBACK 4
#define HOTTY_CELLS_SCREEN 8
typedef struct {
  uint32_t flags;
  float sx, sy;
} hotty_cells_input;

/* hotty_host_scroll with what the terminal tells for the input over cells
 * (cells may be NULL). What a zone holds goes on to its end, its momentum
 * nowhere, wherever the pointer is; then a stage (SPEC 9.12); then over the
 * cells a touchpad's direct scroll, unmodified, swipes in a swipe zone, and
 * a modified wheel no element takes (Super included) goes to the last zone
 * that asks for exactly its keys. Returns true when taken, by a zone too:
 * then the terminal neither scrolls nor zooms. Offer a scroll with Ctrl or
 * Super held here before any binding of the terminal's. */
bool hotty_host_scroll_cells(hotty_host *h, const char *surface, const hotty_scroll *scroll,
                             const hotty_cells_input *cells, const hotty_effects *fx);

/* hotty_host_pinch with what the terminal tells for the input over cells
 * (cells may be NULL), and over the cells too (surface NULL): a gesture zone
 * under the pointer takes a pinch where no element with gesture in its
 * data-on is (SPEC 9.13), and holds it to its end. Returns true when taken. */
bool hotty_host_pinch_cells(hotty_host *h, const char *surface, const hotty_pinch *pinch,
                            const hotty_cells_input *cells, const hotty_effects *fx);

/* hotty_host_input with what the terminal tells for the input over cells
 * (cells may be NULL, which is hotty_host_input). For a finger on a surface,
 * pass HOTTY_CELLS_SCREEN with where it is on the screen's cells, at least
 * when it touches: two fingers on a surface where no element under either
 * has gesture in its data-on, the first not yet a tap's, a pan's or a drag's,
 * go to a gesture zone beneath both (SPEC 9.13), as on the cells, and the
 * surface hears nothing more of them. A third joins a gesture under way.
 * Without the screen point a finger on a surface never reaches a zone.
 * Fingers split between the cells and a surface make no gesture of a zone
 * together, unless one joins a gesture already under way. */
uint32_t hotty_host_input_cells(hotty_host *h, const char *surface, const hotty_input *input,
                                const hotty_cells_input *cells, hotty_mouse *mouse,
                                size_t *nmouse, const hotty_effects *fx);

/* The terminal offers input over cells (SPEC 9.13): a 0.13 session's
 * features list zones, and padswipe with it where the terminal passes
 * HOTTY_CELLS_DIRECT. Off by default; turning it off ends what the zones
 * hold.
 *
 * padswipe says that HOTTY_SCROLL_BEGIN and HOTTY_SCROLL_END of a touchpad's
 * scroll are the platform's, not guessed from a pause. With it, on or off,
 * such a scroll holds a stage's camera from one to the other (SPEC 9.12);
 * without it a stage takes every scroll for a wheel's. */
void hotty_host_set_zones(hotty_host *h, bool on, bool padswipe);

/* The terminal's window lost focus: a swipe or a gesture a zone holds ends
 * cut, its events through fx, and the rest of what the zones hold goes
 * nowhere until it ends (SPEC 9.13). An input that holds a stage's camera
 * ends the same way: at rest, with cut in its report (SPEC 9.12). */
void hotty_host_cancel_cells_input(hotty_host *h, const hotty_effects *fx);

/* The pointers of the device the terminal draws on (SPEC 8, HOST.md 4.2), for
 * the media features pointer, any-pointer, hover and any-hover, in every
 * surface and every session. primary: HOTTY_POINTER_MOUSE or _TOUCHPAD where
 * the device has a mouse, a touchpad or a trackpoint (fine, and it hovers),
 * _PEN for a tablet driven by its pen, _TOUCH where a touchscreen is all it
 * has (coarse, no hover), HOTTY_POINTER_NONE where it has none. mouse, pen,
 * touch: whether the device has each (any-pointer, any-hover). A new host
 * has a mouse's, as when the terminal cannot tell. A change draws every
 * surface again at the next hotty_host_render, as a new theme does. The
 * program hears nothing of it. */
void hotty_host_set_pointers(hotty_host *h, uint32_t primary, bool mouse, bool pen, bool touch);
/* A key for the focused surface as the user pressed it, offered first,
 * before the terminal's own shortcuts and the bindings that translate keys
 * (SPEC 10.4). A press has up to two names, UTF-8, as myelin key names
 * write them, from the key event, with the platform's command key as
 * "super":
 *   physical: the physical key with the modifiers held ("ctrl+key_w",
 *     "super+arrow_left", "backspace"); for a modifier tapped alone and
 *     named on its release, its sided key ("shift_left");
 *   other: the character it types with the modifiers ("ctrl+w", "super+c");
 *     for that modifier, the modifier key ("shift"). Empty for a key that
 *     types no character, such as "arrow_left".
 * Either may be empty (length 0, the pointer may then be NULL), not both.
 * The host looks the physical name up first: the surface uses the press if
 * it uses either name, and where a keymap binds both, the physical binding
 * wins. For keys that type no text. True if the surface used it; its
 * events go through fx, and the terminal does nothing more with the key.
 * On false nothing happened: go on with the shortcuts, then
 * hotty_host_key_bytes. */
bool hotty_host_key_pressed(hotty_host *h, const uint8_t *physical, size_t physical_len,
                            const uint8_t *other, size_t other_len, const hotty_effects *fx);
/* A key for the focused surface, as the bytes the terminal would send the
 * program for it (SPEC 10.4): its key encoding, in the modes the program
 * set, or what a binding writes. True if the surface used any of the keys
 * in them; the others then reach the program through fx's replies, in
 * order. On false, send the bytes to the program as usual. */
bool hotty_host_key_bytes(hotty_host *h, const uint8_t *data, size_t len,
                          const hotty_effects *fx);
void hotty_host_blur(hotty_host *h, const char *surface, const hotty_effects *fx);
const char *hotty_host_focused(hotty_host *h);
/* The pointer's shape over the surface after the last pointer event, as a
 * CSS cursor name ("pointer", "text", ...), or NULL for the host's own.
 * Valid until the next call. */
const char *hotty_host_cursor(hotty_host *h, const char *surface);
/* The hyperlink under the pointer on the surface after the last pointer
 * event (SPEC 9: a link with target="_blank"), as its url, or NULL. Treat it
 * as an OSC 8 hyperlink: its gesture, its feedback, its policies. A click on
 * it reports nothing to the program. Valid until the next call. */
const char *hotty_host_hyperlink(hotty_host *h, const char *surface);
/* The text selected in the host, UTF-8, or NULL when nothing is (SPEC 11):
 * a surface document's selection, or the focused text field's, never a
 * password field's. Copy it when the terminal has no selection of its own,
 * and copy it on select after a press's release. Valid until the next
 * call. */
const char *hotty_host_selected_text(hotty_host *h);
/* Drops every surface's selection: there is one selection across the
 * terminal (SPEC 11), and the user pressed on the cells or selected there.
 * A press on a surface drops the others' itself. */
void hotty_host_clear_selection(hotty_host *h);

/* A key as pressed, for the selection in a surface's document outside a
 * text field (SPEC 11), offered before the surface that has the keyboard
 * and the terminal's own shortcuts, keyboard or not. It has up to two
 * names, as for hotty_host_key_pressed (physical, other; either may be
 * empty, not both): the selection's keymap goes by the first it binds,
 * the physical one first.
 * 0: no surface has such a selection; the key goes on. 1: its keymap binds
 * the key to copy: *text is the text for the clipboard, valid until the
 * next call, and the key goes no further. 2: it does not: the key goes on
 * as if nothing were selected, and the terminal copies nothing with it. */
int hotty_host_copy_key(hotty_host *h, const uint8_t *physical, size_t physical_len,
                        const uint8_t *other, size_t other_len, const char **text);

/* Types the UTF-8 text into the focused text field of the surface that has
 * the keyboard, as a field's paste does (SPEC 10.2, 11): the clipboard read
 * for fx->paste, or the terminal's own paste, which then does not reach the
 * program. False when no text field has the keyboard: the terminal pastes
 * to the program as usual. */
bool hotty_host_paste(hotty_host *h, const uint8_t *text, size_t len, const hotty_effects *fx);
/* Whether the surface takes the pointer at device pixel (x, y) of the
 * surface: false where only boxes with pointer-events: none are (SPEC 9.3).
 * There the pointer passes through it, to the placement below or the cells:
 * presses, motion and releases, with the terminal's mouse reporting. Ask
 * before giving the surface a press or a hover, not during its drag. */
bool hotty_host_takes_pointer(hotty_host *h, const char *surface, float x, float y);
/* The terminal does hand the pointer through (above): the capabilities then
 * list the feature "passthrough" (SPEC 4). */
void hotty_host_set_passthrough(hotty_host *h, bool on);
/* The terminal passes its platform's count of each press to
 * hotty_host_input: the capabilities then list the feature "count" (SPEC
 * 4, 9). */
void hotty_host_set_counts(hotty_host *h, bool on);
/* The terminal draws backdrops under the cells (hotty 0.6, V6-06): a
 * placement with b=1 reaches place() with backdrop set, and the capabilities
 * list the feature "backdrop". Without it, b is a key the host does not know
 * (SPEC 15), and the surface is placed above the cells. */
void hotty_host_set_backdrops(hotty_host *h, bool on);
/* The user asked the system the terminal runs on for less motion (SPEC 8):
 * prefers-reduced-motion is "reduce" in every surface, those made later too,
 * and "no-preference" when false, as a new host starts or when the terminal
 * cannot tell. A change draws every surface again at the next
 * hotty_host_render, as a new theme does. */
void hotty_host_set_reduced_motion(hotty_host *h, bool reduce);
/* The refresh rate of the display the terminal's window is on, in
 * millihertz (GTK's gdk_monitor_get_refresh_rate; AppKit's
 * 1000 / minimumRefreshInterval): CSS animations and transitions
 * mid-flight, and scrollbars fading, ask for frames at that rate through
 * hotty_host_next_frame, in every surface, those made later too. 0, for a
 * rate the terminal cannot tell, is 60 Hz, as a new host starts; a rate is
 * taken within 24-360 Hz. Call it again when the window moves to another
 * display or that display's mode changes. */
void hotty_host_set_refresh_rate(hotty_host *h, uint32_t millihertz);
/* Whether anybody can see the surface where it is placed: false while the
 * terminal's view is scrolled away from its placement, or its window is
 * hidden (minimised, covered). What plays on an unseen surface (CSS
 * animations and transitions, animated images, a caret, fading scrollbars)
 * asks for no frames through hotty_host_next_frame; commands still render.
 * Seen again, it asks at once, for a frame at the time it is then; the
 * terminal shows the last frame meanwhile. Surfaces start seen. */
void hotty_host_set_seen(hotty_host *h, const char *surface, bool seen);
/* The host's half of the network policy (SPEC 7.2) in CSP's syntax, as its
 * user grants it: "img-src https://example.com; font-src https:". NULL or
 * empty: none, as a new host starts. The capabilities report it ("net"). A
 * change reaches a program that asked for them as a caps event, through the
 * next hotty_host_events. */
void hotty_host_set_network(hotty_host *h, const char *policy);
/* wake(ctx) is called on a fetching thread when something a document fetched
 * arrives or fails: render then, on the terminal's thread
 * (hotty_host_has_dirty is true). It must return quickly and not call into
 * hotty-blitz. NULL wake removes it; once this returns, or the host is freed,
 * the old one is not called again. */
void hotty_host_set_waker(hotty_host *h, void (*wake)(void *ctx), void *ctx);
/* How the host reads keys (SPEC 10.2, 10.4-10.6): mod_super, mod is "super"
 * (Command) rather than "ctrl" (SPEC 4); edit, the edit shortcuts as a
 * data-keys value of edit actions ("ctrl+c=copy ..."), NULL for the defaults;
 * commands, the terminal takes a=edit (fx->edit, hotty_host_command);
 * menus, it shows the program's menu (fx->menu), which the capabilities
 * then list as the feature "menu". A program that asked for the
 * capabilities hears what changed ("caps") through fx. */
void hotty_host_set_keys(hotty_host *h, bool mod_super, const char *edit, bool commands, bool menus,
                         const hotty_effects *fx);
/* The edit command a press is (SPEC 10.6): the edit action whose shortcut
 * either of its names is (physical, other, as for hotty_host_key_pressed;
 * either may be empty, not both), the physical one first. Static and
 * NUL-terminated; NULL for none. */
const char *hotty_host_edit_command(hotty_host *h, const uint8_t *physical, size_t physical_len,
                                    const uint8_t *other, size_t other_len);
/* Confirm that the terminal delivered this key as an edit command. */
void hotty_host_command_key_sent(hotty_host *h, const uint8_t *key, size_t len);
/* Sends the program in the cells the edit command `name` (SPEC 10.6)
 * through fx's reply: from the key `key` (NULL from a menu), and, for a
 * paste, the clipboard's UTF-8 `text` (NULL when it holds no text).
 * repeat: the key is held and this is one of its repeats. Where the
 * screen's a=edit asked for pace=1, repeats wait while the program has not
 * answered, and go as one command with times (SPEC 9.10); any other
 * command sends what waits first. */
void hotty_host_command(hotty_host *h, const char *name, const uint8_t *key, size_t key_len,
                        const uint8_t *text, size_t text_len, bool repeat,
                        const hotty_effects *fx);
/* What paced surfaces and the terminal's stream hold, through fx's reply.
 * Call it before writing anything to the program's input yourself (a key's
 * bytes, a paste, a mouse report), then write those: what was held before
 * goes before them (SPEC 9.10). */
void hotty_host_flush(hotty_host *h, const hotty_effects *fx);
/* The modifier keys held changed (mods as for pointer input) with no
 * pointer move: the pointer over an element with move in its data-on sends
 * move with them (SPEC 9.4), through fx. */
void hotty_host_modifiers(hotty_host *h, uint32_t mods, const hotty_effects *fx);
/* A key that reaches the program in the cells while a level of its menu may
 * show (SPEC 10.7): "escape", and a key the level does not list, hide it.
 * The key has up to two names (physical, other, as for
 * hotty_host_key_pressed; either may be empty, not both); it is listed if
 * the level lists either.
 * Keys for a surface hide it as well, through hotty_host_key_pressed and
 * hotty_host_key_bytes. */
void hotty_host_cells_key(hotty_host *h, const uint8_t *physical, size_t physical_len,
                          const uint8_t *other, size_t other_len);
/* The terminal's screen changed, or is told for the first time (SPEC 10.7):
 * leaving the alternate screen drops its menu and its touch areas (SPEC
 * 9.6), and any change hides the level shown. */
void hotty_host_set_screen(hotty_host *h, bool alt);
/* Updates alternate screen and mouse tracking for scroll chaining (SPEC 5.3). */
void hotty_host_set_scroll_modes(hotty_host *h, bool alt_screen, bool mouse_tracking);
/* Picks the first item of the program's menu that has the UTF-8 name,
 * depth-first (SPEC 10.7). If it is enabled, sends the program `command`
 * with exactly {"name": name} through fx's reply, as hotty_host_command
 * does with no key, and returns true; else sends nothing and returns false.
 * For a list of commands the terminal already has, where it may offer the
 * menu's items; it draws none of its own for them. A terminal routes a pick
 * of copy or paste through its own Edit menu (SPEC 10.6): the selection
 * first, and the clipboard's text. */
bool hotty_host_pick(hotty_host *h, const uint8_t *name, size_t len, const hotty_effects *fx);

#endif
