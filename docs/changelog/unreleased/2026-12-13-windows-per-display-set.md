## Interface

- **Windows return after a display is unplugged, replugged or wakes:** each library keeps its main and second window configuration for every set of displays it has been used with (the last 16), and restores it when that set comes back. A new set keeps the windows in place, bringing any that are out of reach onto a display. macOS only for now.
