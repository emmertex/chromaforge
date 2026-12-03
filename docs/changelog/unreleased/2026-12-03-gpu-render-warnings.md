## Fixes

- **Exports on a GPU machine carry the same warnings as on the CPU:** the "Lens Blur: no depth model is installed" warning (and any other the plan states) was only ever added by the CPU renderer, so a GPU render of the same photo and settings said nothing. Both renderers start their warnings from the same function now.
