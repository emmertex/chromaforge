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

`slideshow.export {format: pdf|jpeg|video, path | dir + name?, size? (long side, 16–8192, default 1920, for a movie too) | width + height (not both), quality?, fps? (1–60), codec?: h264|prores (video only), ids?, template?, settings?, wait?}` (`request::parse_export`). `path` is the `.pdf` / `.mp4` / `.mov` file (written exactly there), or for JPEG the folder (files `<folder name>-001.jpg`…; a file name there is refused). A parameter the command doesn't take is refused with the list that it does; so is a `settings` key that isn't a setting (`Settings::patched`, which names the keys there; loading stored settings, `Settings::from_json`, still ignores unknown keys). A file name (`name`, or the stem of `path`) is used as given or refused (`export::checked_name`: at most 120 characters, no control / separator / reserved characters, no Windows device names); only a default (a folder's name, a saved slideshow's) is made safe. Without `wait` it runs on a worker with an activity row (`activity.cancel` stops it) and replies `{taskId, background: true, frames, …}`; `slideshow.exportStatus` reads progress and the result. One export at a time.

`template` and `settings` are resolved in one place for the app, the renderSlide command and the headless server: `settings::resolve_settings` (`ExportRequest::settings` / `SlideRequest::settings` call it). A template is found by exact name, then in any case; two of the name are an error naming their folders.

- **Safety:** every output file goes through the library's `OriginalGuard` (made in `export::prepare`, held by `Prepared`): all targets are checked before the first frame is rendered and each again as it is written, so an export never replaces a photo's own file or sidecar. A run that fails or is stopped removes the frames it wrote; a photo that can't be rendered stops the export, named in the error. A backdrop picture is read by `export::load_background` (regular file, at most 256 MiB) and an unreadable one refuses the export and `renderSlide` alike (`export::backdrop`).
- **PDF:** a page per frame (96 ppi, `lcc-pdf`).
- **Movie:** one pass timed like playback (fades, colour fades, pan and zoom, titles), H.264 + AAC MP4 or ProRes 422 + PCM MOV via `lcc-video-export`'s `SequenceWriter`, with the mixed music; at most 3 h, frames 64–4096 px a side and at most 4096 × 2304 pixels (`MAX_VIDEO_EDGE`). Written to `.partial` and renamed.
- **Without a window** (`chromaforge-cli mcp` headless): `slideshow.export`, `exportStatus` and `renderSlide` run through the same code with the default settings, a built-in `template` and `settings` changes (`crates/mcp/src/slideshow.rs`), and always finish before replying.
- AV1 / WebM slideshow movies (the retired stack's) are no longer made; `crates/codecs/src/video.rs` (the AV1 muxers) is now unused by the app.

## Migration from the retired stack (#2065)

- A library's `prefs.json` and the app store's `shared.json` keep `slideshow`, `slideLayout`, `slideOverlays`, `slideTitles` exactly as read (`crates/engine/src/slideshow_legacy.rs`); nothing writes new ones.
- Once per app (`slides.legacyMigrated` in the UI state), on the first slideshow command: those settings become the user template "Earlier Slideshow Settings" (and the module's settings, if never changed), and `<config>/slideshow-templates/*.json` become user templates, all in the **Imported** folder (`lcc_classic_slideshow::legacy`). The old files are never written or deleted. A template file is read through the bounded reader (`bounded_read::read_bounded`): at most 256 KB, a folder, pipe or device is refused. A folder is read in file-name order (any case), at most 1000 files, looking at most 20,000 entries; a file that can't be used is skipped with its reason, and every cut (too many files, entries not looked at, entries or a folder the system could not read) is counted in `legacy::FolderRead`, not silent.
- Mapping: durations (the old slide time included the fade), fade colour, order, repeat, manual; margins (old fractions of the short side, converted at the slide's aspect), aspect, zoom to fill, stroke, shadow, backdrop, wash, background photo (as its file: a template's too, looked up in the library the migration runs in); identity plate text/size/opacity/anchor, rating stars, text overlays, shown watermark text; intro/ending colour, plate or text, scale, and the text colour (the screen's own when it overrides, else the identity plate's). A template with no name takes its file's name; a `version` that is not a whole number from 1 is refused.
- Tokens: `{file}` → `{Filename}`, `{shutter}` → `{Exposure}`, `{exposure}` → `{Exposure} at {Aperture}`, the others keep their name in the module's spelling (`{iso}` → `{ISO}`). `{date:FORMAT}` becomes `{Date}` (always YYYY-MM-DD), `{name}` becomes `{Filename}` (with its extension), and a token the module has no counterpart for (`{folder}`, `{city}`, `{keywords}`, `{seq}`, `{text:Label}`…) stays as typed.
- Dropped, and reported as a `legacy::Note` when the old data had it set (`settings_from_noted`, `template_from_doc_noted`, `read_template_noted`, `read_template_folder_noted`): the identity plate's colour (other than white), picture and "behind"; the rating stars' anchor; a text shadow's opacity, offset, radius and angle; a watermark picture and its styling (size, opacity, position, rotation, colour, shadow, vertical lettering); a template's description; a date format and the other token losses above; a background photo that is not a file of the library. Dropped without a note: overlay offsets, per-screen title durations, "prepare previews", a watermark's text while it is switched off.

## Not yet implemented

MP3/AAC music, beat sync, export presets, draggable guides/overlays on the slide.
