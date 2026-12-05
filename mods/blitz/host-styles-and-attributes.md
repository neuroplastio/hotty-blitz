---
title: "Styles and attributes the host shows"
patch: 0118-blitz-dom-an-embedder-can-set-declarations-and-attri.patch
upstream-fit: maybe
---

**What it changes:** `DocumentMutator::set_host_property` and
`set_host_attribute`, a declaration and an attribute that an embedder shows
on an element. The declaration cascades as an `!important` one of the style
attribute; selectors match the attribute where the element has none of that
name. Neither is in the element's attributes, serialization or mutation
records.

**Why we carry it:** a hotty host shows a drag itself until the program
answers (the element's offset as `--hotty-translate-x/-y`, and
`aria-busy`), and the program's document must not see either: its deltas
and morphs apply to what it sent.

**For upstream:** maybe. Embedders that decorate a page they do not own
need this; browsers give it to devtools and extensions through other means.
