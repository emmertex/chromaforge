## Performance

- **Faster Lightroom recovery archive:** the archive written while importing a Lightroom catalog is compressed in 1 MiB blocks instead of one compressor call per JSON token, each of which cleared a 16 KiB buffer; importing a 680,000-photo catalog took 594 s instead of 860 s on an M1 Max, with the same archive (#1742). Thanks @blwfish.
