# macOS DMG window

660x400 pt (432 with 32 pt title bar) Finder layout: `<display_name>.app` at (326, 205), `Applications` at (574, 205).

- `background.svg`: outlined text (no font deps). Keep 10 pt clear of 128 pt icon boxes/labels; labels draw black in light/dark mode.
- `background.tiff`: 1x (72 dpi) + 2x (144 dpi) HiDPI sRGB Deflate TIFF -> `.background/background.tiff`.
- `dmg-layout.DS_Store`: Finder view settings -> `.DS_Store`. Volume name must be `<display_name>` (no version) or Finder drops the background.
- `generate.py`: reproducible generator (`resvg` on PATH, `pip install 'pillow>=12' ds_store==1.3.3 mac_alias==2.2.3`). Rerun if `brand.toml` `display_name` changes.
