---
title: "An embedder hears which elements a restyle changed"
patch: 0124-blitz-dom-an-embedder-hears-which-elements-a-restyle.patch
upstream-fit: maybe
---

**What it changes:** `BaseDocument::report_restyled_nodes(true)` makes the
style traversal keep every element it restyles with damage: the element,
the damage Stylo found between the style it had and the one it has, and
the style it had. `take_restyled_nodes` hands the list over, emptied, with
the `::before`/`::after` boxes those styles carry. An element restyled to
the style it had is not in it, nor one styled for the first time. Off by
default, and then nothing is kept.

**Why we carry it:** hotty-blitz repaints rectangles of its own choosing,
and until now it took them from the node a change was made on: an
attribute set on an element damaged that element's whole box, whether or
not a rule read the attribute, and a focus damaged every box up to the
root for `:focus-within`. An attribute on a surface's root, which no rule
read, painted the whole surface. And what a change restyles elsewhere,
through a sibling combinator or an inherited custom property, was painted
only where it lay inside the changed element's box. With the list the
damage is what the restyle changed: the listed elements, where they
painted (the style they had gives the shadow and the outline that are
gone) and where they paint.

**For upstream:** maybe. Blitz's own shell repaints whole frames and has no
use for the list; an embedder with its own damage tracker has, and Stylo
has done the work already. It costs a reference to the old style for each
element the traversal visits while the report is on, and nothing while it
is off.
