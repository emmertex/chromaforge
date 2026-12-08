# Sensor defects: hot, dead and stuck pixels, and sensor dust

> **Last updated:** 2026-12-07 · **Change:** body maps know their place on the sensor; one rule for what a photo gives a map (LR-PIX-MAP, LR-DUST-AUTO)

Chromaforge fixes two things a camera's sensor leaves on photos, and remembers both per camera body:

- **Hot, dead and stuck pixels** — single photosites that read too bright (hot: grows with exposure time and heat),
  always dark (dead) or always at full scale (stuck). Fixed automatically on the raw data, before demosaic.
- **Sensor dust** — soft, low-contrast, roughly round shadows from dust on the sensor's cover glass. Most visible on
  smooth areas (sky, walls, backdrops) at small apertures. Removed with ordinary heal spots on request
  (**Remove Dust**), or after every import.

## Hot, dead and stuck pixels

**On by default, for raw photos.** Every decode (thumbnails, previews, 1:1, export, CLI, MCP) corrects

1. the camera body's **confirmed** pixels (its map, below), and
2. the clear, isolated outliers **this photo** shows.

A corrected sample is replaced by the median of its nearest same-colour neighbours on the mosaic (Bayer, X-Trans;
per channel on linear DNGs; the 8 neighbours on monochrome data), so previews and exports match.

**Turning it off:** Edit ▸ Detail ▸ Sensor ▸ *Fix Hot and Dead Pixels*, or the develop control `sensor.pixelFix`
(0/1). It is kept in the photo's settings (and its XMP sidecar, `lc:settings`), and the photo is decoded again as the
camera recorded it.

### How one photo is judged (`crates/raw/src/defects.rs`)

On black-subtracted values (1 = white, each sample read against its own site's black level and range, the rule of
`normalized()`: a sample at the white level is exactly 1 whatever the black levels differ by), each sample is compared with
the up to 8 nearest samples of its colour:

| | condition (photo correction / map learning) |
|---|---|
| hot | above the brightest neighbour by > max(12 σ, 0.35 × their median, 0.02) / max(7 σ, 0.25 × median, 0.008) |
| stuck | hot at the clip level while the neighbours sit below 0.6 (no median term) |
| dead | neighbours lit (median > 0.08 / 0.05) and the sample below 0.15 / 0.25 of their median |

σ is the photo's own noise per colour (median absolute difference of same-colour samples along rows, read at row and
column strides that visit every phase of the CFA whatever the image size, so red and blue are always measured),
raised on texture by the neighbours' spread, so thresholds follow ISO and exposure. Then two guards keep real light:

- **Isolation:** the 8 adjacent samples are compared with the background 3–4 pixels away. A star, a catchlight, a
  glint or a small highlight lifts them (optics, low-pass filter, diffraction); a hot pixel doesn't. Two adjacent
  defects (a pair) are both accepted.
- **Context:** glints of sun on sand or water, glitter and sequins make fields of single-pixel sparkles; a candidate
  with another sample standing out by a third as much within 16 pixels is left alone.

More than 20 000 candidates in one photo (50 000 for learning) means the detector is reading the scene; nothing is
corrected or learnt from that photo.

### Camera body maps (`crates/engine/src/sensor_maps.rs`)

- **Body:** the body serial number in the file; else `file:XX`, the first two characters of the file name after any
  `_` (`_71_1377.CR3` → `file:71`). A map also records the camera model, the raw size and, when the file says it
  (Nikon's maker note, `lcc_raw::sensor_window`), the origin of the stored frame on the full sensor (`origin`; the
  coordinates are in that frame), and is used and learnt from only for files that match: a Nikon crop mode stores a
  different part of the sensor, and two modes can store the same size at different places. The origin is the stored
  frame's window, and only a window of the active area's size, or of the stored frame's size when the decoder trimmed
  the active area inside it (trailing masked columns), is read: a file whose window can't be read, or that has
  none, has an unknown origin. **An unknown origin matches by size alone**, on either side: a camera that doesn't say
  (`lcc_raw::WindowRead::NotStated`) and a map written before the field existed (no `origin` in its file, `version`
  still 1) work as they always did. **A frame that is known to be unplaceable matches no map** (`Place::Unplaced`): a
  file whose window is neither its active area's nor its stored frame's (`DoesNotMatchTheActiveArea`) or whose tag cannot be read (`Unparsed`) may be any
  crop mode, so no map is used for it, none learns from it, and it gives an unplaced map no place; the refusal is
  `unplacedFrame`, for pixels, dark frames and dust alike (`BodyMap::refusal` is the one rule). An unplaced map takes the origin of the first photo it counts (a photo
  already counted, or refused, gives it none), and from then on photos at another origin are refused with the reason
  `otherPlace`. The dust has its own origin (`dustOrigin`, dust positions are fractions of the stored frame) decided
  the same way. One map per body: a second crop mode neither uses nor adds to it, until the map is cleared; clearing
  the pixels (**Clear Hot Pixel Map**, and **Rebuild Hot Pixel Map**, which clears first) forgets the origin, so a
  rebuild re-decides the map's place from the photos it is rebuilt from. `camera.pixelMap.status` shows `origin` and
  `dustOrigin`. When the origin first becomes known the body's corrections apply to fewer photos than before, so the
  body's previews are rendered again. (The same body rule as camera profiles per body.)
- **Who learns and who only uses:** photos developed for display, AI Denoise and the commands above learn. The raw
  frames of merges and Enhance use the body's confirmed pixels and learn nothing (`RawOptions::learn`). Three-sample
  data (a merged or demosaiced file) is neither learnt from nor corrected by a body map: the map is of the sensor's
  mosaic.
- **Who repairs, and who deliberately does not:** the consumers that make a *picture* from a photo's mosaic repair it
  through `files::repair_decoded` (the one function that applies the photo's pixel switch, the body's map and the
  outlier pass): the plain development (`files::load_bytes_now`), the AI-denoised picture (`files::decode_repaired`),
  and the frames of every merge and Enhance (`files::repair_for_merge`: HDR, Panorama, Focus Stack, Pixel Shift,
  Raw Details, Super Resolution). They also read the file with the same decoder, the one chosen for the photo's camera
  (`raw_decoder::decode_with`; `lcc_merge`'s loaders take the decode as a hook, because that crate cannot call the
  engine). Readers that deliberately do **not** repair, and why: `camera.pixelMap.rebuild` / `learn` / `calibrate` and
  `photo.pixelDefects` (`cmd/sensor.rs`) feed the detector and report what the repair does, so they must see the
  uncorrected samples; DNG export (`export.rs`) and `photo.convertToDng` (`cmd/convert.rs`) write the camera's raw data
  as it is (a copy that bakes this body's learnt pixels in is not the raw any more, and the repair runs again when the
  DNG is opened); measuring readers (camera-profile calibration `camera_profiles::Pool::add`, chart profiling,
  `colour_export`, `source_report`, flat-field and vignetting calibration, the colourfit tools) measure patches,
  medians and fitted curves of the mosaic, where a handful of stuck photosites change nothing and a repair would hide
  what the measurement is of. Of these, calibration and chart profiling and the vignetting tools read with `lcc-raw`
  directly rather than the camera's chosen decoder.
- **One rule for what a photo gives a map and takes from it:** `sensor_maps::PhotoSensor` (model, raw size, origin,
  samples a pixel) and the three entries `fixes_for_photo`, `learn_pixels_from` and `learn_dark_frame` carry the
  three-sample guard, the model and size check and the origin check once; the decode, `camera.pixelMap.rebuild` /
  `learn`, `camera.pixelMap.calibrate` and `photo.pixelDefects` all go through them, and `sensor_maps::update` (dust
  and tests) takes the origin as an argument. What they did with a photo is a typed outcome (`counted`,
  `alreadyCounted`, or refused as `threeSamples`, `otherSize`, `otherPlace`, `unplacedFrame` or `tooManyCandidates`), never a bare
  "nothing".
- **Learning:** every decode records the photo's candidates once (a shot fingerprint: samples, capture time,
  exposure, ISO). A pixel found in **3 photos from 3 different 5-minute periods** is **confirmed** and from then on
  corrected on every photo of the body — including the faint ones a single photo would not touch. A burst or a
  tripod series of one scene can never confirm a highlight.
- **Growth and expiry:** sensors develop new hot pixels, so the map keeps growing. A one-off candidate not seen again
  in 300 analysed photos is dropped. A confirmed pixel is missed only in photos taken at an exposure time and ISO
  inside the range it was seen at; after `max(150, 20 × its hits)` such misses it expires (remapped by a camera
  service, or recovered). Each entry keeps the exposure and ISO range and first/last capture time.
- **Storage:** one JSON file per body in the settings folder, `<config>/sensor-maps/<body>.json`
  (`CHROMAFORGE_SENSOR_MAPS` overrides the folder). Settings, not the catalog: a sensor belongs to a camera body, not a
  library — the map survives new libraries, re-imports and removed folders, and one body shooting into several
  libraries builds one map. Damaged files are renamed `.bad` and a new map starts. No image content is stored.
- **Commands:** `camera.pixelMap.status {body?|"all", list?}`, `camera.pixelMap.rebuild {body?, ids?, clear?, wait?}`
  (reads the photos in the background, activity row *Mapping hot pixels*, oldest capture first: the lanes decode in
  parallel but the map is written in that order, so the first photo the map takes decides its place),
  `camera.pixelMap.learn`, `camera.pixelMap.clear {body}`, `photo.pixelDefects {id?}` (what a photo's decode
  corrects, read-only, and `mapRefusal` when the body's map gives it nothing: `threeSamples`, `otherSize`,
  `otherPlace`, `unplacedFrame`). The job's output counts the photos by what the map did: `counted`, `alreadyCounted` and
  `refused {reason: n}` with `refusedNotes`; a body is listed in `bodies` only when the map took a photo of it.
  Photo ▸ Develop Settings ▸ Rebuild Hot Pixel Map.

### Dark frames (`crates/raw/src/darkframe.rs`)

A raw shot with the lens cap on (and the viewfinder covered), at the exposure and ISO you use, shows every hot
pixel at once. `camera.pixelMap.calibrate {paths: [...], body?}` measures each frame and adds its hot pixels to the
body's map as confirmed (they never expire by misses; `clear` removes them). A frame goes through the same checks as
a photo: a three-sample file (a linear or merged raw), a frame of another model or raw size and a frame of another
crop mode than the map's (a different origin) are **skipped**, not added, and the result says which and why
(`{file, skipped: "threeSamples" | "otherSize" | "otherPlace" | "unplacedFrame", reason}`, and `skipped {reason: n}` in all); the first
frame an unplaced map takes gives it its place, so give the frames in the order you want that decided. It refuses a frame that isn't dark: its median sample must sit within 0.01 of the black level and at most one sample in a
hundred may be lit (above 0.03), judged on a grid over the whole frame in every channel (a linear raw lit in one
channel only is not dark).

Each frame's record is kept as `<config>/sensor-maps/dark-frames/<body>-<time>-iso<N>.json` for other tools (dark-frame
noise calibration for AI denoise can read the same figures). Format version 1 (`DarkFrame`, camelCase JSON):

| field | meaning |
|---|---|
| `version` | 1 |
| `make`, `model`, `serial` | camera, from the file |
| `sensor` `[w, h]`, `active` `[x, y, w, h]`, `cfa` | data size the hot list's coordinates are in, active area, CFA layout name |
| `iso`, `exposure` (s), `captured` (ISO 8601) | capture settings |
| `range` | white − black in stored units (to turn the normalised figures back into raw numbers) |
| `offset` `[r, g, b]` | median level above the file's black level (the true black offset) |
| `noise` `[r, g, b]` | read noise sigma (1.4826 × median absolute deviation) |
| `rowNoise`, `columnNoise` | sigma of the row and column means (green): banding |
| `hot` `[{x, y, s, kind, level}]` | samples above `offset + max(10 σ, 0.004)`, strongest first (`kind`: stuck from 0.97 up, else hot), in the part of the active area the correction reaches (3 pixels in from its edge) |

All levels are normalised: 0 = the site's black level, 1 = its white level (`range` is white − the mean black level).

## Sensor dust

**Remove Dust** (Remove panel; Photo ▸ Develop Settings ▸ Remove Dust; `spot.findDust`) on the active photo, or on a
selection in the background (activity row *Removing dust*):

1. The photo is rendered uncropped (≈1600 px) without its earlier auto-dust spots, and the dust detector
   (`crates/pipeline/src/dust.rs`) looks for small, soft, round darkenings on smooth areas, with a confidence (smooth
   surroundings, a clear dip, a round blob).
2. The camera body's **dust map** adds its spots for this photo's capture time and aperture — each re-checked on this
   photo: only where the place is smooth (never on subject detail); a spot seen only twice must show here.
3. Each spot becomes an **Even Out** spot tagged *auto dust* (a flat-field lift: the spot keeps its own pixels and
   is divided by the shadow's estimated transmission — sand grains, pebbles and grain under the shadow stay as they
   were), or a **Heal** spot when evening out would leave it more than three times further from its surroundings
   than healing (both are tried on the detection image). Healing copies other pixels in: on the real files it brought
   a pebble into a dust spot on wet sand, which is why Even Out is the default. A spot covers 2.8 sigma of the
   shadow, its soft edge included.
4. One undo step per photo. Running it again replaces the earlier auto-dust spots; a spot you move or resize becomes
   yours and stays.

In the Remove tool, auto-dust spots are outlined **amber** (the camera's known dust) or **yellow** (found in this
photo alone); with Visualize Spots on they are drawn bolder, to review them against the high-pass view.

### Dust maps per body

- Positions are kept in **sensor coordinates**: the developed area before the file's orientation and the user's
  rotation, 0..1. A portrait shot or a photo turned in Chromaforge gets its spots at the right place; crops never
  matter (spots live in the uncropped frame). The render's flips and its lens and perspective corrections are undone
  too (`Frame::out_to_source`), so a flipped or corrected photo teaches and uses the same positions as a plain one.
- **Maps learnt before that** (until 2026-12-04) took positions read off whatever render each photo was drawn as,
  mirrored by a flip and displaced by a correction, for sensor positions, and the file does not say which render. A
  map carries `dustFrame` (1: sensor positions); one without it that holds dust is **stale**: it is read and kept
  as it is (nothing is deleted), but its spots are not given to any photo and no photo is added to it. `spot.findDust`
  says `map: "stale"` with a `mapNote`, a build job lists the body in `mapIssues`, and `camera.dustMap.status` shows
  `dust.stale`. `camera.dustMap.rebuild {body}` (which clears the dust first) relearns it; `camera.dustMap.clear` also
  ends the stale state. A map with no dust yet, or one that is for another sensor size (`map: "otherSensor"`) or another
  crop mode (`map: "otherPlace"`: the same stored size at another place on the sensor, so the fractions mean other
  places; or `map: "unplacedFrame"`: the file does not say where its frame is in a way that matches it), is not stale and is
  reported on its own terms; the dust map's place (`dustOrigin`) is decided by the first
  photo it takes and forgotten when the dust is cleared.
- **Confirmed** after 3 photos over 2 different 5-minute periods within one time window.
- **Time windows:** dust moves when lenses change or the sensor cleans itself. A spot's window extends while it keeps
  being seen; a photo where the place is *testable* (smooth, bright, aperture at least as small as the widest it was
  seen at) and it is *not* there counts a miss, and 3 misses close the window. A later sighting opens a new window.
  A photo is covered by a window when it was taken between its first and last sighting (±1 hour), or after the last
  window while nothing has shown the dust gone.
- **Aperture:** each spot keeps its radius and darkening per f-number (⅓ stop). At an aperture it wasn't seen at, the
  nearest one is scaled: wider apertures blur the shadow wider and fainter (radius ∝ √(N_ref / N)).
- **Learning:** every Remove Dust teaches the map; `camera.dustMap.rebuild {body?, ids?, wait?}` (activity row *Mapping
  sensor dust*) and `camera.dustMap.learn` go through photos oldest first. `camera.dustMap.status {body?, list?}`,
  `camera.dustMap.clear {body}`.
- **Remove dust on import:** Settings ▸ Import. Off by default: a map from a few photos can still suggest spots that
  aren't there on a new card after a sensor clean, and an import should never change photos unasked. Turn it on once
  a body's map is built.

### Compared with other editors (behaviour only)

- Lightroom fixes hot pixels silently with no switch and no memory; dust is manual (Spot Removal with Visualize Spots)
  and syncing spots copies positions blindly to other photos.
- Capture One's LCC (a reference shot through a diffuser per lens and aperture) removes dust by flat-field division,
  exactly but only with a calibration shot; it also has single-pixel noise sliders.
- Chromaforge learns both maps from ordinary photos (or a dark frame), re-checks every remembered dust spot on each
  photo instead of copying it, and offers a flat-field style removal per spot.

## Limits

- Detection costs about 0.1–0.3 s per 45 MP decode on a laptop CPU, on top of a ~1.2 s decode.
- A sensor without a low-pass filter can record a very faint, very sharp star on one sample; such a star may be
  learnt as a candidate (never confirmed unless it sits in the same place in photos of different scenes).
- The AI-denoised picture (`crates/engine/src/denoise.rs`) is made from the mosaic the photo's plain development
  starts from: the photo's own **Fix Hot and Dead Pixels** and **Remove Hot Pixels** settings apply, and its name
  changes with them, with the decoder chosen for its camera and with its camera body's confirmed pixels
  (`MosaicRepair`, `sensor_maps::preview_key`), so a picture made before a pixel was confirmed is made again, in the
  background, for that body's photos only.
- **The default repair** (a photo nobody has edited: pixel repair and the outlier pass both on, as a new raw's develop
  settings have them) is defined once, `LoadOptions::fresh_raw`, and `LoadOptions::default`, `MosaicRepair::default`
  and `MergeJob::default_repair` are that. `lcc_raw::defects::MergeRepair::default` is the library's own variant for a
  merge frame loaded without the app (no body map; the detector at the correcting thresholds, no cluster growth);
  `tests_repair_defaults` pins how the two relate.
- Dust detection works on the rendered photo: very dark or very textured places can't tell (those spots are skipped).
