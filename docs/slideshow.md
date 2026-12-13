# Slideshow

One slideshow: the **Slideshow module** (`crates/classic-slideshow` = `lcc-classic-slideshow`, UI in `crates/ui-egui/src/slideshow_ui.rs` and `slideshow_show.rs`). The upstream stack (`lcc-slideshow`, the engine's `slide*` modules, Settings ▸ Slideshow) was retired in #2065; its settings and templates are brought over once (below).

| Component | Commands | Code |
|---|---|---|
| Settings (Options, Layout, Overlays, Backdrop, Titles, Playback, Music) and photos (`usePhotos`) | `slideshow.get`, `slideshow.set`, `slideshow.reset`, `slideshow.toggleGuides` | `crates/classic-slideshow/src/settings.rs` |
| Templates (6 built-in + user templates in folders; files) | `slideshow.applyTemplate`, `saveTemplate`, `deleteTemplate`, `renameTemplate`, `moveTemplate`, `create/rename/deleteTemplateFolder`, `importTemplate`, `exportTemplate` | `settings.rs`, `legacy.rs`, `slideshow_show.rs` |
| Saved slideshows (catalog creations) | `slideshow.saveSlideshow`, `openSaved`, `closeSaved`, `deleteSaved` | `crates/engine/src/creations.rs` |
| Playback: module Preview / Play, and the impromptu show from any module | `slideshow.preview`, `slideshow.play`, `view.slideshow {interval?, seed?, ids?}`, `slideshow.pause` (= `togglePause`), `next`, `previous`, `stop` (= `end`) | `timeline.rs`, `slideshow_ui.rs` (`paint_show`) |
| Music (WAV, FLAC, Ogg Vorbis; fit to music) | `slideshow.addMusic`, `slideshow.clearMusic` | `music.rs`, `lcc-audio-out` |
| One slide as a PNG (as export composes it) | `slideshow.renderSlide {id? \| title?, size? \| width + height, template?, settings?, path?}` | `request.rs`, `compose.rs` |
| Export (PDF, JPEG sequence, movie with music) | `slideshow.export`, `slideshow.exportStatus`; toolbar `exportPdf` / `exportJpeg` / `exportVideo`; `dialog.slideshowExport`, `app.slideshowExport` | `export.rs`, `request.rs`, `lcc-video-export` |

Settings live in the UI state (`ui.json`, `slides`), saved slideshows in the catalog. Sizes are fractions of the frame (margins of its width/height, the rest of its short edge), so preview, show and export look alike.

## Playback

`slideshow.play` / `view.slideshow` play full screen over any module (`slideshow_show::frame`, drawn after the panels; keys taken before the app's shortcuts: Space pauses, ←/→ step, Esc ends). `view.slideshow` plays the photos in view from the active one (unless random), with the module's settings; `interval` overrides the slide time once. The on-screen show draws thumbnails through the classic geometry; export composes full renders on the CPU (`compose.rs`).

## Export

`slideshow.export {format: pdf|jpeg|video, path | dir + name?, size? (long side, 16–8192, default 1920) | width + height, quality?, fps? (1–60), codec?: h264|prores, ids?, template?, settings?, wait?}` (`request::parse_export`). `path` is the `.pdf` / `.mp4` / `.mov` file, or for JPEG the folder (files `<folder name>-001.jpg`…). Without `wait` it runs on a worker with an activity row (`activity.cancel` stops it) and replies `{taskId, background: true, frames, …}`; `slideshow.exportStatus` reads progress and the result. One export at a time.

- **PDF:** a page per frame (96 ppi, `lcc-pdf`).
- **Movie:** one pass timed like playback (fades, colour fades, pan and zoom, titles), H.264 + AAC MP4 or ProRes 422 + PCM MOV via `lcc-video-export`'s `SequenceWriter`, with the mixed music; at most 3 h. Written to `.partial` and renamed.
- **Without a window** (`chromaforge-cli mcp` headless): `slideshow.export`, `exportStatus` and `renderSlide` run through the same code with the default settings, a built-in `template` and `settings` changes (`crates/mcp/src/slideshow.rs`), and always finish before replying.
- AV1 / WebM slideshow movies (the retired stack's) are no longer made; `crates/codecs/src/video.rs` (the AV1 muxers) is now unused by the app.

## Migration from the retired stack (#2065)

- A library's `prefs.json` and the app store's `shared.json` keep `slideshow`, `slideLayout`, `slideOverlays`, `slideTitles` exactly as read (`crates/engine/src/slideshow_legacy.rs`); nothing writes new ones.
- Once per app (`slides.legacyMigrated` in the UI state), on the first slideshow command: those settings become the user template "Earlier Slideshow Settings" (and the module's settings, if never changed), and `<config>/slideshow-templates/*.json` become user templates, all in the **Imported** folder (`lcc_classic_slideshow::legacy`). The old files are never written or deleted. Unreadable or oversized files (256 KB, at most 1000) are logged and skipped.
- Mapping: durations (the old slide time included the fade), fade colour, order, repeat, manual; margins (old fractions of the short side, converted at the slide's aspect), aspect, zoom to fill, stroke, shadow, backdrop, wash, background photo (as its file); identity plate text/size/opacity/anchor, rating stars, text overlays (tokens renamed: `{file}` → `{Filename}`…), shown watermark text; intro/ending colour, plate or text, text colour, scale. Dropped: overlay offsets, plate images, watermark styling, per-screen durations, "prepare previews".

## Not yet implemented

MP3/AAC music, beat sync, export presets, draggable guides/overlays on the slide.
