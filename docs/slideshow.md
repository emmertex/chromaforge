# Slideshow

Plays view photos full screen (Settings ▸ Slideshow / *Window ▸ Slideshow ▸ Slideshow Options…*, play via `⌥⌘↩`). No Slideshow module view yet.

| Component | Commands | Code |
|---|---|---|
| Playback (durations, fade colour, random, repeat, pre-render, manual) | `slideshow.playback`, `view.slideshow` | `crates/engine/src/slideshow.rs`, `crates/ui-egui/src/panels/slideshow.rs` |
| Layout & backdrop (margins, aspect, zoom to fill, stroke, shadow, colour/wash, background photo) | `slideshow.layout` | `crates/slideshow`, `crates/engine/src/slide.rs` |
| Overlays (identity plate, rating stars, text tokens, watermark) | `slideshow.overlays` | `crates/engine/src/slide_overlay.rs` |
| Intro / ending screens | `slideshow.titles` | `crates/engine/src/slide_title.rs` |
| Templates (built-in + `<settings>/slideshow-templates/*.json`) | `slideshow.templates.*` | `crates/engine/src/slide_template.rs` |
| Single slide PNG | `slideshow.preview` | `crates/engine/src/cmd/slideshow.rs` |
| Export (PDF, JPEG sequence, AV1 video) | `slideshow.export`, `slideshow.exportStatus` | `crates/engine/src/slideshow_export.rs`, `crates/codecs/src/video.rs` |

Settings persist in library `prefs.json`. Sizes/offsets are fractions of shorter slide side; playback, preview, and export use the same composer.

## Export

Exports view order + enabled intro/ending screens (ignores playback random/repeat/manual); aspect from Layout (Screen = 16:9).
- **PDF (`crates/engine/src/pdf.rs`):** 1 JPEG page/slide (1024/1920/3840 px default, 64–8192 via command), `/Dur`, `/Trans` fade after page 1, optional `/PageMode /FullScreen`; streamed to disk.
- **JPEG:** `<name>-001.jpg`, … in created target folder.
- **Video:** AV1 (`rav1e` speed 10, 8-bit 4:2:0 BT.709 limited, no reordering, max 2 h) in MP4 (default) or WebM; 720p/1080p (64–2160 cmd), 24/30 fps (25/60 cmd); no audio (`LRC-SS-MUSIC` future). Variable frame rate: fades render per frame, held slides encode **1 keyframe** spanning hold duration.
  - Custom muxers (`crates/codecs/src/video.rs`, ISO/IEC 14496-12 + AV1-ISOBMFF / Matroska): MP4 (`ftyp`, 64-bit `mdat`, `moov`/`av01`/`av1C`/`colr nclx`/`pasp`/`stts`/`stss`), WebM (EBML, Segment, SeekHead, Info, `V_AV1`/`av1C`, Clusters of SimpleBlocks + final BlockGroup, Cues); temporal units strip temporal delimiters. Checked structurally by tests + manual browser/ffmpeg playback.
  - Benchmark (2026-10-11, 32-thread Linux loaded, 15 slides × 4 s w/ 1 s fades @ 30 fps = 435 frames): 35 s (720p), 74 s (1080p).
- **Safety:** Worker thread with cancellable activity row (`activity.cancel {id: taskId}`). Atomic `<file>.part` rename at end; missing/unreadable photos skipped into `warnings`; `check_write_target` prevents overwriting originals.

## Not Yet Implemented

Dedicated Slideshow module view (template browser, draggable guides/overlays), music & beat sync, pan & zoom, H.264 export, saved slideshow albums, export presets.
