# Motion stages and native cells

hotty 0.13 lets a program prepare several arrangements of surfaces, and the
host shows the move between them under the pointer, with no round trip
([SPEC §5.6 and §9.12](https://github.com/neuroplastio/hotty/blob/main/SPEC.md)
have the wire). This page is about this implementation.

## Where it is

Everything is in `src/motion.rs` and `src/motion/`, and the rest of the
crate only calls into it.

| file | what |
| --- | --- |
| `plan.rs` | a plan's body: its types, its limits, and what is refused |
| `motion.rs` | the stage: the pose it is in, and the move from one to the next |
| `input.rs` | gestures to actions, and the `motion` and `camera` events |
| `render.rs`, `paint.rs` | ordered views of a stage and the software compositor |
| `cells.rs` | cells surfaces, their place in a stage and the hole for them |

`plan.rs` and `input.rs` know nothing of how a frame is made. A faster
compositor replaces `render.rs` and `paint.rs`, or takes the pose
(`Stage::pose`) from the host and draws the sources itself, and the plans,
the gestures and the events stay as they are.

## Turning it off

| | what it turns off |
| --- | --- |
| `HOTTY_MOTION=0` in the terminal's environment | motion and cells |
| `HOTTY_NATIVE_CELLS=0`, in hottyterm | native cells. Motion stays |
| a host that never calls `hotty_host_set_native_cells` | native cells. Motion stays |

The capabilities then leave out `motion` or `cells`, and everything else
works as before. A program looks for both features and falls back:

- without `cells`, a view shows a document of the same rows (`src`);
- without `motion`, the program places its surfaces as in 0.12 and moves
  them itself. A stage placed with `motion=1` anyway shows its own document.

## Linking it

A terminal calls `hotty_host_set_cursor` and `hotty_host_set_screen` before
each `hotty_host_osc`. One that never sets the cursor has stages placed
wherever the program says. The stage's frames come through
`hotty_host_render` like any surface's, and `hotty_host_next_frame` asks for
them while something moves.

What a clock moves (a plan's move, a scrub with a time, a release that
settles, the camera's coast) is posed for a time, not for the moment the
pose is made. A terminal that draws by its display's clock says, before each
`hotty_host_render`, in how long that frame is shown:
`hotty_host_frame_shown_in`. The pose is then the one of that time, one for
each frame that is shown, whatever interval the display really has.
`hotty_host_stage_moves` says whether to keep that clock running. A terminal
that never calls it gets its poses on a grid of the interval it gave
(`hotty_host_set_refresh_rate`): each is due half an interval before its
time, so a timer armed in whole milliseconds makes it a little early or
late and moves neither that pose nor the next. A call that comes more than
an interval late gets the pose of its own time: a frame that was lost is
skipped, and a move never runs slow.

For native cells, `hotty_host_set_native_cells` takes a callback. During
`hotty_host_render` it has, just before the frame of a stage with a hole in
it, where the hole is and which cells go there. The terminal keeps a copy of
those cells as they were in the last frame that was `live` and draws it
under the hole until the next one. Holding the terminal's own texture is not
enough where its renderer draws into the same buffer again.

## What a frame costs

Version 4 of the optional feedback presenter can accept
`HOTTY_FEEDBACK_VIEWS` during render. Draw the ground first, then each
clipped source at its fractional destination and opacity, in order. A
nonzero key and revision identify one image within this generation.
Several views can share it. The pixels are borrowed only during the call.
A presenter can keep its own texture and skip reading them again until the
revision changes. Key zero draws the frozen terminal region in that order.
Keep the snapshot across a switch to an HTML view so reversing the gesture
shows the original cells.

Initial placement, live holes, redelivery, older presenters and rejected
updates use a whole software frame. The presenter can request redelivery
after losing its textures. The CPU path uses up to four threads. A source
is laid out and painted only when it changes,
however many views show it and at whatever size. At rest nothing is drawn.
Source frames are kept as long as the source, so memory is 4 bytes for
each device pixel of every source.

`examples/motion_bench.rs` measures the software path without a window:

- **pin:** two panes of a split dragged by their divider for a while, then
  let go;
- **forest:** 40 cards in a world, panned and then zoomed.

```sh
cargo run --release -p hotty-blitz --example motion_bench
cargo run --release -p hotty-blitz --example motion_bench -- --scale 1 --size 1280x800
```

It prints the 50th, 90th and 99th percentile and the longest frame of each,
and a checksum of the last frame of each case. A change to the compositor
alone keeps the checksums. Run it with the machine otherwise idle.

hotty-blitz 0.13.0 on a Ryzen 9 5950X, in milliseconds a frame, the best of
three runs at scale 2 and one run at scale 1, with other work going on:

| 1440×900 CSS px | p50 | p90 | p99 |
|---|---|---|---|
| pin, scale 2 | 2.6 | 3.2 | 5.3 |
| forest, scale 2 | 4.7 | 5.6 | 7.2 |
| pin, scale 1 | 1.0 | 1.2 | 2.1 |
| forest, scale 1 | 1.9 | 2.7 | 5.3 |

## The canvas example

`examples/pod_canvas` is a canvas of panes with a forest of them behind, in
Python. It needs hotty's `clients/python`, /usr/bin/python3, /usr/bin/node,
libvterm.so.0, /bin/bash and, for its sample panes, the browser prototype
it was made from, whose directory `POD_CANVAS` names. The prototype is not
public: the example is here to be read.

```sh
examples/pod_canvas/run.sh
```

It opens a window of `HOTTYTERM_BIN`, or of the hottyterm built beside this
checkout, else of the installed one, on this checkout's
`target/release/libhotty_blitz.so`. `HOTTY_DIR` is the hotty checkout.

1. Drag a pane's header left, go back near the start, and let go: nothing
   is visited. Past the threshold the child is entered.
2. Pin the child, and drag the divider.
3. Zoom out, pan, and zoom in over a card to enter it. Back returns to the
   same camera.
4. Ctrl+T opens a shell in the pane's cells, and Ctrl+] closes it. Run
   something that keeps printing, and hold a header halfway through a drag:
   the pane shows what it had when the drag began, and the latest output
   when it is back.

`POD_DELAY_MS=1700` holds back the program's answers, and every prepared
move still runs to its end. `POD_TRACE=<file>` logs the actions. The pin and
the ratio are kept in `target/pod-preferences.json` (`POD_PREFS`).

The program's tests need `POD_CANVAS` too, but no terminal:

```sh
(cd examples/pod_canvas && /usr/bin/python3 -m unittest test_canvas)
```
