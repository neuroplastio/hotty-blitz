---
title: "An embedder can give the time of a frame"
patch: 0127-blitz-dom-an-embedder-can-give-the-time-of-a-frame.patch
upstream-fit: maybe
---

**What it changes:** `BaseDocument::set_frame_time` gives the time of the
frame being made. What the document times by the clock, which is the fade
of its overlay scrollbars, it then times by that: a scrollbar is shown at
the frame's time and its opacity is that of the frame's time, wherever and
however often it is asked for. `None`, the default, reads the clock as
before.

**Why we carry it:** a scrollbar's opacity was read from the clock at each
paint. hotty-blitz paints a frame in parts, and its rule is that a partial
paint equals a full one: with the clock between them, two paints of the
same state never had the same opacity, so the fade could not be tested
against a full repaint. Its tests give the time. A program sees no
change: hotty-blitz gives no time outside its tests yet, and when it
gives one time for a render of all its surfaces, this is the door.

**Platform:** neutral. It is Blitz code only, the same on macOS.

**For upstream:** maybe. A frame of one instant, and a screenshot of a
fade that can be made twice, are of use to any embedder; upstream may want
the same time to drive its scroll animations and its caret, which this
patch does not touch.
