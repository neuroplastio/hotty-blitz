---
title: "A text input's scroll is clamped when its box changes"
patch: 0116-blitz-dom-a-text-input-s-scroll-is-clamped-when-its-.patch
upstream-fit: yes
---

**What it changes:** a text input keeps its own scroll offset, the one
that keeps its caret in view. It was clamped only when the text or the
caret changed, never when the box did. A textarea sized to its text, one
line tall, scrolled down a line when Enter put the caret on a second
line. When the page then grew it to two lines, the offset stayed, so the
first line was hidden above the box and the box looked empty. After
layout, a text input whose box changed now has its offset clamped to
what the new box allows, as an element's scroll offset already is. Only
the clamp to the maximum applies: the caret isn't scrolled into view
again.

**Why we carry it:** whiteboards and chat inputs grow their text boxes
as the user types. In hotty-draw's text tool, typing a line and pressing
Enter showed an empty box until the next key.

**For upstream:** yes. A browser clamps `scrollTop` to the new
`scrollHeight − clientHeight` whenever the box changes, and upstream has
the same bug. It runs in `clamp_scroll_offsets`, next to the element
clamp, over the same nodes whose geometry changed.
