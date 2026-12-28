## Develop

- **Chart profiles: a chart lit by Standard Illuminant A can be named "StdA"**, and a profile that could not be read back is refused when it is made.
  - A chart lit by Standard Illuminant A can be named "StdA", and two-light profiles use the same colour temperatures as rendering.
  - A fit whose matrices could not be read back is refused when it is made, instead of failing at the next start.
  - A chart needs six usable patches after those too bright to read are left out.
