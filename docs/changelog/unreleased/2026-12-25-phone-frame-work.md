## Performance

- **Less work per frame while scrolling on Android:** the processor's core count and the Classic shortcut table are looked up once instead of on every frame, and photo renders run at a lower priority than the window, so they no longer compete with scrolling for the fast cores.
