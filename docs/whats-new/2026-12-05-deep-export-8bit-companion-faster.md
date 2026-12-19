### 16-bit and float exports make their 8-bit copy on all cores
- The 8-bit copy that a 16-bit, float or HDR render keeps for its histogram and preview was converted on one core; it is now converted row by row in parallel. On a 24 MP float render on an M4 Max the step went from 263 ms to 26 ms (one measurement, same binary, other builds running). The bytes are the same.
