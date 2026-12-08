## Fixes

- **Pixel repair reads each photosite's own black level:** hot, dead and stuck pixel repair and Remove Hot Pixels judge a sample against its own black level and range like the develop, so a hot pixel on a camera whose colours differ in black by tens of counts is found, and the clip level means the same for every colour.
