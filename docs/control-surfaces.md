# Control surfaces

> **Last updated:** 2026-12-17 (MIDI controllers, `surface.midi*`, pickup, feedback, per-control ranges, NRPN controls, built-in layouts (X-Touch Mini, Korg nanoKONTROL2, Akai MIDImix), v4 Masks page merge) · **Target:** Lightroom Classic 15.5 / Lightroom 9.6

Hardware controller engine (MX Creative Console Keypad+Dialpad, Loupedeck+, MIDI controllers; Tangent planned). Clean-room port of TactileBridge (MIT; Portions © RAD Films - Roman Alurkoff). Chromaforge owns layouts, dial feel/acceleration, context switching, single-step undo per turn, and OSD; device plugins forward ticks/presses and render pushed icons/values.

Code: `crates/surface` (`lcc-surface`, L2), `crates/ui-egui/src/surface.rs`, `panels/controls.rs` (Settings ▸ Controls), `panels/surface_osd.rs` (OSD), `apps/app/src/control_server.rs` (transport). Logi plugin lives in external `logi-plugin` C# repo.

## Features & behavior

- **Connection**: Settings ▸ Controls ▸ *Use control surfaces* opens `127.0.0.1:7981` (off by default). Pairing displays a 6-digit code in Settings ▸ Controls and device; *Approve* issues token; *Forget* revokes.
- **Dials**: ticks coalesced every `flushMs` (16 ms) with quadratic acceleration (`lcc_surface::motion`). Single undo step per turn: ends after `gestureEndMs` (800 ms), switching dial, key command, or photo change. Dial press resets value (or runs `dial.press`). While the mouse drags a slider or on the photo, dials and faders leave the develop and mask values alone, so the drag stays one undo step.
- **Apply to Selected**: applies turn across all selected photos in one undo step, each moving from its own value. Switched during a turn, it counts from the next movement, which starts a new undo step. A dial press resets the value on all of them, as one undo step.
- **Auto Sync**: a turn gives every selected photo the same value as the active one, as a slider drag does (it takes over from Apply to Selected).
- **Keys & modifiers**: commands, page/profile switches, hold modifiers (*fine* ¼×, *coarse* 4×), adjustment dial toggles (bound to value → focus on dial). Key LEDs distinguish `focus`, `held`, `on`; one-shot keys never light.
- **Erase while held**: `cmd:brush.erase` with `{on}` (pressed=true, released=false; omitted toggles).
- **Destructive key hold**: Commands that delete, remove or discard something (photos, collections, keywords, versions, presets, History, all masks, what the person set up or installed) and Reset require **0.7 s** hold; steps inside an edit, taking out of a list and clearing previews run on a press (`runtime::RUNS_ON_PRESS`) (`Hold the key: …` in OSD; built-ins omit Delete). Turning a dial never runs one of these, nor starts a held modifier or Erase: a turn has no release.
- **Contexts (`followContext`)**: `dialog.<kind>`, `library`, `develop` / `develop.<section>`, `crop`, `remove`, `redeye`, `masking`, `masking.mask.brush`.
- **On-screen readout (`panels::surface_osd`)**: reports surface turns and all app edits (`lcc_engine::change_report`). Configured via `osd.settings`, `osd.mode`, `osd.state` (Settings ▸ Notifications).

## Supported devices & plugin setup

- **MX Creative Console**: `Loupedeck70` Keypad (`key.1`–`key.9` + 2 page buttons), `Loupedeck71` Dialpad (`dial` = encoder 1, `roller` = encoder 0, `pad.1`–`pad.4`), `Loupedeck72` Actions Ring (`ring.1`–`ring.8`, pass-through `DefaultProfile72.lp5`).
- **Loupedeck+** (`Loupedeck15`): `ld.r<n>` turns (1–8 / 9–16 / 17–24 / 25–32 for P1–P8 by mode, 33–47 labelled knobs, 48 Control Dial) and `ld.b<n>` presses (49–54 C1–C6, 66–75 ratings, 78–79 arrows, 80–87 P1–P8 press, 92–102 Copy..Before/After, 110 Custom, 114–116 L1–L3). `DefaultProfile15.lp5` (plugin ≥1.0.7 auto-fills empty Chromaforge profiles, backing up to `PluginDataChromaforgeprofile-backups`). Unbound controls use printed labels. Imports `%LOCALAPPDATA%\Loupedeck\Applications\Loupedeck15\Chromaforge\Profiles\<id>\ProfileInfo.json` or `.lp5` (`crates/surface/src/loupedeck.rs`, `cmd:surface.import`). An import replaces the `ld.*` bindings of every profile; a profile with no action that can be brought over is refused and changes nothing.
- **Logi plugin install** (`Windows` automated via `cmd:surface.installPlugin` / `uninstallPlugin` / `plugin`): reads `Chromaforge.lplug4` beside exe / `plugins/` / `CHROMAFORGE_LOGI_PLUGIN`, writes `%LOCALAPPDATA%\Logi\LogiPluginService\PluginData\Chromaforge\config.json`, invokes `LogiPluginServiceTool.exe install-plugin`.
- **Editor commands**: `surface.profile`, `surface.page`, `surface.pageNext`, `surface.pagePrevious`, `surface.applyToSelected`, `surface.followContext`, `surface.import`, `surface.export`, `surface.settings`, `surface.state`, `surface.input`, `surface.maskPrevious`, `surface.maskNext`, `surface.dialogConfirm`, `surface.dialogCancel`.

## Settings schema (`control-surfaces.json`)

Located in `<config>` (`CHROMAFORGE_CONFIG_DIR`). Migrates once from `[legacy] settings_dirs` in `brand.toml` if absent. A file that can't be read is left as it is until you change something: the Logi plugin's automatic setup is skipped. Settings v4 merged v3's `Masking`/`Mask` pages into one `Masks` page (with toast notification). `.lcsurface` exports one `profiles[]` entry plus `version`, the settings format it is written in: import migrates an older one, refuses a newer one, and needs `base` or `pages` (a file without `version` is taken as it is).

- **Bindings (`kind`)**: `value {target}`, `command {command, params?}`, `modifier {modifier: fine|coarse}`, `pageNext {group?: keys|dials}`, `pagePrevious {group?}`, `page {page}`, `profile {profile}`, `profileNext`, `reset`, `applyToSelected`, `followContext`.
- **Targets**: `develop.controls` ids (incl. indexed `pointColor.0.hueShift`), `mask.<field>` (`exposure`, `contrast`, `highlights`, `shadows`, `whites`, `blacks`, `temp`, `tint`, `texture`, `clarity`, `dehaze`, `hue`, `saturation`, `sharpness`, `noise`, `moire`, `defringe`, `amount` — edits active mask or next mask defaults), `ui.brushSize`, `ui.brushFeather`, `ui.brushFlow`, `ui.removeSize`, `ui.removeFeather`, `ui.removeOpacity`, `ui.zoom`.
- **Pages**: `auto: true` = context-only tool page (skipped by manual paging).
- **Held keys**: momentary commands (`brush.erase`) and modifiers last as long as the key; destructive commands (`runtime::needs_hold`: `HOLD_TO_RUN`, plus the parameters that make a command remove photos; a new command named for removing something is listed there or in `RUNS_ON_PRESS`, or a test fails) run only once the key is held. A surface that disconnects, unsubscribes or is forgotten, a MIDI port that closes, or surfaces being turned off releases every held key and drops a waiting destructive one.

```jsonc
{
  "version": 1, "enabled": true, "port": 7981, "profile": "Wedding",
  "followContext": true, "applyToSelected": false,
  "motion": {"speed": 1.0, "acceleration": 1.0, "invert": false, "fine": 0.25, "coarse": 4.0},
  "tuning": {"wb.temp": {"speed": 0.3, "acceleration": 1.0, "accelerationMin": 1.0, "accelerationMax": 10.0, "fastMs": 20, "slowMs": 200, "invert": false}},
  "transport": {"flushMs": 16, "echoSuppression": true, "echoSuppressionMs": 100, "gestureEndMs": 800},
  "osd": {"enabled": true, "opacity": 0.9, "background": "#202020", "displayMs": 1800, "position": "bottom", "showCommands": true},
  "look": {"background": "#000000", "foreground": "#FFFFFF", "showValues": true, "haptics": true},
  "profiles": [{
    "name": "Wedding", "description": "…",
    "base": {"pad.1": {"kind": "command", "command": "develop.copy"}, "pad.4": {"kind": "pageNext", "group": "dials"}},
    "pages": [
      {"name": "Cull", "groups": ["keys"], "bindings": {"key.1": {"kind": "command", "command": "library.previous"}}},
      {"name": "Exposure/WB", "groups": ["dials"], "bindings": {"dial": {"kind": "value", "target": "light.exposure"}}},
      {"name": "Crop", "auto": true, "bindings": {"dial": {"kind": "value", "target": "crop.angle"}}}
    ],
    "contexts": {"default": ["Cull", "Exposure/WB"], "crop": ["Crop"]}
  }],
  "paired": [{"client": "logi-plugin", "name": "…", "tokenSha256": "<64 hex>", "approvedAt": 1792000000}],
  "midi": {"enabled": true, "ports": {"X-TOUCH MINI": true}, "controls": {"midi.cc.1.1": {"mode": "twosComplement", "name": "Knob 1"}}}
}
```

## Surface protocol (v1)

Loopback JSON-lines on port `7981` (also served on `--control PORT`). Pairing: `surface.pair` yields 6-digit code → approved in UI → returns 64-hex token once (SHA-256 stored; 10 min expiry, max 4 pending). Headless scripts/tests count as paired.

| Method | Params | Result | Paired |
|---|---|---|---|
| `surface.hello` | `{protocol: 1, client, name?, token?}` | `{protocol, app, version, paired, enabled, devices}` | no |
| `surface.pair` | `{client, name}` or `{request}` | `{status: pending\|approved\|denied, ...}` | no |
| `surface.icons` | `{names?: [...]}` | `{name: svg}` | no |
| `surface.catalog` | — | `{groups, entries: [{key, group, label, icon, value}]}` | no |
| `surface.subscribe` / `unsubscribe` | `{device?: "mx-creative-console"}` / — | `{layout}` then `surface.layout` events | yes |
| `surface.layout` | `{device?}` | `DeviceLayout` | yes |
| `surface.input` | `{events: [...]}` (≤256; `{control, ticks\|press, page?}` or `{action, ticks\|press}`) | `{effects}` | yes |
| `surface.watch` | `{targets: [...]}` (≤128) | Pushes `values: {target: {value, position}}` in layout | yes |

- **Pipelining**: `surface.input` is read ahead without blocking on replies; ticks coalesce per frame, direction reversal drops queued ticks and resets acceleration. Bounds: `ticks` clamped ±1000, `page` 1–64, control id ≤64 chars.
- **Events**: `{"event": "surface.layout", "layout": {...}}` (≤1/frame, held back while a movement is still to be applied, with `transport.echoSuppression`), `{"event": "surface.unpaired"}`.

## MIDI controllers

Windows/macOS (`midir`; Linux requires ALSA). Code: `lcc_surface::midi`, `crates/ui-egui/src/surface_midi.rs`, `apps/app/src/midi.rs` (rescan 1 s). Shares port handling with `midi.toml` (`midi.toml` bindings take priority and are suppressed from surface).
- **Control IDs** (ch 1–16): `midi.cc.<ch>.<num>`, `midi.note.<ch>.<num>` (Note On press, Note Off/vel 0 release), `midi.pb.<ch>` (14-bit pitch bend). Notes page with keys; CC, PB and NRPN with dials. A fader that only ever sends the high 7 bits of pitch bend reads as 7-bit.
- **CC modes**: `absolute` (0–127 position → `Input::Position` → `Effect::Set`), `signMagnitude` (1–63 CW, 65–127 CCW), `twosComplement` (1–63 CW, 127=-1), `offset` (64=0), `button` (>0 down, 0 up). Unlisted CCs auto-guess mode from recent values; a guess of button, or of absolute from several values, stays. *Touch to find* saves the guess and keeps correcting it from later messages until it settles or the user sets the control (or the app restarts).
- **Range** (`midi.controls.<id>.from` / `to`, shares 0–1 of the value's range; 0 and 1 by default): an absolute control can cover part of the value's range, for finer steps (from 0.5 to 1, a fader's bottom is Exposure 0 and its top +5). `from` above `to` turns it round. At least 1 % apart. Pickup takes over at the near end when the value is outside the part covered, and feedback puts the control at that end. Settings ▸ Controls: **Range**, in percent.
- **NRPN** controls (`midi.nrpn.<channel>.<parameter>`, parameter 0–16383) are 14-bit knobs and faders, as the Behringer BCR2000 / BCF2000 send them: CC 99 and 98 pick the parameter, CC 6 and 38 carry the value's high and low 7 bits, CC 96 / 97 turn it by steps. A controller that never sends CC 38 is read as 7 bits. While a channel has a parameter picked, CC 6, 38, 96 and 97 belong to it; the null parameter (127, 127) gives them back as ordinary controls. NRPN controls are absolute: pickup and feedback apply (feedback sends the four control changes).
- **Built-in layouts** (`lcc_surface::midi_layouts`): a controller we know is used as soon as it is plugged in, and the first time it shows up its layout goes into the active profile (controls named, how each sends, starting bindings where nothing is bound; the user's own bindings stay). `midi.layouts` records the layouts added; **Add its layout again** or `surface.midiLayout {layout}` adds missing ones back. **Behringer X-Touch Mini** (Standard mode, channel 11): layer A knobs CC 1–8 Exposure to Tint, pushes reset, buttons for culling, undo, ratings, copy/paste, Auto Sync, fader Exposure; layer B knobs CC 11–18 Texture to Sharpening Masking, buttons for tools and panels, fader Saturation. Pickup and feedback apply. MC mode waits for a check on a device. **Korg nanoKONTROL2** (CC mode, channel 1): faders CC 0–7 Exposure to Tint, knobs CC 16–23 Texture to Vignette, S/M reset, R buttons for ratings and culling, transport and marker buttons for navigation, copy/paste, undo and tools; its buttons light only in External LED mode. **Akai MIDImix** (channel 1): strip faders and the master fader Exposure to Tint, three rows of knobs for detail, noise and vignette values, Mute resets, Rec Arm rates and culls, bank and Solo buttons navigate.
- **Feedback** (`midi.feedback`, on by default; `lcc_surface::feedback`): the app sends values back so the controller shows the photo: a fader or knob with ends gets its place (control change 0–127, pitch bend 14 bits: motor faders move there), a note or button control gets its light (127 on, 0 off) when its binding has an on state. Endless knobs get nothing (built-in layouts drive their rings). Only changes go out, at most 25 a second; a control moved in the last 300 ms gets nothing. Goes to the port the control last sent from (else every port in use). `surface.midiFeedback {on}`.
- **Pickup** (`midi.pickup`, on by default; `lcc_surface::pickup`): a fader takes over a value once it comes within 3 % of its range of it or moves past it in one step; until then the readout shows a white mark where the fader is. Off: the value jumps to the fader. `surface.midiPickup {on}`.
- **Ports**: each port has its own NRPN and pitch bend state. Control ids carry no port: two controllers that send the same channel and number share a binding. A port that closes lets go of every held key.
- **Commands**: `surface.midi`, `surface.midiPort {port, use}`, `surface.midiLayout {layout}`, `surface.midiControl {control, mode?, name?, from?, to?, forget?}`, `surface.midiInput {port?, bytes: [status, d1, d2]}`. Caps: 512 controls, 64 ports.

## TactileBridge migration & mapping (`lcc_surface::tactilebridge`)

Imports `%LOCALAPPDATA%\TactileBridge\settings.json` and `.lp5` via `surface.import`. `assets/surface-icons` contains 335 SVGs (+ 13 Chromaforge-drawn icons).

### Feature status

- **Ported (✅)**: `lcc_surface::motion`, `motion.*`, `tuning.<target>`, workflow presets (Landscape 18× clamped to 15×), `transport.echoSuppression`/`flushMs`, `panels::surface_osd`, `look.*` (plus real haptics events), `auto: true` tool pages, value-key focus/lit border, dial press reset, built-in profiles (`70` keys, `71` dials/buttons, `72` ring), `335` SVGs + `icon_for`, `pageNext {group: dials}`.
- **Native replacements (🔁)**: authoritative pushed state (no reconcile poll), `followContext` from app state, `fine`/`coarse` modifiers, `applyToSelected` in single undo, Chromaforge Kelvin scale, `mixer.*` targets, surface protocol over TCP, Settings ▸ Controls UI.
- **Dropped (✕)**: dial smoothing, Tangent TIPC hub impersonation, Capture One control lists/inspection/keystroke sim, pipe server/tray app/updater/branding.

### Action mapping (`mapping_table()`)

- **Dials**: `Kelvin`→`wb.temp`, `Tint`→`wb.tint`, `Exposure`→`light.exposure`, `Contrast`→`light.contrast`, `Saturation`→`color.saturation`, `Highlight`→`light.highlights`, `Shadow`→`light.shadows`, `White`→`light.whites`, `Black`→`light.blacks`, `MasterToneX/Y`→`grading.global.hue/sat`, `ShadowToneX/Y/Lightness`→`grading.shadows.hue/sat/lum`, `MidtoneToneX/Y/Lightness`→`grading.midtones.hue/sat/lum`, `HighlightToneX/Y/Lightness`→`grading.highlights.hue/sat/lum`, `BWRed/Yellow/Green/Cyan/Blue/Magenta`→`bw.red/yellow/green/aqua/blue/magenta`, `BWHighlightsHue/Sat`→`grading.highlights.hue/sat`, `BWShadowsHue/Sat`→`grading.shadows.hue/sat`, `Clarity`→`effects.clarity`, `Structure`→`effects.texture`, `Vignetting`→`vignette.amount`, `Distortion`→`optics.distortion`, `LightFalloff`→`optics.vignetting`, `Defringe`→`optics.defringePurple`, `SharpeningAmount/Radius/Threshold`→`detail.sharpenAmount/Radius/Masking`, `NRLuminance/Detail/Color`→`detail.nrLuminance/Detail/Color`, `GrainImpact/Granularity`→`grain.amount/size`, `MoireAmount`→`mask.moire`, `LayerOpacity`→`mask.amount`, `SpotRadius`→`ui.removeSize`, `BrushSize/Hardness/Flow`→`ui.brushSize/Feather/Flow`, `Zoom`→`ui.zoom`, `CE<Red|Orange|Yellow|Green|Cyan|Blue|Purple|Magenta><Hue|Sat|Light>`→`mixer.<color|aqua>.<hue|sat|lum>`. Unmapped (`—`): `Brightness`, `SharpnessFalloff`, `UniformLight`, `SharpeningHalo`, `NRSinglePixel`, `MoirePattern`, `BrushOpacity`, `Overlay*`, `PenSize`.
- **Keys**: `ClearRating`/`Rate1..5Star(s)`→`photo.rate`, `ColorTag<None|Red|Yellow|Green|Blue|Purple>`→`photo.label` (`Orange`/`Pink` `—`), `PreviousImage`/`NextImage`→`library.previous`/`next`, `SelectAll`/`DeselectAll`→`library.selectAll`/`selectNone`, `Undo`/`Redo`→`edit.undo`/`redo`, `ResetAdjustments`→`develop.reset`, `CopyAdjustments`/`ApplyAdjustments`/`CopyAndApplyAdj`→`develop.copy`/`paste`/`sync`, `AutoAdjust`→`develop.auto`, `RotateLeft`/`Right`→`photo.rotateLeft`/`Right`, `SnapTo90`→`develop.resetControl {crop.angle}`, `NewEmptyLayer`→`mask.add {brush}`, `NewFilledLayer`→`mask.add {radial, rx:1, ry:1}`, `NewCloneLayer`/`NewHealLayer`/`SpotRemovalTool`/`DrawHealTool`/`DrawCloneTool`→`panel.remove`, `RemoveLayer`→`mask.delete`, `SelectLayerUp`/`Down`→`surface.maskPrevious`/`Next`, `SelectBackground`→`mask.select {id:null}`, `ToggleLayerOnOff`→`mask.visible`, `InvertMask`→`mask.invert`, `LumaRange`→`mask.add {luminanceRange}`, `ToggleSelectionPoints`→`view.maskPins`, `ZoomIn`/`Out`/`ToFit`/`100`/`200`/`400`/`IncreaseZoom`/`DecreaseZoom`/`ZoomInTool`/`ZoomOutTool`→`view.zoom*`/`navigate`, `ToggleMultiView`→`view.survey`, `ToggleExposureWarn`→`view.clipping`, `ToggleBeforeAfter`→`view.beforeAfter`, `ShowGuides`/`Grid`→`view.cropOverlay`, `RecipeProofing`→`view.softProof`, `FullScreen`→`view.fullScreenPreview`, `SlideShow`→`view.slideshow`, `ShowHideBrowser`→`panel.bottom`, `ToggleTools`→`panel.edit`, `SelectTool`/`MoveTool`/`PanTool`→`tool.none`, `CropTool`/`StraightenTool`/`RotateFreehandTool`→`panel.crop`, `SwitchCropOrientation`→`crop.rotateAspect`, `WBPickerTool`→`tool.wbPicker`, `DirectColorEditor`→`view.colorMixer`, `LoupeTool`→`view.zoomToggle`, `KeystoneTool`→`tool.guidedUpright`, `KeystoneVertical`/`Horizontal`→`geometry.upright {vertical|level}`, `DrawMaskTool`→`tool.brush`, `EraseMaskTool`→`tool.brush {op:subtract}`, `LinearGradientTool`/`RadialGradientTool`→`tool.linear`/`radial`, `Process`/`ExportOriginals`/`ExportVariants`→`dialog.export`, `ImportImages`→`file.addPhotos`, `Print`→`dialog.contactSheet`, `EditAllSelected`→`develop.autoSync`, `AutoSync`→Apply to Selected, `Rename`→`dialog.rename`, `NewVariant`/`CloneVariant`→`photo.virtualCopy`, `Delete`/`MoveToTrash`→`photo.delete`, `RegeneratePreviews`→`library.buildPreviews`, `SetCompareVariant`→`photo.setReference`, `PickVariant`→`photo.pick`, `PromoteVariant`/`DemoteVariant`→`stack.moveUp`/`Down`, `ShowInLibrary`→`view.back`, `ShowInFileSystem`→`app.showInFinder`, `BWEnable`→`develop.treatment`, `FilterRating*`/`FilterTag*`→`library.filter`, `Select<Rating|Tag>*`→`library.selectBy`. Unmapped (`—`): `FirstImage`, `LastImage`, `InvertSelection`, `SelectPrimaryOnly`/`DeselectPrimary`/`SelectSame*`/`PreviousSet`/`NextSet`/`PreviousCollection`/`NextCollection`, `Fill/Clear/Rasterize/Refine/FeatherMask`, `ToggleFocusMask`, `ToggleOverlay`, `ShowHideViewer`, `ApplyNormalization`, `Pick*`, `Add/DeleteColorReadout`, `Overlay/Watermark/FocusMeterTool`, `ClearCompareVariant`, tethered `Capture`/`LiveView`/`AutoFocus*`/`Shutter*`/`Aperture*`/`ExposureBias*`/`ISO*`, `ToggleGrading`, `SelectPen`/`Eraser`/`Pen*`, `ToggleSelectImage`/`NextGroup`/`PreviousGroup`/`NextImageImport`/`PreviousImageImport`, `Orange`/`Pink` tags/filters.
