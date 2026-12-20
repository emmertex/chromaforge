### Faster loading of Canon C-RAW photos
- A C-RAW CR3 decodes on many threads, about 265 ms instead of 300 to 370 ms for a 45 MP file. The picture is the same.
- A photo under a matrix-only camera profile fits its kept tone beside the development, so the loupe opens it about 0.4 s sooner.
- Reading a folder looks on disk only for files its listing left out, and a build's clean-up of old 1:1 previews runs on the build's own thread.
