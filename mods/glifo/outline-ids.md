---
title: A renderer is told which outline it fills
patch: 0003-glifo-tell-the-renderer-which-outline-it-fills.patch
upstream-fit: maybe
---

glifo keeps each glyph's outline, but hands a renderer only its path, so the renderer can't tell that it drew the same one before. `GlyphRenderer` gets `fill_outline`, which also passes a number that no other outline ever has. By default it calls `fill_path`, so a renderer that doesn't care changes nothing.

mods/vello_cpu's "The strips of a glyph are kept" uses it, and doesn't build without it.

For upstream: maybe, together with that patch; alone it has no use.
