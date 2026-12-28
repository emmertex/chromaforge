## Fixes

- **Windows: colours follow the monitor the window is on.** Move the window to another monitor and photos use that monitor's profile; a profile you chose yourself stays.
  - **Windows: the automatic monitor profile follows the window:** previews used the profile of the first display device in the registry, which could be another monitor or one no longer connected. They now use the profile of the monitor showing the window, per user or for the whole PC, and switch once the window rests on another monitor.
