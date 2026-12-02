---
title: "A text selection drag still clicks"
patch: 0117-blitz-dom-a-text-selection-drag-still-clicks-on-the-.patch
upstream-fit: yes
---

**What it changes:** a primary press that moves before its release
selects text, and Blitz then dispatched no `click` at all. A browser
still fires `click` after such a drag, on the nearest element that holds
both the element pressed and the one released over. The release now
dispatches `click` there after a selection drag; a pan with a touch, or a
scrollbar drag, still clicks nothing.

**Why we carry it:** a canvas with `click` and `data-steps` hears where a
press that moved a little was released (hotty SPEC §9, *Steps*), and a
button whose label the pointer slid across while pressed still activates,
as it does in a browser. Without it, a hand that moves a pixel between
press and release loses the click.

**For upstream:** yes. It is the UI Events rule for the click target,
and it uses the press's node Blitz already keeps.
