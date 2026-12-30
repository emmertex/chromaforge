## Fixes

- **The command line timing commands `bench-cull` and `bench-tiers` clear only folders they made themselves.**
  - `bench-cull` and `bench-tiers` clear only work folders they made themselves. A folder with anything else in it is refused.
  - A photo that fails is counted and left out of the times, and `bench-tiers` keeps the results of the others.
