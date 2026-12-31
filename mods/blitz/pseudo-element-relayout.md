---
title: "A pseudo-element constructed again is laid out again"
patch: 0125-blitz-dom-a-pseudo-element-constructed-again-is-laid.patch
upstream-fit: maybe
---

**What it changes:** a container that is constructed again syncs its
`::before` and `::after`, which stamps each with all damage, so that their
boxes are constructed again too. One that is a box of its own (an item of a
flex or grid container, an out-of-flow box) gets a new inline layout,
without lines. Damage propagation, which clears the layout cache of what it
finds damaged, has run by then: the pseudo-element kept its cache, and
where the speculative relayout of "A delta costs the change, not the
document" settled its container from the items it knew had changed,
nothing laid the pseudo-element out. `flush_pseudo_elements` now evicts the
cache of a pseudo-element it stamps, as a box that changed itself:
speculation asks it again like any changed item, and an out-of-flow one
stops it, as every changed out-of-flow box does.

**Why we carry it:** a `text` op on an item of a flex or grid row took the
text of the row's `::after` or `::before` (a counter, a label, a badge)
from every later paint of that place, until something else laid the row
out again. A frame that painted only the item still showed it, so the
partial frame and a full repaint disagreed.

**Platform:** neutral. It is Blitz code only, the same on macOS.

**For upstream:** maybe, as part of "A delta costs the change, not the
document": upstream at this base lays the row out again and keeps the
text (the patch's test passes there without the change), so it fixes that
patch and goes wherever it goes.
