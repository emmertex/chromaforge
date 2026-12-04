## Fixes

- **A mask made with absurd numbers through a command no longer turns its area to NaN:** `mask.add`, `mask.addComponent` and `mask.update` (the control channel, MCP and plug-ins) now hold the numbers of the shape they are given to the same ranges a settings document is held to: a luminance or depth bound and its falloffs between 0 and 1, a gradient point within sixteen photo-lengths, a radius within 64, Feather 0 to 100. A `lo` of 1e300 used to reach the renderer as infinity and make the mask's alpha NaN; masks an edit does not touch are left as they were.
