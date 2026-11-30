---
title: "An inline SVG's text draws in the document's font, with the system's generic families"
patch: 0114-blitz-dom-an-inline-SVG-s-text-draws-in-the-document.patch
upstream-fit: yes
---

**What it changes:** the markup an inline `<svg>` is drawn from now carries
each element's computed `font-family` (with `sans-serif` after the list),
`font-size`, `font-weight` and `font-style`, as it already carries the
painting properties. The font database usvg draws with maps `serif`,
`sans-serif`, `monospace`, `cursive` and `fantasy` to the families the
system's font configuration gives them (fontique), where it has them.

**Why we carry it:** on Linux, no SVG `<text>` drew at all. fontdb names the
generic families after Arial, Times New Roman and Courier New, usvg's default
family is Times New Roman, and most Linux systems have none of them. usvg
draws no text in a family it can't find. Charts, diagrams and Excalidraw's
own exported SVGs all label with `<text>`. Text that sets no font now takes
the page's, as in a browser.

**For upstream:** useful as it is. Upstream Blitz has the same gap on any
system without those three fonts, and inheriting the document's font is what
a browser does with inline SVG.
