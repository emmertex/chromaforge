## Export

- **Export preview of a large file:** a file more than 4096 px on its long edge is previewed at 4096 px with its output sharpening and the watermark's smallest size scaled to that size, instead of the file's own pixel radius at the smaller size.
- **The originals guard no longer stalls the window:** the lookup of the library's originals that exports check against (about fifteen entries per photo, ~340 ms at 100,000 photos) is made by the first check, on the thread that writes, not by the UI thread for every Export preview refresh, batch and queued export. The preview takes no guard at all, and a run of several presets makes one.
