# windowing-demo

A small standalone app that exercises window behaviour: screen modes (Normal, Full Screen with Menubar, Full Screen,
Full Screen Preview) and the Secondary Display palette. Developers use it to implement and try the Windows and Linux
window backends. `src/mac.rs` is the reference; [`PORTING.md`](PORTING.md) says what each platform must do.

**Dev-only.** It is not a member of the Chromaforge workspace (it has a `[workspace]` table of its own and its own
`Cargo.lock`), CI never builds it, and nothing in the app depends on it. Build and run it from this folder:

    cd tools/windowing-demo
    cargo run --locked -- --control 19411

Use a control port in 19000–19999 and drive it by script (see `PORTING.md`), never by synthetic OS input. Set
`WINDOWING_DEMO_CONFIG` to a scratch folder to keep its saved window state out of the temp dir's default.
Its tests (`cargo test --locked`) open no socket; the control port is opened only with `--control`.
