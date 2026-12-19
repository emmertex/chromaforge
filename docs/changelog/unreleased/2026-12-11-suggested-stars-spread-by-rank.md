## Changes

- **Assisted Culling suggested stars** are spread by rank within each run (top 15 % five stars down to the last 10 % one), never above a photo's own suggestion and at most two below it; runs under five photos keep the fixed cuts. `cull.apply` with `useSuggestedStars` writes the run's stars. On a 191-photo folder, 132 photos had been suggested five stars (#1769).
