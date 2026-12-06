---
title: "Inspect the effective registration of a custom property"
patch: 0121-blitz-dom-expose-custom-property-registrations.patch
upstream-fit: maybe
---

`BaseDocument::custom_property_registration` returns the registration Stylo uses for a custom property. Hotty checks its inheritance, syntax and initial value to determine which elements can observe a host pan. The accessor also covers script registrations. Embedders or style inspection tools could use it to inspect a registration without maintaining a second cascade.
