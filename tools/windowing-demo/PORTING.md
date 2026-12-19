# Porting the window backend

The demo's state machine, commands, UI, GPU and control channel are portable. What the OS must do is the
`WindowBackend` trait in `src/backend.rs`. `src/mac.rs` is the reference implementation; `src/windows.rs` and
`src/linux.rs` are stubs that return "not implemented" errors. Fill one in, then check it against this file.

## Run it

    cd tools/windowing-demo
    cargo run --locked -- --control 19411

The control channel takes one JSON line per request, `{"cmd": "<id>", "params": {...}}`, and answers with the state
and `windows.primary` / `windows.secondary` / `windows.displays`. Commands: `window.screenMode.normal|fullWithMenubar|full|cycle`,
`window.fullScreenPreview`, `window.secondary.show|grid|loupe|fullScreen`, `view.grid|loupe`, `module.library|develop`,
plus test hooks `window.state`, `debug.focus`, `debug.minimize.on|off`, `debug.moveTo.<display>`.
Drive it by script, never by synthetic OS input. Keys: F, Shift+F, G, E, Shift+G, Shift+E are handled in the window.

## What each plan must produce

| Plan | Reached by | Window |
|---|---|---|
| Normal | Normal | Titled, at the frame it had before; content below the title bar (no shift after a maximized window) |
| FullWithMenubar | Full Screen with Menubar | Borderless, fills the display below the system menu bar (macOS: also under the camera cutout's strip); menu bar stays |
| Full | Full Screen | Borderless; menu bar and Dock hidden (blacked out); on a display with a cutout the cutout strip is left out |
| Preview | F in Normal or FullWithMenubar | Only the image's pixels, letterboxed in black, whole screen minus the cutout; menu bar on displays other than this one is left alone |
| PreviewOverFull | F in Full | As Preview, and the menu bar and Dock stay hidden (they must not come back) |
| Display | Secondary full screen | Borderless over its whole display, menu bar untouched; only when it is on a different display from the Primary |

Rules every platform meets (the demo's acceptance criteria):
- No Space or animation of its own: switching must not move the window to another desktop.
- Only the display the window is on changes; other displays keep their menu bar and Dock.
- Keyboard focus survives a switch (Shift+F can be pressed again without clicking).
- A failed call leaves the window as it was and returns an error; never panic.
- The Secondary is a floating palette: above the Primary, hidden when the app is not frontmost, the Primary keeps
  focus and its active title bar, minimizing the Primary hides it, closing the Primary ends the app.
- The Secondary never goes full screen over the Primary's own display.

Open semantic questions (decide with the user, do not guess):
- Windows: no global menu bar. What do "Full Screen with Menubar" and "Full Screen" mean (in-window menu bar shown
  or hidden)? Does the taskbar count as the Dock?
- Wayland: which palette guarantees are dropped (always on top, positioning)?

## Fill-in checklist

1. Implement `capture` and `apply` first and get Normal → each mode → Normal right on one display.
2. `state` and `displays`, so the script can read the result (`frame`, `display`, `visible`, `key`, `borderless`;
   put platform detail in `details`).
3. `make_palette` and `return_key`, then the Secondary show / minimize / close checks.
4. `move_to_display` and `z_order` test hooks, and `attach_menu`.
5. Run the sequence on every display of the machine, with the taskbar or Dock shown and hidden.

Needs `unsafe`? Put it in an isolated helper crate with `// SAFETY:` comments and a safe API, like `winspool`. The
demo crate keeps `#![forbid(unsafe_code)]`. The stubs have no platform dependencies; add yours behind the module's own `cfg`.
