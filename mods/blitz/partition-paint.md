---
title: Record the paint run of a translating stacking context
patch: 0122-blitz-paint-mark-the-paint-run-of-a-translating-context.patch
upstream-fit: maybe
---

An embedder can locate the commands for one stacking context while Blitz traverses its paint tree. Blitz paints that context with an expanded culling rectangle so that it can translate within the backing. The ordinary traversal places hoisted boxes, generated content, and outlines in their actual paint order. The embedder validates the enclosing layers and keeps their clips in screen coordinates. This is a step toward reusable paint fragments for embedders with their own compositor.
