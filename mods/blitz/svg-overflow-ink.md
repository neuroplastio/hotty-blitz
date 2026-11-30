---
title: "An inline SVG whose overflow is visible is not culled where it draws past its box"
patch: 0115-blitz-dom-blitz-paint-an-inline-SVG-whose-overflow-i.patch
upstream-fit: yes
---

**What it changes:** `Node::svg_ink` gives where an inline `<svg>` with
`overflow: visible` draws: the bounds of its drawing, strokes and filters
included, from its border box's top left. blitz-paint's culling counts it
beside the box, the scrollable overflow and the shadows and outline.

**Why we carry it:** a repaint of part of a frame skips each element its
region misses. An inline `<svg>` sized to nothing, drawing past its box (a
whiteboard's overlay, a chart's labels), was skipped in any region its
drawing reached and its box didn't, so a change there left the old drawing
on screen. hotty-blitz's damage takes the same bounds (`paint::extent`).

**For upstream:** useful as it is. Blitz's own culling has the same gap
whenever a viewport scrolls an inline SVG's box out of view and leaves
its overflow in.
