---
title: "Restyle animations only when the time moves"
patch: 0111-blitz-dom-restyle-animations-only-when-the-time-move.patch
upstream-fit: yes
---

**What it changes:** the style traversal remembers the time it last
sampled animations at. A resolve at that same time marks no animating
node for a restyle, since their values are the ones they already have.

**Why we carry it:** hotty-blitz resolves before each hit test, so that a
pointer finds what the frame shows, at the time the frame was drawn. On a
page with hundreds of running animations each pointer move restyled and
laid out every one of them: hover lagged by tens of milliseconds while
the frames themselves kept up. With this, a hover costs its own restyle.

**For upstream:** yes. Any embedder that resolves more than once per
animation frame (for hit testing, for a query after an input event)
pays for every running animation each time. It is one comparison in
`resolve_stylist`.
