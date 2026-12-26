## Fixes

- **Windows: no double colour correction in HDR or with automatic colour management:** Windows converts the window's colours itself then, yet the automatic setting still applied the monitor's profile. It now treats the display as sRGB while the window's monitor is in either mode, and follows a switch while the app runs. A profile chosen by hand still applies.
