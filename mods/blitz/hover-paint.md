---
title: "Check whether hover can change paint"
patch: 0123-blitz-dom-check-whether-hover-can-change-paint.patch
upstream-fit: maybe
---

`BaseDocument::hover_may_change_paint` checks pending hover snapshots against Stylo's selector dependencies before the next style traversal consumes them. Moving from an icon to a label in the same hovered row leaves the row's selector matched throughout. Entering the row can change both its own style and the style of a descendant selected through it.

Hotty uses this query to decide whether to damage the old and new hover chains. The hover state still updates on every crossing. The query also accounts for the developer hover overlay and conservatively reports possible changes for relative selectors, relevant positional dependencies and snapshots with other changes. Other embedders that track partial damage could use the same query.
