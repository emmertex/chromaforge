## Performance

- **Faster Subject and Background masks on a Mac:** the Subject model runs on candle with Metal first on macOS, where it takes about 1.2 to 1.5 s a photo on an M4 Max and about 4 s on an M4, instead of 4.4 s and 13.8 s on the wgpu runner (3 to 4 times faster, same matte). Other computers keep the wgpu runner first. `CHROMAFORGE_SUBJECT_BACKEND=wgpu|candle` picks one for benchmarks.
