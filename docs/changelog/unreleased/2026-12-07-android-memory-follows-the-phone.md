## Performance

- **Android memory follows the phone's RAM:** the memory budget is an eighth of the phone's RAM (it was a fixed 1.5 GB), the GPU's buffers, stage caches, zoomed-view tiles, grid textures and render workers are shares of it, the viewer renders at the screen's size and the grid at 384 px, and the app frees memory when Android asks. Peak memory on a 7 GB phone went from about 4 GB to about 2 GB. Computers keep their limits.
