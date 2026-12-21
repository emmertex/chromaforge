# Video

Milestone M14 (`plan/video-filmcraft.md`, [gaps.md](gaps.md) row 18, `LR-VID-*`). Containers and codecs use [FilmCraft](https://github.com/storytold/filmcraft) (`MIT OR Apache-2.0`) pinned to fork [emmertex/filmcraft](https://github.com/emmertex/filmcraft) rev `4b82c5a1`: one pin, in the root `Cargo.toml` `[workspace.dependencies]` (every crate says `workspace = true`). Credit and licence text for the code written following `filmcraft-codecs`: `NOTICE`.

## User features & CLI

- **Import / Search**: `.mp4 .m4v .mov .3gp .mkv .webm .mts .m2ts .mpg .mpeg .vob .m2v .mxf` (`lcc_engine::import::VIDEO_EXTENSIONS`, the one list: import, dropped files and a Lightroom catalog's videos all ask it). Not offered: AVI and WMV (nothing opens them) and `.ts` (TypeScript's; `lcc-video` still decodes an MPEG-TS file by content). Grid shows poster; Info panel shows duration, fps, codec, resolution, audio, trim. Filter via `video:yes`.
- **Playback**: Play button or drag playhead to scrub. Keys reach a clip only once its controls have focus (click in frame/bar, `Return`, or `video.focus`; ring around the bar): then `Space` play/pause, `←`/`→` step 1 frame while paused; `Esc`/`Return`, click outside or another photo returns the keys (until then they zoom/change photo). Audio plays on Linux/BSD (PulseAudio/PipeWire) in all builds, on macOS/Windows via `cpal` (or `audio-out` elsewhere; see [Audio](#audio)).
- **Trim / Poster / Capture**: trim handles = 1 undo step (`Reset Trim` resets); `Set Poster Frame` updates grid thumbnail; `Capture Frame` writes graded JPEG next to clip and stacks it.
- **Edit / Export**: Light, Color, Tone Curve, Color Mixer, Color Grading supported; Presets apply only those; Masks, Remove, Red Eye, Optics, Detail, Crop greyed out ("Not available for video"). Export encodes H.264 (MP4) or ProRes (MOV) preserving trim, grade, and audio.
- **CLI**: `chromaforge-cli render clip.mov -o out.mp4 --trim 2,8` (`--trim 2,` = to end). MCP uses `video.*` and `export`.

## `crates/video` (`lcc-video`, L3, native; wasm returns `Unsupported`)

| API | Behaviour |
|---|---|
| `probe(path) -> Result<VideoInfo, VideoError>` | Header-only probe: `duration`, `fps_num`/`fps_den`, display `width`/`height` (rotated + PAR), `codec` (`h264`, `hevc`, `vp9`, `av1`, `prores`, `dnxhd`, `apv`, `mpeg2`, or container name), `has_audio`, `created` (the first QuickTime `creationdate` / `©day` / `date` tag that names a day, else a Nikon body's own tags, else the MP4 movie header's or Matroska `DateUTC` in this computer's zone, RFC 3339, else a tag that is only a year; MPEG-TS and MXF have none), `gps` (ISO 6709), `rotation`, `hdr`, `decodable`, `coded_width`/`coded_height`, `par_num`/`par_den`, `interlaced` (an interlaced MPEG-2, H.264, ProRes or DNxHD sequence: frames are deinterlaced, the first field kept; for H.264 always the top field) |
| `FrameReader::open(path)` | Opens first decodable video track (`VideoError::Unsupported` with reason otherwise) |
| `FrameReader::frame_at(t, max_side) -> Result<Frame, VideoError>` | Frame at `t` s (clamped, NaN→0), box-decimated to `max_side`; returns `Frame { image: lcc_raster::Rgb32f, time }` in linear Rec.709 RGB |
| `seek(t)` / `next_frame(max_side)` / `frames_from(t, max_side)` | Sequential playback across GOPs without re-seeking; `None` at EOF |
| `frame_times()` | Sorted presentation timestamps |
| `poster(path, t, max_side)` | Single frame (`t = None` → `default_poster_time(duration)` = 10%, `DEFAULT_POSTER_FRACTION`) |
| `poster_time(duration, trim_in, trim_out, chosen)`, `trim_bounds(...)` | The one rule for the poster time in effect (chosen, else the default, inside the trim) and the play range; the grid thumbnail, `video.get`, the bar and the player all use them (the catalog keeps a copy of the fraction, pinned equal by a test) |

- **Seeking**: unified per-container sample table (decode order, PTS, sync flags; MP4 edit lists applied; open-GOP leading frames step back 1 GOP; B-frames matched by decoder PTS; MPEG-TS/PS & MXF use display positions). Keeps active decoder within GOP.
- **Colour**: defaults (BT.601 ≤1024×576 else BT.709, limited range) overridden by bitstream (VUI, sequence header) then container (`colr`, `vpcC`, Matroska `Colour`, MXF full-range). Converts BT.2020/P3 → Rec.709; HLG (BT.2100 OOTF, 1000 cd/m²) and PQ tone-mapped to SDR via BT.2390 EETF (203 cd/m² ref white at 1.0). True HDR output deferred to gap Q.
- **Edit lists**: the one non-empty edit decides which samples are shown; its length (movie timescale) is converted to the media's and rounded to the nearest tick.
- **Safety**: `VideoError::{Io, Invalid, Unsupported, Decode, Internal}`; FilmCraft calls wrapped in `catch_unwind`, discarding failed decoders.

## `crates/video-export` (`lcc-video-export`, L3, native)

- `export_clip(src, (trim_in, trim_out), grade, &ClipExportOptions { format, quality, max_side, out }, cancel, progress) -> Result<ClipReport, ExportClipError>`: decodes via `FrameReader`, runs `grade(&mut lcc_raster::Rgb32f)` (linear Rec.709), encodes H.264 High 4:2:0 (`filmcraft-h264enc`, CRF) MP4 or ProRes 422 10-bit (`filmcraft-prores`, HQ/Standard/LT) MOV.
- `encode_audio_range(src, start, end, format, cancel) -> Result<Option<EncodedAudioTrack>>`: decodes first audio track (AAC, Opus, AC-3/E-AC-3), aligns to first exported frame (gaps → silence), folds to mono/stereo (−3 dB centre/surround), encodes AAC-LC (edit list hides delay; resampled to 48 kHz if needed) for MP4 or 16-bit LE PCM (`sowt`) for MOV. Any length: decoded, folded, converted and encoded block by block (the encoded sound, at most 2 GiB, is the memory; longer is an error, not a cut). Returns `ClipAudio { track, note }`: a clip with an audio track this build can't decode (FLAC, ALAC, MP2, DTS, TrueHD, LATM AAC, 24-bit DVD LPCM) is written without sound, `ClipReport::audio_note` says `Undecodable { reason }`, and the engine adds it to the export's warnings. Writes `<out>.partial` and renames on success; cleans up on cancel/error/panic.
- **Architecture (Spike S3)**: chose option A (~600 lines directly over `isobmff`, `h264enc`, `prores`, `aac`) because `filmcraft-export`'s `FrameRenderer` requires global `fn()` factories and pulls `symphonia` (MPL-2.0, banned by `deny.toml`).

## Engine playback, trim & commands

State in `crates/engine/src/video/`, commands in `crates/engine/src/cmd/video.rs`. Uses `VideoBackend` (`video::native::LccVideo` on native; none on wasm). Probes missing `Photo::video` on first use (`Op::SetVideoMeta`, non-undoable).

| Command | Params | Notes / Result |
|---|---|---|
| `video.get` | — | `{id, duration, fps, frameRate, width, height, codec, hasAudio, canPlayAudio, current, frame, playing, looping, trimIn, trimOut, trimmed, poster, posterSet}` |
| `video.play` | `{loop?}` | plays from `current` (or `trimIn` if at end) |
| `video.pause`, `video.togglePlay` | — | |
| `video.seek` | `{time}` | snaps to frame start inside trim; frames are the clip's own frame times when the decoder lists them (`VideoBackend::frame_times`, so a variable-rate clip steps by its real frames), else `n / fps` |
| `video.stepFrame` | `{delta?}` (default 1, max ±1,000,000) | pauses, steps frames within trim (same frame grid as `video.seek`) |
| `video.setTrim` | `{in, out?}` | `0 ≤ in < out ≤ duration`; 1 undo step (`Op::SetVideoTrim`) |
| `video.resetTrim` | — | 1 undo step if trimmed |
| `video.setPoster` | `{time \| null}` | snapped to frame; `null` = 10% default; 1 undo (`Op::SetVideoPoster`) |
| `video.captureFrame` | `{time?}` | writes `<name>-<m>m<ss>s<mmm>.jpg` next to clip, imports/stacks, 1 undo, activity row → `{id, path, time, clip}` (ungraded, M14.7) |

Position tracks `session.video.clock` (or `AudioClock` via `follow_audio_clock` / `follow_system_clock`).

## Loupe playback & GPU LUT

- `lcc_engine::video::playback::Playback::start`: worker decodes sequentially at ≤960 px, bakes `GradeLut` from `video_settings(develop)`, pushes to 8-frame bounded queue (skips frames >1 frame behind `set_target(t)`). `poll(now, slack)` drops late frames. `spawn_still` renders full-quality paused frame (`grade_frame`). UI (`crates/ui-egui/src/video_view.rs`) exposes `ui.inspect` → `loupe.source` (`video` / `video-still`).
- With `canPlayAudio`, `playback::AudioPlayback` runs an `AudioReader` feeder (~1 s ahead at `default_rate()`, stereo) and syncs clock. `video/audio_feed.rs` converts with `lcc_video::StreamResampler` (phase carried across blocks: per-block conversion made 44.1 kHz sound run 0.05 % fast on a 48 kHz device) and places each block by its time as export does (a gap is silence, an overlap is dropped, a first block after the playhead starts after it). Source rates outside 1–768 kHz are not played.
- **GPU playback**: when wgpu + Settings ▸ GPU are active (`Services::video_gpu`, `apps/app/src/video_gpu.rs`), `Playback::start_linear` hands `FramePixels::Linear { image, lut, key }` to `lcc_gpu::video_lut::VideoLut::grade` (`wgsl/video_lut.wgsl` → `Rgba8Unorm` / `Rgba8UnormSrgb`). Falls back to CPU LUT on error; GPU vs CPU ≤2 codes (`gpu_lut_matches_cpu_lut`).
- **2026-10-12 Radeon/Vulkan bench** (load avg 150–170, ≤960 px, 47 frames): H.264 1080p decode 41.6 ms / CPU LUT 24.9 ms / GPU LUT 3.5 ms; HEVC 1080p 47.2 / 29.9 / 3.9 ms; VP9 1080p 79.2 / 23.9 / 4.1 ms; AV1 1080p 130.9 / 24.0 / 3.6 ms; H.264 720p 25.4 / 20.6 / 2.8 ms; synthetic H.264 2160p 82.0 / 23.1 / 3.2 ms.

## Supported formats

| Container | Extensions | Decoded video |
|---|---|---|
| MP4 / QuickTime | `.mp4` `.m4v` `.mov` | H.264, HEVC, VP9, AV1, ProRes, DNxHD/DNxHR, APV, MPEG-1/2 (XDCAM, IMX, HDV) |
| Matroska / WebM | `.mkv` `.webm` | H.264, HEVC, VP9, AV1, ProRes, APV, MPEG-1/2 |
| MPEG-TS / M2TS | `.ts` `.m2ts` `.mts` | H.264, HEVC, MPEG-1/2 (Annex B, in-band parameter sets) |
| MPEG PS / ES | `.mpg` `.vob` `.m2v` | MPEG-1/2 |
| MXF (OP1a, OP-Atom) | `.mxf` | H.264, DNxHD/DNxHR (VC-3), ProRes, MPEG-2 (D-10/IMX, XDCAM) |

| Codec | Crate | Notes |
|---|---|---|
| H.264 | `filmcraft-h264` | 8-bit 4:2:0 progressive + interlaced (PAFF/MBAFF, woven + top-field deinterlace); High 4:2:2 / 10-bit unsupported |
| HEVC | `filmcraft-hevc` | Main, Main 10 |
| VP9 | `filmcraft-vp9` | profiles 0–3, 8/10/12-bit (`vpcC`/Matroska `Colour`) |
| AV1 | `filmcraft-av1` | ~24 ms/1080p GOP frame 1-thread, ~30 ms all-intra (50–150 fps MT) |
| ProRes | `filmcraft-prores` | 422/4444 profiles (alpha ignored) |
| DNxHD / DNxHR | `filmcraft-dnx` | incl. RGB 4:4:4 |
| APV | `filmcraft-apv` | supported |
| MPEG-1/2 | `filmcraft-mpeg2v` | linear field-interpolation deinterlace |
| VP8, MJPEG, others | — | probed only (`decodable: false`) |

Pixel aspect read from container (`pasp`, `DisplayWidth`/`DisplayHeight`, MXF aspect) else bitstream (SAR, MPEG-2 header); bilinear stretch on wider axis after decimation.

## Engine export & timelapse

- **Video export** (`crates/engine/src/export_video.rs`): `Original` copies clip; rendered formats encode movie via `lcc_pipeline::grade::grade_frame_linear` (default grade = identity skip). Options: `videoFormat` (`h264` MP4 / `prores` MOV), `videoQuality` 1–100 (default 80), `videoMaxSide` 16–8192 (0 = source). Pipeline: 1 decode thread → `ceil(cores/8)` (1–4) grade workers (H.264 uses `export_video::grade_gpu` with CPU fallback, tested by `gpu_grade_matches_cpu_grade`; ProRes uses CPU float) → encode+mux thread via 4-frame queues. Y'CbCr conversion + ProRes encoding run on grade workers; FilmCraft `threads` enabled. `set_video_hooks` + `VideoHooks` drive cancel + progress (`clip.mp4 42%`).
  - 2026-10-12 32-core Linux bench (10 s 1080p24, load 30–185): sequential CPU 243 s H.264 / 343 s ProRes → pipelined GPU H.264 45–52 s / ProRes 55 s; parallel Y'CbCr+ProRes workers (load 115–185): H.264 264 s → 75–94 s, ProRes 378 s → 180–224 s (byte-identical 38,211,291 B H.264 / 550,802,254 B ProRes).
- **Timelapse** (`export.timelapse`, `crates/engine/src/timelapse.rs`, `crates/ui-egui/src/timelapse_ui.rs`, upstream #497): `{path, ids?, fps?, size?, fit?, hold?, crossfade?, format?, quality?}`. Renders stills (8-bit sRGB) into even `size` (16–8192, default 1920×1080; `fit` black letterbox or `fill` center crop), `hold` 1–1000 (default 1), `crossfade` 0–1000, `fps` 1–120 (default 24), `h264`/`prores`, `quality` 1–100 (80), via `lcc_video_export::SequenceWriter::push_encoded` to `<path>.partial`. Silent, integer fps, native-only.

## Audio

- **Decode (`lcc-video`, native)**: `AudioReader::open(path)` → `info()`, `seek(t)`, `next_block()`, `samples_from(t)`, `read_range(start, end)` (capped at `MAX_RANGE_SECONDS`), `resample` (linear, one buffer) and `StreamResampler` (the same conversion fed in blocks, carrying its phase: what playback and export use). Aligns to first shown frame (MP4 edit lists, Matroska `CodecDelay` within 1 ms).

| Container | AAC-LC | Opus | AC-3 / E-AC-3 | MP3 | PCM |
|---|---|---|---|---|---|
| MP4 / MOV | ✅ | ✅ (`dOps`) | ✅ | ✅ | ✅ `lpcm`, `sowt`, `twos`, `in24`, `in32`, `fl32`, `fl64`, `raw ` |
| Matroska / WebM | ✅ | ✅ | AC-3 | ✅ `A_MPEG/L3` | ✅ `A_PCM/INT/LIT`, `/INT/BIG`, `/FLOAT/IEEE` |
| MPEG-TS / PS | ✅ (ADTS, no LATM) | — | ✅ | ✅ | ✅ Blu-ray/AVCHD LPCM; 16-bit DVD LPCM |
| MXF | — | — | — | — | ✅ BWF PCM, ST 331 AES3 |

PCM: 8–32-bit int + f32/f64, LE/BE, ≤`MAX_CHANNELS`, 20-bit left-justified in 3 bytes. HE-AAC plays AAC-LC core. MP3 = Layer III only (`puremp3`, panics caught per packet). Decoders: `filmcraft-aac`, `filmcraft-opus`, `filmcraft-ac3`, `puremp3`, `audio_native.rs`, `filmcraft-mxf::read_pcm`. 32 consecutive bad packets = error. Unsupported: FLAC (`claxon` uses `unsafe` `set_len`), ALAC (`symphonia` MPL-2.0), MP2, DTS, TrueHD, LATM AAC, 20/24-bit DVD LPCM. Tests: `crates/video/tests/audio.rs`, `audio_pcm.rs` (`h264-aac-720p-nps-elk.mp4`).
- **Output (`crates/audio-out` = `lcc-audio-out`, L0)**: `Output::start(rate, channels, fill)`, `output.clock()` (`AudioClock`), `CAN_PLAY`.
  - Linux/BSD: always on via `crates/audio-out/src/pulse.rs` (`pulseaudio` crate, PipeWire-compatible, no C).
  - macOS/Windows: always on via `cpal` (CoreAudio/WASAPI).
  - Other targets: opt-in `--features audio-out` (`cpal`; avoids `alsa-sys`/`libasound` on Linux by default). Verified `cargo deny check licenses`.

## Licensing rationale

Pinned `emmertex/filmcraft` rev `4b82c5a1` avoids `filmcraft-codecs` (`symphonia` MPL-2.0 banned by `deny.toml`) and adds PAFF/MBAFF H.264 + faster AV1. `lcc-video` depends directly on `filmcraft-{isobmff,matroska,mpegts,mxf,h264,hevc,vp9,av1,prores,dnx,apv,mpeg2v,bitstream,frame,color,time}` (`MIT OR Apache-2.0`, std-only + `thiserror`/`rayon`, no `unsafe`/C). `filmcraft-h264enc` is dev-only in `lcc-video`.

## Benchmarks, tests & import

- **Build/size (2026-10-12 32-core Linux)**: cold release build ~8 s (MP4+H.264/HEVC) / ~15 s (all); stripped binary 2.6 → 5.2 MB.
- **Decode oracle & speed**: BBB 1080p PSNR vs ffmpeg 38.5–38.6 dB (NPS 720p 47.3 dB; libx264 B-frame 48.9 dB). Seek 2 s into 1080p: H.264 ~0.6 s, HEVC ~0.5 s, VP9 ~0.7 s, AV1 ~3.1 s. Sequential `seq_bench` (full → 960 px): H.264 8.8 → 5.7 ms (175 fps), HEVC 10.1 → 6.7 ms (150 fps), VP9 13.6 → 11.3 ms (88 fps), AV1 27.8 → 25.2 ms (40 fps).
- **Tests**: `tests/clips.rs`, `tests/formats.rs`, `tests/corpus.rs` (`cargo xtask corpus --download`). Examples: `frame_png`, `seq_bench`.
- **Import (`lcc_engine::files::probe_video_file`)**: 1 MiB chunked content hash + SHA-1, `probe` → `Photo.video` (`VideoMeta`), `Photo.duration`, normalized Exif `YYYY-MM-DDThh:mm:ss[±hh:mm]`, GPS. Containers `lcc-video` can't decode, or that give no positive duration or frame rate, still import (`video: None`, 1×1 unless the container states a size): one conversion, `video::VideoInfo::from_probe`, decides this for import and for the first-use probe alike. A catalog never holds a zero-length clip.
- **Posters (`SourceRef::Video`, `media::video_poster`)**: `lcc_video::poster` at `lcc_video::poster_time` (the chosen `VideoMeta::poster_time`, else 10% in, inside the trim), graded via `video_settings`; cache key `media::pixels_key` includes the poster time in effect (a trim that moves the default poster is new pixels); `Op::SetVideoPoster`/`Op::SetVideoMeta` invalidate decoded sources; undecodable clips show `media::video_placeholder`.

## Grading performance

`grade_frame(&Rgb32f, &DevelopSettings, Quality)` (CPU) / `lcc_gpu::grade_frame` (GPU) with `Quality::Draft` (960 px wide) / `Quality::Full`. `video_settings` keeps only: relative WB, Light, Tone Curve, Vibrance/Saturation/HSL, Mixer/B&W, Color Grading, Profile, Treatment.

- **2026-10-12 bench** (load ~90, upper bounds): 1080p Draft CPU 440 ms / GPU 35 ms / CPU LUT 69 ms; 1080p Full 664 / 41 / 38 ms; 2160p Draft 530 / 177 / 70 ms; 2160p Full 1515 / 157 / 99 ms; 960×540 CPU LUT 13–18 ms (56–79 fps).
- **3D LUT (`lcc_pipeline::grade::GradeLut`)**: 33³ sRGB-spaced lattice (~30 ms bake) + tetrahedral interpolation (~107 ns/px 1-thread, 55 ms @ 960×540). Point-wise H/S approximation ΔE vs full pipeline: point-wise controls mean 0.34 / p99 1.26; with H/S mean 0.61 / p99 2.24. Reproduce: `cargo test --release -p lcc-gpu --test grade -- --ignored --nocapture` and `cargo test --release -p lcc-pipeline grade::tests::lut_timings -- --ignored --nocapture`.
