## Fixes

- **Linux AppImage:** the AppImage bundles libxkbcommon, libxkbcommon-x11 and libxcb-xkb, which winit opens at run time on X11; on a system without libxkbcommon-x11 the window failed to open (AppImage catalog test, AppImage/appimage.github.io#12926).
