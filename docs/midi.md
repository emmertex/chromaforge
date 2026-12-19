# MIDI controller input: `midi.toml`

Primary setup is **Settings ▸ Controls ▸ MIDI controllers** ([control-surfaces.md](control-surfaces.md#midi-controllers)). `midi.toml` works alongside it and takes precedence: ports it names open too, and matched messages do not reach the control surface.
- **Platforms:** Windows and macOS only (Linux ALSA is C, disallowed by pure-Rust rule; web has no input).
- **Ports:** Map opens only `inputs` ports (all ports if omitted; Windows limits a port to one app). Without a map, only Settings ▸ Controls ports open. Ports re-scan every 1 s.
- **Undo:** One turn of a fader/knob = one undo step (ends after 0.4 s idle or on another control). Develop edits require an active photo; commands always run.

## Setup

1. Copy [`midi/smc-mixer.toml`](midi/smc-mixer.toml) to `midi.toml` in the config dir (`%APPDATA%\Chromaforge` on Windows, `~/Library/Application Support/Chromaforge` on macOS — beside `models/` and `camera-profiles/`), or set `CHROMAFORGE_MIDI_MAP`.
2. Restart or run `midi.reload` (reports loaded count; invalid bindings keep the active map, or leave MIDI off at startup with a notice).
3. Inspect raw messages with `CHROMAFORGE_LOG=debug` in `logs/chromaforge.log` (e.g. `MIDI SMC-Mixer: [E0, 00, 7F]`).

## Map schema

```toml
inputs = ["SMC-Mixer"]   # optional exact port names (case-insensitive); omit for all
bindings = [
  { on = "pitch_bend", channel = 1, set = "light.exposure" },
  { on = "control_change", number = 16, nudge = "wb.temp", step = 50 },
  { on = "note", number = 46, run = "photo.rotateLeft" },
]
```

First matching binding wins. Multiple ports on one device (e.g. SMC-Mixer on Windows) can duplicate events unless filtered via `inputs`.

| Key | Meaning |
|---|---|
| `on` | `"control_change"`, `"pitch_bend"`, or `"note"` (press only; releases ignored) |
| `channel` | `1`–`16` (omit for any channel; pitch bend is per-channel) |
| `number` | CC or note number `0`–`127` (unused for `pitch_bend`) |
| `set` | Develop control ID (`light.exposure`, `wb.temp`, …). **Absolute** (`control_change` / `pitch_bend`), snapped to step, no pickup (jumps on touch). |
| `nudge` | Develop control ID. **Relative** (`control_change`), adjusts by `step` (default `1`) via `develop.adjust`. |
| `encoding` | For `nudge`: `"sign_magnitude"` (default; 1–63 CW, 65–127 CCW by `value - 64`, SMC-Mixer/Mackie), `"twos_complement"` (127 = −1), `"offset"` (64 = 0). |
| `step` | For `nudge`: delta per tick in control units (Kelvin for `wb.temp`). |
| `run` | Zero-arg command ID (`note`, or `control_change` non-zero). Commands requiring params (e.g. `develop.set`) are rejected at load. |

Control IDs: `crates/develop/src/controls.rs`. Command IDs: [control-protocol.md](control-protocol.md).

## Example: M-VAVE SMC-Mixer (DAW mode)

[`midi/smc-mixer.toml`](midi/smc-mixer.toml) targets **DAW mode** (hold SHIFT + `«`; see SMC-Mixer `docs/midi-notes.md`; CC mode unsupported due to CC overlap). Strip buttons, remaining transport buttons, and LEDs are unused.

| Control | Message | Action |
|---|---|---|
| Fader 1–8 | pitch bend, ch 1–8 | `light.exposure`, `light.contrast`, `light.highlights`, `light.shadows`, `light.whites`, `light.blacks`, `effects.texture`, `effects.clarity` |
| Knob 1–4 | CC 16–19, relative | `wb.temp` (50 K/tick), `wb.tint`, `color.vibrance`, `color.saturation` |
| Knob 5–8 | CC 20–23, relative | `effects.dehaze`, `detail.sharpenAmount`, `detail.nrLuminance`, `detail.nrColor` |
| `«`, `»` | notes 46, 47 | `photo.rotateLeft`, `photo.rotateRight` |
| Left, Up / Right, Down | notes 98, 96 / 99, 97 | `library.previous` / `library.next` |
| Play / Pause | notes 94 / 93 | `develop.auto` / `develop.treatment` |
| Record | note 95 | Unbound (safe default; bind `photo.delete` manually if wanted) |

- **Code:** `crates/engine/src/midi.rs` (`Map::from_toml`, `Map::action`), `apps/app/src/midi.rs`, `LccApp::drain_midi`, `crates/ui-egui/src/lib.rs`, `menus.rs`, `tests_midi.rs`.
- **Gaps:** Auto-reload on file edit, `min`/`max`/invert ranges, multiple maps per device (learn/editing UI lives in Settings ▸ Controls).
