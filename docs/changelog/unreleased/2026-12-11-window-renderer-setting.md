## Fixes

- **Washed-out window on Windows (#1736):** **Settings ▸ Performance ▸ Graphics interface** now chooses the window's renderer too, not only GPU rendering. A renderer moved last after a graphics card reset is tried first again after a week or the next update, so a laptop that lost its device once no longer stays on DirectX 12 for good.
