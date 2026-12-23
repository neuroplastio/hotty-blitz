---
title: "Font queries that take turns each keep what they matched"
patch: 0008-fontique-queries-that-take-turns-each-keep-what-they.patch
upstream-fit: maybe
---

**What it changes:** A fontique query's families and matched fonts already
outlive it (query-keep.md), but only the last query's. Now the collection
keeps the sets of the 16 used last, by families, attributes and fallback
key. A set makes a family's fonts only when a match reaches it, since a
generic family can stand for every font installed. Whatever changes the
collection forgets them all, as before.

**Why we carry it:** a page of plx changes between a sans, a monospace font
and their weights, so nearly every layout undid the last one's match. In
`hotty replay` on one laptop a swap of a 60 KB page takes 422.7 million
instructions instead of 548.0, 22.9 % less, a small one 7.0 % less, and a
full repaint the same. The pixels are the same on four documents.

**Platform:** neutral, as query-keep.md. Measured on Linux only.

**For upstream:** maybe, together with that patch: it is the same question
of where a match is kept.
