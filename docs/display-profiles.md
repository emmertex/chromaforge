# Display (monitor) profiles

Converts image previews into the monitor's ICC profile (defaults to sRGB when unset).

## OS profile discovery

- **macOS**: polls System Settings ▸ Displays profile ~once/sec (tracks window across displays; wgpu Metal layer has no Core Animation color space, #787).
- **Linux** (`apps/app/src/screen_profile_linux.rs`, safe Rust): X11/XWayland reads `_ICC_PROFILE_n` on root window for highest-overlap RandR monitor, falling back to colord D-Bus default matched by `XRANDR_name`; pure Wayland uses first colord display device.
- **Windows** (`apps/app/src/screen_profile_windows.rs`, `winreg`): reads per-user `ICMProfile` (`HKCU\…\ICM\ProfileAssociations\Display\{4d36e96e-…}\NNNN`) if enabled, else system (`HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e96e-…}\NNNN`), resolving in `%SystemRoot%\System32\spool\drivers\color`. `NNNN` is the entry of the monitor showing the largest part of the window (`crates/winmonitor`: `MonitorFromWindow`, `GetMonitorInfoW`, `EnumDisplayDevicesW`); only that entry is read, so a monitor without a profile is sRGB and leftover entries don't count. A move to another monitor is followed once the window has rested there for 0.3 s; a minimised window keeps its profile. The Secondary Display uses the main window's profile.
- **Windows, HDR and automatic colour management**: while the window's monitor is in either (`crates/winmonitor`: `QueryDisplayConfig`, `DisplayConfigGetDeviceInfo`; the mode since Windows 11 24H2, before that "advanced colour enabled"), Windows takes the window as sRGB (8-bit) or scRGB (HDR surface) and converts for the monitor itself, so no profile is applied: neither the screen's own nor one chosen by hand, which would convert a second time (`Services::screen_managed`). Settings > Display then offers no choice, and `app.displayProfile` refuses one and reports `managedByWindows` and the saved path. The saved choice is used again on the next monitor in standard SDR. The mode is read about once a second while the app draws, so a switch is followed without moving the window. If Windows gives no answer, the monitor's profile is used.
- **Windows, "Use legacy display ICC color management"** (a program's Properties > Compatibility; it only acts in HDR or automatic colour management): **not supported.** With it Windows expects the program to convert to a profile it makes up from the display's capabilities ([ICC profile behavior with Advanced Color](https://learn.microsoft.com/en-us/windows/win32/wcs/advanced-color-icc-profiles)). ChromaForge sends sRGB, which then shows with wrong colours, and a profile cannot be chosen by hand in those modes. Leave the option off.

## Usage & API

- UI: Settings ▸ Display ▸ *Choose Profile…* (opens OS ICC dir: `~/.local/share/icc`, ColorSync, `…\spool\drivers\color`), *Use sRGB* / *Use Screen Profile*. Stored in `ui.json` (`displayProfile`); bad profiles warn and stay sRGB.
- Command: `app.displayProfile {"path": "..."}` (`""`/`null` clears; omitted queries) → `{path, description, kind: "matrix" | "lut", primaries: {red, green, blue: [x, y]}, screen?}`. Host hook: `Services::screen_profile` (`apps/app/src/screen_profile.rs`). Headless stays sRGB.

## Rendering architecture

- **Loupe / active views** (`lcc_pipeline::DisplaySpace`, `RenderRequest::display`): Detail, Before, Compare/Reference, preset/profile hover, 2nd window render working space → display linear RGB → gamut map → sRGB TRC (`FinishParams::to_out`/`out_luma` on CPU & GPU).
- **Device TRC / LUT** (`lcc_codecs::display::DisplayProfile::correct`): matrix/TRC profiles apply 3×256-entry sRGB→profile LUTs (no-op for sRGB TRC like Display P3); LUT profiles run `moxcms` B2A transform (primaries measured via A2B if colorant tags absent). Relative colorimetric intent.
- **sRGB-decoded assets** (`lcc_engine::display::present` on render workers): thumbnails, cached view previews, embedded JPEGs, merge previews converted from sRGB to display profile.
- **Unconverted**: histogram (sampled pixels mapped back to sRGB), thumbnail/preview caches (profile switch doesn't invalidate), exports, UI chrome. Soft-proofing blue "display" gamut warning uses monitor profile.

## Performance & gaps

- Cost (2-core VM, 2560×1707): ~5 ms TRC tables, few ms histogram, ~30 ms cached sRGB copy (skipped on slider drafts), ~65 ms LUT profile.
- **Not implemented**: a profile of its own for the Secondary Display's monitor, per-monitor pure Wayland profiles (awaits Wayland color-management protocol).
