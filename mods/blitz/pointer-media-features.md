---
title: "A viewport carries the device's pointers"
patch: 0113-blitz-traits-blitz-dom-a-viewport-carries-the-device.patch
upstream-fit: yes
---

**What it changes:** `Viewport` gains `primary_pointer` and `any_pointer`,
each a `PointerCaps` (coarse, fine, hover), a mouse's by default and after
`Viewport::new`. `make_media_data` hands them to Stylo, so `@media
(pointer: coarse)`, `(hover: none)`, `any-pointer` and `any-hover` follow
the device rather than Stylo's build-time guess. A change is a device change
(`DeviceChanges::POINTER`) that restyles the document, and a sub-document
follows its parent's.

**Why we carry it:** hotty SPEC 8 has those media features follow the
pointers of the device the host draws on, and a host draw every surface
again when they change, a mouse plugged in or a tablet docked.

**For upstream:** yes. A shell that knows its device sets two fields on its
viewport, as it sets the colour scheme; Stylo already has the media data.
The fields are public, so a struct literal of `Viewport` elsewhere needs
them.
