---
title: "An embedder can hold :active"
patch: 0119-blitz-dom-an-embedder-can-hold-active-on-an-element.patch
upstream-fit: maybe
---

**What it changes:** `BaseDocument::hold_active` and `release_active`: an
element and its ancestors keep matching `:active` until released, whatever
the pointer does, and holds add up.

**Why we carry it:** a hotty drag keeps its element `:active` from press to
release, wherever the pointer goes, for each finger of a touch.

**For upstream:** maybe. Blitz tracks one active node, set by the one
press it knows; multi-touch and pointer capture need more than that, and
this is the smallest part of it.
