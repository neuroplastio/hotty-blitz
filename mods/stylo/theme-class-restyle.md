---
title: A class that many selectors name restyles all that is under it
patch: 0018-Restyle-the-descendants-directly-from-64-invalidatio.patch
upstream-fit: maybe
---

When a class changes, Stylo collects the selectors that name it as invalidations and tests each on every descendant. Past 150 of them it restyles all descendants instead. This lowers that to 64.

A kit's dark variants are selectors such as `.btn:is(.dark *)`. Putting `.dark` on the root of hotty-surf's storybook makes 122 invalidations, just under the limit, so each was tested on each of some 500 elements, and most were restyled anyway, since the theme's variables are inherited. That key press now takes 46% fewer instructions.

Where the line lies was measured with 20 to 149 selectors, on 60 and 600 elements, with a sheet of small rules. Where the class changes an inherited colour, restyling was faster at every count. Where it changes only the few elements the selectors match, which is the worst case for restyling, it was faster from 20 selectors on 600 elements and from 40 on 60. 64 leaves room for pages whose elements cost more to restyle. What is drawn is the same on either side of it.

For upstream: maybe. The comment there calls 150 made up, and Gecko's pages and its parallel traversal may put the line elsewhere. The same sweep on Servo or Gecko would settle it.
