---
title: "A document's style threading can change"
patch: 0112-blitz-dom-a-document-s-style-threading-can-change.patch
upstream-fit: maybe
---

**What it changes:** `BaseDocument::set_style_threading` switches the
style traversal between sequential and parallel for the traversals that
follow; `DocumentConfig` still sets it when the document is made.

**Why we carry it:** hotty-blitz renders a slow surface on a thread of its
own while the others render on the main loop. There the parallel
traversal costs nothing to the other surfaces and shortens the slow
one's frame; on the main loop it would compete with them. The surface
switches the traversal each time it moves between the two.

**For upstream:** maybe. It is a setter for a field `DocumentConfig`
already has, useful to an embedder that schedules documents itself; one
that makes a document per use never needs it.
