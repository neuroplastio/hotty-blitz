---
title: Measure a linear gradient's angle in its own tile
patch: 0120-blitz-paint-a-linear-gradient-s-angle-is-measured-in.patch
upstream-fit: yes
---

`linear-gradient(<angle>, …)` centred its gradient line on the element's border box, while `to right`, `to bottom` and the corners use the tile being painted. With a `background-size`, or a box away from the origin, the line missed the tile and one colour filled it: stripes drawn as `linear-gradient(90deg, …)` became solid, or squares under a transform. The patch centres the line on the tile and drops the parameter nothing else used. Latest `main` has the same line, so upstream should take it as it is. A hotty-blitz pixel test checks 90°, 180° and 45° tiles.
