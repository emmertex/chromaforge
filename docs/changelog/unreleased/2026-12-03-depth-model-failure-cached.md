## Fixes

- **A failing depth model no longer re-runs at every edit:** when the depth model gave nothing usable (or crashed), Lens Blur and Depth Range masks asked it again on every slider tick, each time under a lock that holds up other renders. The failure is remembered for 30 seconds per photo, and forgotten when the model is installed again.
