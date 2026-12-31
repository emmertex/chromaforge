# XMP sidecars and interchange

Catalog is source of truth; XMP sidecars mirror metadata/develop settings next to originals and ingest external edits.

## Sidecar operations & preferences

- **Naming**: `<stem>.xmp` default (`IMG_0001.CR3` → `IMG_0001.xmp`); `<file>.xmp` when `naming: "full"`. Reading looks for the preferred naming first, then the other, each as `.xmp`, `.XMP` and `.Xmp` (the full name also with the photo's extension in the other case, `sidecar_candidates`); a write finds an existing sidecar by the same list. Shared stems fall back to `<file>.xmp` (see *Shared stems*).
- **Preferences**: `library.xmpPreferences {autoWrite?, autoRead?, naming?: stem|full}` in `prefs.json`.
- **Write**: `photo.saveMetadataToFile {ids?}` (`⌘S`), or auto-write (`autoWrite: true`, writes on drag release and undo/redo; a sidecar changed on disk since the photo was last in step with it, and not read yet, is left as it is and the photo stamped as a conflict (`XmpStamp.disagrees`), as is a photo already in conflict, until Read or Save Metadata settles it; a sidecar that was deleted is written again; AI keywords and AI captions written to sidecars follow the same rule and name the photos they left alone in `fileErrors` and `leftAsIs`; a write, retried or on the writer thread, stamps the photo with the state its packet was made from; the first automatic write for a photo with no stamp looks at the sidecar there: one that states something the write would replace (keywords it has beyond the photo's are kept, so they don't count) is left and the photo stamped as a conflict; otherwise the photo is first stamped as changed-in-catalog against that file, so a write that fails shows; a write still queued when the app quits (closing the library waits up to 30 s for the queue, and quitting up to 5 s more) is lost: its photo stays changed-in-catalog and is not retried after a restart until it is edited again). Merges into existing sidecars atomically (temp, fsync, read back, rename; if another app writes the sidecar between our read and the rename, the save is refused ("it changed while the new file was being made") and the other app's file left as it is; the check is made just before the rename and compares the modification time (to the nanosecond where the volume keeps it) plus the length taken before the read, so a same-length rewrite on a volume with coarse times (FAT, a network cache) is not seen; the new file keeps the old one's permission bits and, on Linux and macOS, its extended attributes such as Finder tags and Linux POSIX ACLs, best effort; macOS ACLs, owner and hard links are not kept; a read-only sidecar stays read-only on Unix, Windows refuses to replace it), returning `{written, merged, backups}`. `folder.saveMetadata {path, background?}` processes folder tree (excluding Local-only browse, Recently Deleted, virtual copies) with activity row; `background: true` yields per-frame via `folder.metadataPump`.
- **Read**: on `library.import` (counts `sidecars`), `photo.readMetadataFromFile {ids?}` (1 undo step; falls back to embedded XMP in raw/DNG/JPEG if no sidecar; unparseable sidecar fails without falling back to embedded; never writes back even with `autoWrite` on, avoiding `lc:settings` shadowing `crs:`, #934), and `folder.readMetadata {path, background?}` (1 undo step; skips photos edited while queued into `failed`).

## Owned properties & namespaces

Namespace prefix `lc:` resolves to `xmp_namespace_uri` / `xmp_namespace_prefix` in `brand.toml` `[stable]`; legacy upstream `LC_NS` (`crates/meta/src/legacy.rs`) is also read.

| Field | XMP property |
|---|---|
| Rating 0–5; a rejected photo is written as `-1`, its stars kept in `lc:rating` (a `-1` read from another app = reject) | `xmp:Rating`, `lc:rating` |
| Colour label | `xmp:Label` (`Red`, `Yellow`, `Green`, `Blue`, `Purple`; a name the app doesn't know is left in the file on save) |
| Title / description / copyright / creator | `dc:title` / `dc:description` / `dc:rights` / `dc:creator` |
| Copyright status / usage terms / URL | `xmpRights:Marked` (`True`/`False`/absent) / `UsageTerms` / `WebStatement` |
| Keywords | `dc:subject` (every level, flat), `lr:hierarchicalSubject` (full paths, written only when some keyword has levels) |
| Capture time, GPS | `exif:DateTimeOriginal`, `photoshop:DateCreated`, `exif:GPSLatitude`/`GPSLongitude` |
| Pick / reject flag | `lc:flag` (`pick`, `reject`, `none`) |
| Location | `lc:location` (the standard `Iptc4xmpCore:Location` wins on read, so another app's edit is kept) |
| Quality and culling scores (only with `library.xmpPreferences {writeAnalysis: true}`, off by default; never in exports) | `lc:qualityScore`, `lc:qualityVerdict` (`accepted`/`pending`/`rejected`), `lc:qualitySharpness`/`Noise`/`Exposure`/`Compression` (0–100); `lc:sharpness` (0–100), `lc:clipped` (0–1), `lc:eyesOpen` (0–1), `lc:aesthetic` and `lc:aiAesthetic` (1–10), `lc:cullScore` (0–1), `lc:suggestedStars` (1–5). Read back on import and Read Metadata from File (clamped to range); the burst group and what a scan wrote onto the photo stay in the catalog. Turning the option off removes them at the next write (`lc:*` is owned) |
| Develop settings | `lc:settings` (exact JSON `DevelopSettings`; absent `process` → V1, [process-versions.md](process-versions.md)) |

Also owned on write: `photoshop:Headline`, `Iptc4xmpCore:Location`, `Iptc4xmpCore:AltTextAccessibility`, `Iptc4xmpCore:ExtDescrAccessibility`, `photoshop:CaptionWriter`/`Category`/`SupplementalCategories`, `Iptc4xmpCore:SubjectCode`, `photoshop:City`/`State`/`Country`/`AuthorsPosition`, `Iptc4xmpCore:CountryCode`, `Iptc4xmpCore:CreatorContactInfo`, and the namespaces `lcvid:*` (clip trim and poster), `lcpx:*` (pixel-filter stack) and `lcpf:*` (plug-in custom fields). `OWNED` in `crates/engine/src/sidecar.rs` is the list the save uses; no test compares it with this page, so where they differ the code is right.

## Embedded JPEG XMP

`photo.writeMetadataToImageFiles` and `photo.syncMetadataWithImageFiles` ([control-protocol.md](control-protocol.md)) write into the XMP packet of JPEG originals, by a list of their own (`OWNED` in `crates/engine/src/embedded_sync.rs`), much shorter than the sidecar's. A category owns exact properties, never a namespace; writing it removes them and states what the catalog has. Everything else in the packet stays byte for byte, and `lc:settings` never goes in.

| Category | Properties |
|---|---|
| `rating` | `xmp:Rating` (0 to 5, never `-1`) |
| `label` | `xmp:Label` (the catalog's name for the colour) |
| `pick` | `lc:flag` (`pick`, `reject`, or absent), `lc:rating` (removed) |
| `title` | `dc:title` (all languages) |
| `caption` | `dc:description` (all languages) |
| `keywords` | `dc:subject`, `lr:hierarchicalSubject` |
| `people` | `mwg-rs:Regions` |
| `creator` | `dc:creator` |
| `copyright` | `dc:rights`, `xmpRights:Marked` |
| `gps` | `exif:GPSLatitude`, `exif:GPSLongitude` (and `exif:GPSAltitude`, `exif:GPSAltitudeRef` when the position is cleared) |

- Another app's reject (`xmp:Rating` -1) is taken back only when the flag and the stars are written together.
- Exif and IPTC are not written. XMP wins over them on read, so a changed value is read back; a cleared one that they still state is not, and is reported as held.
- A file without a packet gets one after its JFIF and Exif segments.

## Merge, precedence & JPEG rereading

- **Sidecar wins** over catalog except **capture time** of a non-raw image, where valid embedded EXIF/IPTC wins; a raw's sidecar time wins over its Exif (Lightroom's Edit Capture Time writes the corrected time there) (EXIF timestamps with >3 clock components skipped, falling back to DateTimeDigitized, IFD0 DateTime, or embedded XMP). Fallback order when absent: sidecar `exif:DateTimeOriginal` → `photoshop:DateCreated` → `xmp:CreateDate` (ISO 8601; year `1983` or month `1983-04` preserved without day padding).
- **GPS**: XMP replaces embedded EXIF (MWG rule).
- **Orientation**: XMP `tiff:Orientation` projected only for integers 1–8 (valid EXIF wins).
- **Foreign `crs:` warnings**: `library.import` emits per-photo `warnings` for unsupported profiles, recalculated Upright geometry, or unmapped adjustments.
- **JPEG manual rereading**: reads first complete standard XMP APP1 before SOS/EOI within 16 MiB header span and 4,096 marker/fill steps after SOI; APP1 ≤65,533 B; no whole-file fallback, extended XMP, or inter-scan packets. Leaves JPEG and sidecar unmodified. (`photo.allMetadata` and import keep broader extraction.) Tests: `crates/engine/src/tests_xmp.rs`, `sidecar::jpeg_header_tests`.

## Auto-reading external sidecar changes

- `library.xmpPreferences {autoRead}` (**on by default**): triggers `photo.autoReadMetadata` (1 undo step, journaled) when the grid badge worker detects `changedOnDisk`, and when `folder.synchronize` runs without `readMetadata` (absent or `null`). A photo whose sidecar a Synchronize scan lists as news (saved after the photo came in or was last edited here, not the file the library last read or wrote, and saying something the library doesn't: rating, flag, label, metadata, capture time, develop settings, quality and culling scores, a clip's trim and poster) goes through the same triage by its status: `changedOnDisk` (catalog unchanged since the last sync) is read and counted in `read`; `conflict` (both changed) is kept and listed in `conflicts`; every other photo is left alone and named in `skipped` as `{id, path, why}` with `why` = `noRecord` (the library never read or wrote its sidecar, so it can't tell which side changed; Read Metadata from File takes it), `changedHere`, `inSync`, or `incomplete` (empty or cut off: an app is still writing it). `failed` is only for what went wrong.
- The app's Synchronize dialog does not run the automatic read: its "Read metadata updates from XMP sidecars" box reads every update (the sidecar wins, as Read Metadata from File), and the photos whose own unsynced changes that replaced are in the report's `replaced`. `folder.synchronize` with `readMetadata: true` is the same. One kind is left out and reported in `conflicts`: a photo in conflict whose sidecar is dated before it came in or its develop settings were last edited. A rating or title change is not dated, so a sidecar saved after that date is read even if the photo was rated later.
- Every reader of a sidecar (Read Metadata from File, `folder.readMetadata`, Synchronize's two reads) records the photo in step with the sidecar **as it was when read** (its size and time taken before the read, so a file another app saves meanwhile shows as changed at the next sync), leaves out of the command's automatic write the sidecars it read (issue #934), and reports what it could not carry over as typed `warnings` naming the photo.
- **Removed properties**: the stamp records which of these the sidecar stated when the library was last in step with it (`XmpStamp.stated`): rating, label, title, caption, copyright and its status, usage terms, web statement, creator and contact, the location and IPTC Content fields, supplemental categories, subject codes, keywords. One stated then and absent now was cleared by another app: every reader of the photo's own sidecar file clears it, and it counts as news. The stamp also names the file that stated them (`XmpStamp.stated_in`, a hash of its name), so a sidecar under the other naming scheme that appears beside it clears nothing. A property the sidecar never stated is kept, as is everything when the packet is cut off or holds more properties than are read, and embedded XMP or a service's packet clears nothing. A stamp made before format 34 records none, until the next read or write. GPS, capture time, regions, the flag and develop settings are not covered.
- **Limits of "news"**: a sidecar the library has no stamp for has only the dates to go by (a sidecar saved by another app, then a rating changed here with auto-write off, is listed and an explicit read puts the older value back; the automatic read leaves it as `noRecord`); a sidecar saved again with the same size and the same time is not seen (volumes with coarse times; a stamp made before format 34 has the time to the second); plug-in custom fields are read with a sidecar but not compared.

## Preserving existing sidecars on save

- Owned properties replaced/removed in one dedicated `rdf:Description` (stripped from other descriptions by **namespace URI**, not prefix spelling; foreign namespaces bound to `lc:`/`xmp:` stay untouched; character-ref namespace aliases handled).
- **Capture time & GPS**: written only when app holds a value (a capture time cleared in the app removes `exif:DateTimeOriginal` and `photoshop:DateCreated`); year/month-only dates go to `photoshop:DateCreated` (removing any `exif:DateTimeOriginal`); existing sidecar GPS matching within ~1 cm keeps original precision; clearing GPS removes lat/lon/alt only if sidecar still holds that position; a position moved by more than about a metre removes the sidecar's altitude, which was measured at the old one. Reused by Update DNG Preview & Metadata and Immich sidecar sync.
- **Everything else preserved byte-for-byte**: `crs:`, `xmpMM:History`, unknown namespaces, `xmp:CreatorTool`, comments, packet wrapper, padding.
- **Corrupt XMP**: copied to `<name>.xmp.bak-<date><time>` (`-1`, `-2`…, written like a sidecar: read back and folder synced, no partial copy left on failure) before overwrite; unreadable permissions fail save without touching file.
- **Limits**: keywords write both `dc:subject` (names) and `lr:hierarchicalSubject` (paths), and both are owned: a save replaces another app's keyword hierarchy with the catalog's (and removes it when no keyword of the photo has levels, since the hierarchy is written only then); `crs:` never written; Levels and Brightness exist only in `lc:settings`.

## Shared stems

Under stem naming, `Session::sidecar_naming` assigns `<stem>.xmp` to one owner per stem (raw first, then lexicographical filename); other sharing files write/read `<file>.xmp`. `library.import` ranks incoming files identically before cataloguing (#1905). Those ranks come from the catalogued photos (`StemOwners`); the folder's listing (`sidecar_owner`) adds one rule: a raw beside a file that is no raw has `<stem>.xmp`, catalogued or not, so that file (a JPEG imported without its raw) reads, writes and renames `<file>.xmp` only. Between two raws or two other files the catalogue's rank decides writes, and a read under full naming also asks the folder (raw first, then name), so those two can differ when the folder holds files the catalogue does not. An automatic read leaves as it is a sidecar that is not the file the photo was in step with and is older than it, where two files may have been its sidecar (a raw beside it, or both spellings present).

One rule (`crates/engine/src/sidecar_owner.rs`, #1588) decides whose sidecar is whose for Import → Move and Delete from Disk: names match ignoring letter case unless the spelling is exactly another listed file's; `<file>.xmp` is that file's; `<stem>.xmp` travels only with its owner (a `{seq}` rename gives no copy to the others; a rename of a raw and its JPEG together moves the JPEG first, so the raw takes it) and leaves its folder only once no file sharing the stem is left there; a folder that can't be listed never loses a sidecar. On a case-sensitive volume, reads and saves also find a sidecar spelled in another case (`img_1.xmp` beside `IMG_1.PNG`) instead of writing a second one.

## Face regions (`mwg-rs:Regions`)

Read (`http://www.metadataworkinggroup.com/schemas/regions/`, face/pet/focus/barcode) from sidecars and embedded XMP, and written to sidecars (issue #1799).
- Written: every region of the photo except unnamed `Detect Faces` boxes (description `Detected by …`), element form, `stArea` center + size normalized to the upright frame, `AppliedToDimensions` = upright pixel size; ignored faces as `mwg-rs:Type` `IgnoredFace` (read back in any case). Not in exports.
- `mwg-rs:Regions` is replaced only when the photo's list differs from the sidecar's; a list that reads the same (another app's, with its extensions or `mwg-rs:Rotation`) stays byte for byte.
- `stArea:x/y/w/h` normalized (`pixel` units divided by `mwg-rs:AppliedToDimensions`, dropped if missing); clipped to bounds; invalid/empty boxes skipped.
- `mwg-rs:Rotation` (`−π/2`, `+π/2`, `±π`) un-rotated to upright frame (mirrored orientations 2/4/5/7 taken as-is); tracks Rotate/Flip; uprighted iPhone photos (`AppliedToDimensions` swapped) rotated via `apple-fi:AngleInfoRoll` (~90 → CCW, else CW).
- Presence of `mwg-rs:Regions` (even empty) replaces photo regions on re-read, except ignored faces and unnamed detections the list has no region for (half the smaller box shared), which are kept; absence leaves existing regions intact.
- Face edits (name, ignore, add/resize/remove box, rename/merge person) auto-write like any edit; Detect Faces, background recognition and Reset All Face Data don't.

## Reading `crs:` develop fields

Read-only (`http://ns.adobe.com/camera-raw-settings/1.0/`). Skips `crs:AlreadyApplied="True"`; ignores `crs:ProcessVersion`; PV2012+ fields only (PV2010 fallback only in presets lacking PV2012). Values clamped to control specs.

| `crs:` field(s) | Control | Notes |
|---|---|---|
| `Exposure2012` | `light.exposure` | EV 1:1 |
| `Contrast2012`, `Highlights2012`, `Shadows2012`, `Whites2012`, `Blacks2012` | `light.*` | −100..100, 1:1 |
| `HDREditMode` | `hdr.enabled` | `1`/`True` vs `0`/`False` |
| `WhiteBalance` | `wb.mode` | `As Shot`, `Auto`, `Daylight`, `Cloudy`, `Shade`, `Tungsten`, `Fluorescent`, `Flash`, else custom |
| `Temperature`, `Tint` | `wb.temp`, `wb.tint` (`wb.scale: kelvin`) | Direct Kelvin/tint for DNG or `lcc_raw::spectral` cameras (#730) & presets; relative-WB raws compute mired shift from `AsShotTemperature`/`AsShotTint` (else stays As Shot + report, #510; Kelvin scales differ ~7–10% on ILCE-7M3) |
| `IncrementalTemperature`, `IncrementalTint` | `wb.temp`, `wb.tint` | −100..100 relative (or shift from `AsShotTemperature` if only `Temperature` present) |
| `Vibrance`, `Saturation` | `color.vibrance/saturation` | 1:1 |
| `Texture`, `Clarity2012`, `Dehaze` | `effects.texture/clarity/dehaze` | 1:1 |
| `Hue/Saturation/LuminanceAdjustment<Band>` | `mixer.<band>.hue/sat/lum` | Red..Magenta (8 bands) |
| `ConvertToGrayscale`, `GrayMixer<Band>` | `treatment`, `bw_mix.<band>` | |
| `ParametricShadows/Darks/Lights/Highlights`, `Parametric*Split`, `CurveRefineSaturation` | `curve.*` | |
| `ToneCurvePV2012`, `ToneCurvePV2012Red/Green/Blue` | `curve.master/red/green/blue` | 0..255 → 0..1; RGB curves applied only if master + all 3 channels present |
| `ToneCurve` (legacy) | `curve.master` | fallback if no `ToneCurvePV2012`; `ToneCurveName="Medium Contrast"` ignored |
| `SplitToning*`, `ColorGrade*` | `grading.*` | |
| `Sharpness`, `SharpenRadius/Detail/EdgeMasking` | `detail.sharpen_*` | legacy `Sharpness=25` (no `*2012`) ignored on raws |
| `LuminanceSmoothing`, `LuminanceNoiseReductionDetail/Contrast` | `detail.nr_luminance/nr_detail/nr_contrast` | |
| `ColorNoiseReduction*` | `detail.nr_color*` | |
| `PostCropVignette*`, `Grain*` | `vignette.*`, `grain.*` | Style: 1 highlight, 2 colour, 3 paint overlay |
| `LensProfileEnable`, `AutoLateralCA`, `LensManualDistortionAmount`, `Vignette*`, `Defringe*` | `optics.*` | `LensProfileEnable=1` enables (0 ignored) |
| `ShadowTint`, `Red/Green/BlueHue/Saturation` | `calibration.*` | 1:1 |
| `PerspectiveVertical/Horizontal/Rotate/Scale/Aspect/X/Y`, `PerspectiveUpright` | `geometry.*` | Upright 0..5 (off, auto, level, vertical, full, guided); `UprightTransform_*` recalculated + warned |
| `HasCrop`, `CropLeft/Top/Right/Bottom`, `CropAngle` | `crop.geometry` | normalized rect + angle |

- **Profiles (`crs:Look` / `crs:CameraProfile`)**: maps `crs:Look` (else `crs:CameraProfile`) to `profile.camera = "cal:<slug>"` (`crates/camdb/data/calibrations/`), falling back to user `.dcp` (`dcp:…`), first calibration, or app default. Presets omit camera profile. In presets (#1001), `crs:Look` maps to `profile.look` + `Amount` (`Adobe Color/Neutral/Vivid/Landscape/Portrait/Monochrome` map to built-ins; unimported/Adobe creative profiles reported in `unmapped`).
- **Apple ProRAW (`Look/Parameters/ProfileGainTableMap`)**: nonzero strength enables `profile.camera_local_tone` (0 disables); iPhone 15 Pro test luma 87/52/86 → 137/139/109 (Lightroom: 133/139/124).
- **Not mapped**: red eye, lens blur, PV2010 fields (on photos), AI features.

## Spot removal & local corrections (`crates/engine/src/crs_masks.rs`)

- **Spots (`crs:RetouchAreas`, fallback `crs:RetouchInfo`)**:

| Field | Target | Notes |
|---|---|---|
| `SpotType` | `mode` | `heal` (default) or `clone` |
| `Mask/Ellipse`, `Mask/CircularGradient`, `Mask/Paint` | circle / brush spot | `SizeX` width-fraction → long-edge size |
| `SourceX`, `OffsetY` | `source_offset` | absolute coords → offset when `SourceState` is `sourceSetExplicitly`, `sourceAutoComputed`, or absent |
| `Opacity`, `Feather` | `opacity`, `feather` | 0..1 → 0..100 |

- **Masks (`MaskGroupBasedCorrections`, `GradientBasedCorrections`, `CircularGradientBasedCorrections`, `PaintBasedCorrections`)**:

| Field | Target | Notes |
|---|---|---|
| `LocalExposure2012` | `adjust.exposure` | ×4 EV |
| `Local{Contrast,Highlights,Shadows,Whites,Blacks,Clarity}2012`, `Local{Texture,Dehaze,Temperature,Tint,Saturation,Sharpness,LuminanceNoise,Moire,Defringe,ToningSaturation}` | `adjust.*` | −1..1 → ×100 |
| `LocalHue` / `lc:LocalHueDegrees` | `adjust.hue` | `LocalHue` = degrees ÷ 34.38 (clamped −1..1); `lc:LocalHueDegrees` stores full −180..180 |
| `LocalToningHue` | `adjust.color_hue` | degrees |
| `Mask/Gradient` (`FullX/Y`, `ZeroX/Y`) | linear gradient | |
| `Mask/CircularGradient` (`Top/Left/Bottom/Right`, `Angle`, `Feather`, `Flipped`) | radial gradient | presets assume 3:2; `MaskGroupBasedCorrections` without `Version` ignores `Flipped` and halves `Feather` |
| `Mask/Paint` (`Dabs`, `Radius`, `Flow`, `CenterWeight`, `MaskValue`) | brush | `MaskValue ≤ 0` erases |
| `Mask/Image` (`MaskSubType` 1 / 2) | Subject / Sky | others reported |
| `Mask/RangeMask` (`Type` 2 / 3) | luminance / depth range | colour ranges reported |
| `MaskBlendMode` 0/1/2, `MaskInverted` | add/subtract/intersect, invert | |

Preset masks append (deduplicated) scaled by Amount; sidecar masks replace.

## Local adjustment presets (`crates/engine/src/cmd/mask_effect_files.rs`)

- Commands: `mask.importEffects`, `mask.exportEffects`, `mask.applyEffect`, `mask.saveEffect`, `mask.toolEffect` (also via `preset.import`).
- Formats: `.lrtemplate` (`type = "LocalizedAdjustmentPreset"`), `.xmp` (`crs:Local*` / `PresetType="Local"`), `.lceffect` (`{"format": "lightcraft.maskEffects", "version": 2, "effects": [...]}`), `.zip`.
- Empty presets with 3+ repeated delimiter chars (`-`, `=`, `_`, `*`, `#`, `~`, `—`, `.`) act as numbered group dividers. Unmapped sliders (`grain`, `pointColors`, `toningLuminance`) preserved in `extra`.

## Develop presets, Luminar looks & `.cube` LUTs

- **`.lcpreset`**: `{"format": "lightcraft.preset", "version": 1, "presets": [{id, name, group, settings}]}`.
- **Import (`preset.import`)**: `.lcpreset`, `.xmp` (read-only), `.lrtemplate` (Lua table), XMP-embedded photos (excl. crop/geometry/custom WB), `.zip`; PV2010 fallback if no PV2012 fields; built-ins (`crates/engine/src/presets.rs`) never overwritten.
- **Export (`preset.export`)**: `.lcpreset` only.
- **Luminar (`.lmp` XML plist / bundle, `.mplumpack` zip)**: `Develop/Light/Exposure` (±100 → ±4 EV), `Contrast/Highlights/Shadows/Whites/Blacks`, `Temperature/Tint` (>1000 Kelvin), `Saturation/Vibrance`, `Clarity`+`Structure` → `effects.clarity`, `Dehaze`, `MIPLChannelsEffect` → `mixer.*`, `Curves` → `curve.*`, `Vignette` → `vignette.amount/midpoint`, `Grain` → `grain.amount`. Scales by layer opacity; skips non-Normal blends/masked/binary plists.
- **`.cube` LUTs (`profile.import`)**: 3D LUTs on finished display-encoded colour (trilinear, `DOMAIN_MIN`/`DOMAIN_MAX`, CPU render, copied to `<library>/Profiles/`); 1D LUTs, `.dcp`, and Adobe table profiles unsupported.
