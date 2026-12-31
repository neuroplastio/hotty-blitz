---
title: "A node says where its scrollbars paint"
patch: 0126-blitz-dom-a-node-says-where-its-scrollbars-paint.patch
upstream-fit: maybe
---

**What it changes:** `Node::scrollbar_paint_area` gives, for one axis, the
track an overlay scrollbar's thumb moves in, across the scrollport, with
the contrast stroke blitz-paint draws around the thumb.
`BaseDocument::scrollbar_paint_areas` gives it for both axes of a node,
each only where the node shows a scrollbar: its overflow scrolls, its
`scrollbar-width` is not `none`, and the document scrolls along that axis.
Nothing is painted differently.

**Why we carry it:** a scrollbar that fades, or whose thumb the pointer
comes over, changes no other pixel of its scroll container. hotty-blitz
keeps what it painted and paints again what changed, and it had to paint
the whole container again for every frame of a fade: a Conversation that
fills its surface was painted whole some two dozen times after each
scroll. The thumb's geometry was public, but not the stroke around it, nor
which axes show a scrollbar without naming Taffy's axis type, which
hotty-blitz does not depend on.

**Platform:** neutral. It is Blitz code only, the same on macOS.

**For upstream:** maybe. It is small and changes no behaviour, and any
embedder that tracks damage needs it for a fade. Upstream may prefer to
have blitz-paint's `draw_scrollbars` take its geometry from the same
function, which this patch leaves alone.
