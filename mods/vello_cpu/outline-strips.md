---
title: The strips of a glyph are kept
patch: 0009-vello_common-keep-the-strips-of-outlines-drawn-again.patch
upstream-fit: maybe
---

vello_cpu turned every glyph's outline into strips each time it was drawn: flattened, sorted into tiles and rasterised. Now a strip generator keeps the strips of glyph outlines, by outline, transform and exact position within a tile, and copies them to where the glyph is drawn next. They are made near the origin, so where a glyph was first drawn doesn't change its pixels. Outlines over 256 px, and those that reach over the viewport's edge, are drawn as before. A glyph wholly inside a rectangular clip skips the clipping. It uses `fill_outline` of mods/glifo's "A renderer is told which outline it fills".

In a recorded session of hotty-surf's storybook this was the largest part of a full repaint (29% of its cycles). It takes 37% off a full repaint's instructions, 21% off a scroll's and 12% off a key press's, and adds nothing measurable to a first frame. Coverage differs from the path's by at most 1 in 255.

vello_cpu's own glyph atlas was tried first and is no substitute: it made most small repaints dearer, some more than twice, and rounds positions.

A generator drops what it hasn't drawn lately once it has 512 KB, so it holds 1 MB at most; half of that was too little for the storybook, and more gained nothing. Each worker thread has a generator, so a host with all ten of its renderers full would hold about 22 MB.

For upstream: maybe. The gain holds for any text that is drawn again on the CPU, but upstream may prefer to make its atlas do this.
