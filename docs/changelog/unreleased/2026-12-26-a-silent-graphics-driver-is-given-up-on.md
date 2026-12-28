## Fixes

- **Windows: the app starts even if a graphics driver never answers.** After about a minute it moves on to the next graphics interface.
  - Fixed: on Windows, if the driver of one graphics interface never answered at start-up, the window never opened. The app now gives up on it after about a minute and starts with the next one.
  - A driver that never answers when the graphics cards are listed no longer stalls processing: it moves on to another interface or the CPU and says why.
