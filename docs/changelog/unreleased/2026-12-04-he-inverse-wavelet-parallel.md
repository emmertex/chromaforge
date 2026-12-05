## Performance

- **Nikon High Efficiency NEFs: the inverse wavelet runs on every core:** each of the three wavelet components was reconstructed row by row on one thread. Its rows are now reconstructed in parallel, with no per-row scratch allocations of our own. On a synthetic 45 MP plane (4128 x 2752 per component) one component went from 17.8 ms to 3.8 ms, and three in parallel from 17.7 ms to 5.9 ms (best of 7, one machine, release build, not a real file). The samples are identical (checked bit for bit against the sequential code on odd and even sizes).
