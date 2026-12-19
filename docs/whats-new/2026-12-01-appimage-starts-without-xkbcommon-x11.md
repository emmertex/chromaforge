### The AppImage starts on systems without libxkbcommon-x11

- On Linux, the AppImage now carries the keyboard libraries its window needs on X11 (libxkbcommon, libxkbcommon-x11, libxcb-xkb), so it opens on systems that do not have them installed instead of failing to start.
