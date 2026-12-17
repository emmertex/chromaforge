### The diagnostics recorder also covers catalog reads, slow frames and control requests
- When the diagnostics recorder is on, it now also records each table of a Lightroom Classic or Capture One catalog as it is read, the app's slow frames, and requests to the control server, so a hang in any of them names what was running (issue #1363).
- As before it records names, counts and timings only, never file names or paths, and sends nothing anywhere.
