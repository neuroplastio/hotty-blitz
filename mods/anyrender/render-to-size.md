---
title: Render into a buffer smaller than the renderer
patch: 0003-Render-into-a-buffer-smaller-than-the-renderer.patch
upstream-fit: yes
---

`VelloCpuImageRenderer::render` takes a buffer of exactly the renderer's size. `render_to_size` takes one of any smaller size too, and cuts off the renderer's right and bottom, which vello_cpu's `render` already does for a smaller pixmap.

hotty-blitz keeps renderers in sizes rounded up to 64 px, so that a window being resized doesn't make a new one, with its worker threads, at every step. It therefore painted a frame into a buffer of the rounded size and copied it into the frame. With this it paints a whole frame where it is kept: a full repaint of a 2880×1620 frame no longer clears two buffers of 18 MB and copies one, and the second buffer isn't needed. Full repaints of recorded hotty-surf and hotty-draw sessions take 30–60% less time, together with the kept glyph strips of mods/vello_cpu.

For upstream: yes. It adds one method and changes none, and suits any host whose window is resized.
