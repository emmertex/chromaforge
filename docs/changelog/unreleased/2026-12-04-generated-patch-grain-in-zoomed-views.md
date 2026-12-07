## Fixes

- **A generated patch has the same grain in a zoomed view as in the whole picture and the export:** the grain a Generative Fill patch (or the fill of a crop extended past the photo) is given is measured from the photo around it, but a zoomed view held only part of those pixels, so its patch had no grain at all when the view lay inside the filled area, and another level of it when the view cut across the patch's edge. A zoomed view that touches a generated patch now holds the whole patch (a patch too large for a view takes the whole-picture render, like a large spot).
