## Performance

- **16-bit and float exports make their 8-bit companion on all cores:** the 8-bit copy that a 16-bit, float or HDR render keeps for its histogram and preview was converted on one core, a `powf` per channel (measured at 263 ms for a 24 MP float render on an M4 Max while other builds were running, the same binary before and after); it is now converted row by row in parallel (26 ms in the same measurement). The bytes are the same: the 16-bit and float rounding tests pass as before, and a new test checks that every pixel lands in its own place.
