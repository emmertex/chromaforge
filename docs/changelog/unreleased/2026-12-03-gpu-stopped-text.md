## Fixes

- **The GPU status says "stopped" as soon as no further restart will be tried:** the status line counted only the replacements that had worked, so a card whose last restart attempts failed was shown as "paused, restarting the graphics card" for the rest of the session. It now uses the count the restarts themselves stop at (replacements plus failed attempts, five in all).
