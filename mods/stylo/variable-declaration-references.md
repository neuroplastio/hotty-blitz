---
title: "Inspect variable references in a CSS declaration"
patch: 0017-Expose-variable-references-of-property-declarations.patch
upstream-fit: maybe
---

`UnparsedValue::variable_value` gives read-only access to the original tokens and parsed substitution references of a declaration before the cascade expands its variables. Hotty uses this to confirm the canvas translate and scale expressions and to rule out other uses of the same host variables. A style inspector could use the accessor to show the references in a shorthand or longhand.
