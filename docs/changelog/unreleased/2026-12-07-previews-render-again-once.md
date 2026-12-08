## Fixes

- **Raw previews are drawn again once:** the render cache version moves to 95 and the camera-look version to 30, because binned previews read each colour's own black level (a clipped highlight is white under per-colour blacks), the Opposed and Laplacian highlight methods treat marked channels as lower bounds, the defect detector's noise stride and quick-test slack choose other photosites, and a body's map is used by the crop mode it was learnt in.
