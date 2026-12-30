## Performance

- **Less reading after a Lightroom import:** originals are read for the camera's serial number only when a camera has a default profile for one of its bodies.
  - **Originals aren't read for a serial number nobody needs:** after an import from Lightroom, the app read the start of every raw original in the background to learn its camera's serial number. It now does so only for cameras that have a default camera profile for one of their bodies. The same goes for browsed folders.
