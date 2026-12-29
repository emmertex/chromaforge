## Fixes

- **Windows: a stuck Vulkan driver no longer leaves the app running with no window.**
  - Fixed: on Windows, a Vulkan driver that never answers could leave the app running with no window, even with GPU rendering off.
  - After a graphics backend has hung while the window was starting, GPU processing on Automatic leaves it alone until the next version.
