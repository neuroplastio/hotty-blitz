---
title: "A value substituted from var() parsed once per text"
patch: 0016-Parse-a-value-substituted-from-var-once-per-text.patch
upstream-fit: maybe
---

**What it changes:** at computed-value time, Stylo substitutes the
references in a value that contains `var()` (or `env()`), then parses
the resulting text. It used to do that for every element. Now each
thread keeps what each substituted text parsed to, keyed by the text,
and checks the entry against the property, the base URL and the quirks
mode, the only other things parsing depends on. Elements whose
references come to the same text parse it once. A value `attr()` made
is never kept, since what it may contain depends on where it came from.
A thread keeps at most 256 texts and then starts again. A text that
appears only once costs one map insert.

**Why we carry it:** terminal programs style many elements with custom
properties, and change them with `var` deltas. hotty-stress's herd
colours 1600 dots with `background: color-mix(… var(--w) …)`, and every
dot parsed the whole `background` expansion again on every restyle,
although only five values of `--w` are in use at once. With this patch,
styling and painting 200 frames takes 7.6% fewer instructions with the
shorthand and 7.4% fewer with the longhand, and the same as before when
no value repeats. The css-variables WPT directory gives the same results
with and without the patch.

**For upstream:** maybe. Gecko and Servo style any page that sets theme
colours through custom properties this way, and the cache needs no
change outside `UnparsedValue::substitute_variables`. Upstream might
prefer a cache owned by the style context to a thread-local one, and
would want its size measured on real pages.
