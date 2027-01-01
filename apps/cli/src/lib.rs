//! The command-line tool (`lcc_brand::CLI_BINARY`): the app, headless.
//!
//! ```text
//! <cli> run [--demo | --library DIR | --connect [ADDR]] [--import PATH]… CMD [key=value…]…
//! <cli> sync-folder [--library DIR | --connect [ADDR]] FOLDER
//! <cli> open-url [--library DIR | --connect [ADDR]] URL
//! <cli> mcp [--connect [ADDR]] [--demo] [--compact] [FILES/FOLDERS…]
//! <cli> render <in> -o <out> [--set control=value]… [--settings FILE.json|PRESET-FILE] [--preset ID] [--size N] [--quality Q] [--trim IN,OUT]
//! <cli> snapshot [--library DIR | --demo] [--example-machine] [--script FILE.jsonl|-] [-o OUT.png] [--size WxH] [--scale S] [FILES…]
//! <cli> merge hdr|panorama|hdr-panorama|hdr-batch|focus|pixel-shift [OPTIONS] FILES…
//! <cli> synth-merge hdr|panorama|focus -o DIR
//! <cli> denoise-serve [--model ID] [--models DIR] [--listen ADDR] [--token-env VAR] [--run-on auto|gpu|cpu]
//! <cli> genfill-mock [--port N] [--key KEY] [--fill patchmatch|mean]
//! <cli> commands [--json]
//! <cli> controls [--json]
//! <cli> calibrate [--max N] [--out DIR] FOLDERS/FILES…
//! <cli> calibrate-lightroom preset|fit|add|list|verify …
//! <cli> calibrate-chart --shot RAW --corners "x,y x,y x,y x,y" [--light L] [--shot …]… [--chart 2014|2005] [--dcp OUT] [--preview DIR]
//! <cli> compare REFERENCE TEST [--size N] [--no-align] [--diff OUT.png] [--json]
//! <cli> vignetting-calibration REFERENCE.raw [--grid N] [--smooth S] [--check B.raw] [--force] [--save MAP.json] [--save-settings PARTIAL.json] [--json]
//! <cli> camdb extract [--contributor NAME] NATIVE.dng…
//! <cli> camdb show MAKE MODEL
//! <cli> bench-cull FOLDER [--files K] [--n N] [--copy M] [--work DIR] [--json FILE]
//! <cli> bench-tiers FOLDER --out DIR [--work DIR] [--files K]
//! ```
//!
//! A library, so one program carries both: the desktop app's executable runs [`main_with`] when it
//! is started as `<cli>` (a link named so, or the Windows console launcher), and the `app-cli` binary
//! of this crate is the same tool on its own, for development and the tests.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![deny(clippy::indexing_slicing)]

mod alloc_release;
mod bench_cull;
mod bench_tiers;
mod calibrate_chart;
mod calibrate_lightroom;
mod catalog_migrate;
mod compare;
mod cull;
mod outputs;
mod quality_scan;
mod restore_cmd;
mod run_action;
mod run_opts;
mod sync_folder;
mod targets;
mod vignetting_calibration;

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use lcc_engine::Session;
use lcc_mcp::{Backend, BackendError, Headless, Remote, Server, expand_paths};
use serde_json::{Value, json};

use run_opts::RunOption;

/// `--help` text; `{cli}`, `{bin}`, `{app}` and `{P}` are filled by [`usage`].
const USAGE: &str = "\
{cli}: headless {app} (photo library + raw developer)

USAGE:
  {cli} run [OPTIONS] COMMAND [key=value | '{json}']… [COMMAND …]…
      Run one or more commands (ids from `commands`, or control-protocol methods such as
      engine.commands / ui.inspect / ui.screenshot) and print one JSON line per command:
      {\"command\", \"ok\", \"result\" | \"error\", \"ms\"}. A word without `=` starts the next
      command; values are JSON when they parse (1, true, [1,2], {…}), else strings. Exit status
      is non-zero when a command fails. Example:
        {cli} run --import ~/Photos/a.jpg develop.set control=light.exposure value=0.7 \\
            develop.auto app.export path=/tmp/a.jpg longEdge=1600
      Options:
        --demo            headless, the procedural demo library
        --library DIR     headless, open (or create) a {app} library; edits are saved
                          (@app: the library the desktop app opens)
        --import PATH     headless, import a file or folder first (repeatable)
        --connect [ADDR]  drive the running app (`{bin} --control 7980`; default 127.0.0.1:7980)
        --script FILE|-   also run JSON lines {\"command\": id, \"params\": {…}} (or {\"method\": …})
        --keep-going      continue after a failed command
        --shared-settings headless without --library: use the shared presets and profiles (the settings
                          folder's Library Store), e.g. `run --shared-settings store.gatherPresets`; quit the app first
  {cli} run-action NAME [OPTIONS] [param=value…] [ids=[…]]
      Play a saved action (actions.list) on the selection, or on `ids`; OPTIONS as for `run`.
  {cli} sync-folder [OPTIONS] FOLDER
      Synchronize a folder of the library now (folder.synchronize: import its new files, relink
      moved ones): in the running app with --connect, else headless with --library DIR (one of the
      two is needed, or nothing would be kept). A relative FOLDER is under the current one.
  {cli} open-url [OPTIONS] URL
      Follow one of {app}'s links, e.g. {scheme}://sync?path=/Photos/Trip (synchronize that
      folder); OPTIONS as for `run`.
  {cli} mcp [OPTIONS] [FILES/FOLDERS…]
      MCP server (JSON-RPC 2.0 over stdio). Headless by default: an in-process session with the
      given files imported. Options:
        --connect [ADDR]  drive a running app instead (`{bin} --control 7980`; default 127.0.0.1:7980)
        --demo            headless: start with the procedurally generated demo library
        --library DIR     headless: open (or create) a persistent {app} library; edits are saved
        --compact         list only the helper tools (every command stays reachable via run_command)
  {cli} render <IN> -o <OUT> [OPTIONS]
      Develop one file and export it (.jpg, .png, .tif, .webp, .avif, .jxl, .psd or .dng by extension) with the
      same encoder as the app's Export dialog; a video clip exports as a movie (.mp4 / .mov). Options:
        --set CONTROL=VALUE  set a develop slider, repeatable (e.g. --set light.exposure=0.5)
        --settings FILE      merge a partial develop-settings JSON file, or apply the one preset of a
                             .lcpreset (preset.export) or XMP preset
        --preset ID          apply a preset (see `commands`/presets.list)
        --size N             long edge in pixels (default: full size, cropped)
        --quality Q          JPEG/AVIF/JPEG XL quality 1..100 (default 92)
        --trim IN,OUT        video clips: export only IN..OUT seconds (OUT empty = to the end)
        --opt KEY=VALUE      any export option of `app.export`, repeatable (VALUE is JSON or a
                             string), e.g. --opt colorSpace=displayP3 --opt bitDepth=16
                             --opt percent=50 --opt shortEdge=1080 --opt ppi=300
                             --opt format=original (copy + XMP sidecar) --opt metadata=none
                             --opt preset=NAME (an export preset; the other options override it)
                             --opt conflict=skip|unique (leave an existing OUT and write nothing,
                             or add -2, -3…; default: overwrite it)
                             Options about which photos, the folder or the file name (ids, dir,
                             naming, subfolder, destinationMode, startNumber…) are refused.
                             --opt addToPhotos=true --opt photosAlbum=NAME (macOS: then add
                             the file to Apple Photos, into that album)
                             --opt metadata=custom --opt 'metadataFields=[\"copyright\",\"gps\"]'
                             (only those metadata groups; quoted for a POSIX shell and PowerShell 7.3
                             or later. Windows PowerShell 5.1: 'metadataFields=[\\\"copyright\\\",\\\"gps\\\"]',
                             cmd: \"metadataFields=[\\\"copyright\\\",\\\"gps\\\"]\". The groups: copyright
                             creator creatorContact gps placeNames titleCaption categories keywords
                             personKeywords captureTime camera exposure rating software
                             developSettings)
  {cli} snapshot [OPTIONS] [FILES/FOLDERS…]
      Run the full app UI headlessly (no window, no GPU: CPU-rasterized egui) and write PNGs.
      Options:
        --demo            the procedural demo library (default unless --library or FILES)
        --library DIR     open (or create) a {app} library
        --example-machine show a made-up computer (addresses, memory, graphics card, folders)
                          instead of this one, for pictures that get published
        --script FILE     JSON-lines control-protocol requests (docs/control-protocol.md), one
                          per line: {\"method\": \"ui.set\", \"params\": {\"view\": \"detail\"}}.
                          Replies go to stdout. `ui.screenshot` without a path writes -o (then
                          OUT-2.png, OUT-3.png…); `ui.settle {timeoutMs?, frames?}` waits for renders
                          (after running `frames` frames, 60 to a second).
                          A failed request (\"ok\": false) does not stop the script, but the exit
                          status is non-zero when any request failed. `--script -` reads
                          stdin and answers each line as it arrives (until EOF).
        -o, --output OUT  PNG path (a final screenshot is written here if the script took none)
        --size WxH        window size in points (default 1600x1000)
        --scale S         pixels per point (default 1)
  {cli} merge hdr|panorama|hdr-panorama|hdr-batch|focus|pixel-shift [OPTIONS] FILES…
      Photo Merge: writes <first>-HDR.dng / -Pano.dng / -HDR-Pano.dng / -Focus.dng / -PixelShift.dng next to the first file and
      prints the result as JSON. hdr-batch merges each bracket set among the files (photos taken
      less than a second apart at different exposures), e.g. a whole folder. Options:
        --deghost none|low|medium|high   --no-align   --bracket N (HDR panorama)
        --projection auto|spherical|cylindrical|perspective   --boundary-warp 0..100
        --auto-crop   --fill-edges   --no-auto-settings   --output-dir DIR (write the result there)
        --preview OUT.png   only render a ≤ 1024 px preview (nothing written next to the files)
        --plain   pixel-shift only: the camera's own pattern, without measuring the frame positions
      pixel-shift is registered unless --plain is given; when a series cannot be registered it is merged plainly, the
      result says why (fallback) and a note is printed.
      focus takes only --no-align, --no-auto-settings and --preview.
  {cli} synth-merge hdr|panorama|focus -o DIR
      Write synthetic merge inputs (procedural scene; bracketed DNGs, overlapping PNG views or a
      focus bracket as PNGs).
  {cli} genfill-mock [--port N] [--key KEY] [--fill patchmatch|mean]
      A local stand-in for the generative fill providers (OpenAI, Black Forest Labs and fal.ai
      request shapes) on 127.0.0.1, for testing without an account: start {app} with
      {P}_GENFILL_MOCK=http://127.0.0.1:PORT and any key. It fills holes with {app}'s own
      content-aware fill (or a flat mean); nothing leaves this computer. Default port 18510.
  {cli} denoise-serve [OPTIONS]
      Run AI Denoise tiles for {app} on other computers ({P}_DENOISE_URL=<this host>:7990 and
      {P}_DENOISE_TOKEN there; see docs/denoise.md). Serves the installed model selected in Settings,
      on this computer's graphics card when it can run it, else the CPU. Plain TCP: listen on a VPN/LAN
      address (e.g. the Tailscale IP) or firewall the port to it. Options:
        --model ID        an installed model other than the selected one
        --models DIR      the models folder (default: {P}_DENOISE_MODELS, else this user's)
        --listen ADDR     address:port to listen on (default 127.0.0.1:7990)
        --token-env VAR   environment variable holding the shared token, ≥ 16 characters
                          (default {P}_DENOISE_TOKEN)
        --run-on WHERE    auto (default), gpu or cpu
        --max-connections N   concurrent clients (default 8)
  {cli} commands [--json]   list every command id with its parameters
  {cli} controls [--json]   list every develop control id with its range
  {cli} calibrate [--max N] [--out DIR] FOLDERS/FILES…
      Fit a colour profile per camera model from raw files and their embedded camera JPEGs
      (Sony ARW, Nikon NEF/NRW, Canon CR2/CR3/CRW, Fujifilm RAF, Panasonic RW2/RWL, Olympus ORF, Pentax PEF, Samsung SRW, Minolta MRW, Epson ERF): up to N files spread over the folders (default 300; 0 = all), pooled per
      model, written as <model>.json to DIR (default: the profiles folder {app} reads,
      <config>/camera-profiles, or ${P}_CAMERA_PROFILES). Raws of a profiled model then
      take their colour from the profile and only their tone from their own JPEG.
  {cli} calibrate-lightroom preset -o FILE.xmp
      Write the baseline Lightroom preset to apply (on virtual copies) before exporting for a fit.
  {cli} calibrate-lightroom fit --raws DIR… --exports DIR… [-o OUTDIR] [--contributor NAME]
          [--lens MODEL] [--dry-run] [--base FILE [--replace-looks] [--since-process N]] [--hold-out NAME,…]
      Fit a camera's colour model and looks to Lightroom's exports of your own raws (16-bit TIFF, one export
      folder per Lightroom profile). Writes <Make>_<Model>.json (the file to send: numbers only, no images) and
      one .dcp per look for your own testing. --lens: the fit is for that lens only (Exif lens model, e.g. one
      of a phone's cameras). --dry-run pairs and reports coverage without fitting.
      --base FILE keeps that calibration's camera model and looks and fits only the other looks the exports name
      (--replace-looks refits one it has too; --since-process N adds them as entries for process N and newer only,
      so older edits keep the file's looks); --hold-out NAME,… holds out the raws whose file names contain a name.
  {cli} calibrate-lightroom add FILE [--repo DIR] [--contributor NAME] [--lens MODEL] [--replace]
      Developers: validate a contributed calibration, write it to crates/camdb/data/calibrations/ and add its
      assets/ATTRIBUTION.md row (DIR: the repository root, default .). A calibration already there for the
      same camera, lens and editor is kept unless --replace, as is a file there that does not read as one.
  {cli} calibrate-lightroom list
      The calibrations built into this binary, with their looks and held-out colour error.
  {cli} calibrate-lightroom verify --raws DIR… --exports DIR… [--report DIR] [--json] [--size N] [--max N]
      Moving from another editor: render your edited raws the way {app} imports them (their XMP sidecars, or the
      settings Lightroom embeds in its exports) and measure each against its edited export (CIEDE2000), per photo
      and per group of controls the edits used. --report writes verify.json and a ΔE00 map per photo.
  {cli} compare REFERENCE TEST [--size N] [--no-align] [--diff OUT.png] [--json]
      How far TEST is from REFERENCE: two renders of the same photo from any editor or camera (JPEG, TIFF, PNG,
      …, read through their embedded colour profiles). Lines them up, then prints CIEDE2000 (mean, median, p95,
      p99) overall, by tone band and by hue, with the lightness, saturation and hue bias. --size: long edge
      compared (default 512); --no-align: compare pixel for pixel; --diff: write a false-colour ΔE00 map.
  {cli} vignetting-calibration REFERENCE.raw [--grid N] [--smooth S] [--check B.raw] [--force] [--save MAP.json] [--save-settings PARTIAL.json] [--json]
      Measure a flat-field reference (a raw shot through a diffuser): its light fall-off in EV at the corners and
      along the radius, its optical centre, and the lens database's vignetting for the same lens, focal length and
      aperture. --check applies the map to a second reference of the same camera, lens, focal length and aperture
      (--force: of another) and reports the fall-off left; --save writes the map as JSON; --save-settings writes
      it as partial develop settings (render --settings, develop.merge) that apply it at amount 100. Neither is
      written for a photo that is not a flat field (--force keeps a borderline one). --grid: cells along the long
      side (default 96); --smooth: smoothing in cells (default 1).
  {cli} calibrate-lightroom probe -o DIR (--like RAW | --make MAKE --model MODEL) [--unique-model NAME] [--base-only]
      Write synthetic probe DNGs for a camera: colour patches spread through camera RGB, and one copy per
      slider-sweep step with that Lightroom setting embedded (applied when Lightroom imports it). Export them all
      from Lightroom as 16-bit ProPhoto TIFFs; probe_base's export can also go into `fit` with your raws.
  {cli} calibrate-lightroom probe-check --probes DIR --exports DIR [--json] [-o FILE]
      Read Lightroom's probe exports back by position: the default render's ΔE00 against {app}'s, and for each
      slider step the {app} value whose change matches Lightroom's best, next to the value the import uses.
  {cli} calibrate-chart --shot RAW --corners 'x,y x,y x,y x,y' [--light L] [--shot …]… [--chart 2014|2005]
          [--dcp OUT.dcp] [--preview DIR] [--report FILE.json] [--contributor NAME]
      Measure a camera's colour from raw shots of an X-Rite ColorChecker Classic (24 patches): one shot in
      daylight, ideally another under tungsten (--light daylight|d65|d50|shade|tungsten|KELVIN, default
      daylight). --corners: the centres of the four corner patches as fractions of the photo's width and height,
      in any order. Prints a camera database entry (TOML) and the colour error per patch before and after;
      --dcp also writes a camera profile to try at once, --preview a picture of where each patch was read.
  {cli} camdb extract [--contributor NAME] NATIVE.dng…
      Print camera database entries (TOML, for data/cameras/<maker>.toml in the camdb crate) from DNGs the
      camera wrote itself. DNGs written by Adobe software or by {app}'s own export are refused.
  {cli} camdb show MAKE MODEL
      Print the camera database entry a camera's raws use, with its provenance.
  {cli} cull [OPTIONS] [FOLDER]
      Assisted Culling: evaluate photos for face-aware subject focus, eye focus, open/closed/uncertain
      eyes, misfires, under/overexposure, documents/receipts, and burst similarity; cache reports in the
      catalog, re-evaluate thresholds (--reevaluate), stack bursts (--stack-only / --stack-bursts),
      override badges (--set-badge select|reject|clear|auto), inspect (--report), or batch-apply Pick
      Flags, Star Ratings, Color Labels, and collections (--apply-only). Name the photos one way:
      FOLDER, --scope, --collection or --ids (default: all of them; for a badge, the selected ones).
      Needs photos to look at: --library DIR, --connect [ADDR], --import PATH or --demo.
  {cli} restore [--library DIR] [--list] [--backup PATH] [--caches auto|setAside|keep] [--confirm] [--expect DIGEST]
  {cli} restore --undo [--library DIR] [--stamp S]
  {cli} restore --finish|--rollback --library DIR [--no-open]
      Put a library back as one of its backups holds it. Without --confirm it only shows the plan (every path and what is done
      to it, how the library and the backup are related, a digest of the plan) and changes nothing; with --confirm (and --expect
      DIGEST, to be sure it is the plan that was shown) it restores: what the library has is set aside under before-restore
      <time>/ (nothing is deleted), the backup's files go in, and the caches tied to photo ids are cut down to what the backup's
      catalog backs (--caches setAside sets them aside whole). --list shows the backups; --backup defaults to the newest.
      --undo undoes the newest restore, if the library has not changed since. A restore that stopped (the library will not
      open: it holds a restore.journal) is carried on with --finish or put back with --rollback. An option that does nothing
      with what was asked (--confirm with --list, --connect with --finish) is refused.
  {cli} quality-scan [OPTIONS] [FOLDER]
      Score the library's photos for technical quality (sharpness, noise, exposure, JPEG
      artifacts), store each score on the photo, map it to star ratings and Pick / Reject flags.
      Options:
        --demo            the procedural demo library
        --library DIR     the library to scan
        --import PATH     headless: import a file or folder first (repeatable)
        --connect [ADDR]  scan in the running app instead (`{bin} --control 7980`)
        --scope S         selection | view | folder | catalog (default: the whole catalog)
        --ids 1,2,3       only these photos (not with --scope or FOLDER)
        --accepted N      the score at or above which a photo is a pick (default 70)
        --rejected N      the score at or below which a photo is a reject (default 25)
        --apply-flags     write the flags the scores ask for (photos you flagged are left alone)
        --auto-flag       same as --apply-flags
        --auto-rate       write the star ratings the scores ask for (photos you rated, or the scan
                          itself rated before, are left alone)
        --overwrite-metadata
                          \"Overwrite existing\": write the ratings and flags even onto photos
                          you rated or flagged yourself
        --star-breaks a,b,c,d,e
                          the scores at which a star steps up (default 20,40,55,70,85:
                          <20 0★, 20–39 1★, 40–54 2★, 55–69 3★, 70–84 4★, ≥85 5★)
        --rescan          measure photos that carry a score already
        --weights a,b,c,d blur, noise, exposure, compression weights (default 1,1,1,1)
      Prints the summary as one JSON line ({measured, skipped, accepted, pending, rejected,
      flagged, rated, failed, photos}). `run photo.qualityScan …` does the same from a script.
  {cli} bench-cull FOLDER [--files K] [--n N] [--copy M] [--work DIR] [--json FILE]
      Time what culling a shoot costs on its own files: reading the folder (browse), the first
      screen of grid thumbnails, camera previews at loupe sizes and full size, a loupe render,
      rating, and importing N files in place (default 2000) and copying M (default 200). --files K
      samples K files of a slow folder. Libraries are made under DIR (default: the temp folder);
      nothing is written next to the photos.
  {cli} bench-tiers FOLDER --out DIR [--work DIR] [--files K]
      Time the pictures culling shows of imported raws, small to sharp: the grid thumbnail
      (whole decode against a C-RAW CR3's reduced decode), the loupe's second picture and its
      sharp render, how far they differ in colour, brightness and framing, and whether a
      revisit is served from the cache. Writes tiers.json and sample pictures under --out.
  {cli} --version | --help
";

fn usage() -> String {
    USAGE
        .replace("{cli}", CLI)
        .replace("{bin}", lcc_brand::BINARY)
        .replace("{P}", lcc_brand::ENV_PREFIX)
        .replace("{app}", APP)
        .replace("{scheme}", lcc_brand::URL_SCHEME)
}

/// The command name shown in messages and `--help`.
const CLI: &str = lcc_brand::CLI_BINARY;
const APP: &str = lcc_brand::DISPLAY_NAME;
const BIN: &str = lcc_brand::BINARY;

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

/// `--library @app`: the library the desktop app opens — the one last opened with Settings → Open
/// Library… (`settings.libraryPath` in its `ui.json`, unless `<PREFIX>_LIBRARY` is set), else the
/// default location — so a headless run (a prep run before culling) fills the same preview cache
/// the app reads.
pub const APP_LIBRARY: &str = "@app";

fn app_library_with(config: Option<std::path::PathBuf>, env_set: bool, default: Option<std::path::PathBuf>) -> Option<String> {
    let saved = config
        .filter(|_| !env_set)
        .and_then(|d| std::fs::read(d.join("ui.json")).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("settings")?.get("libraryPath")?.as_str().map(str::to_string))
        .filter(|p| !p.trim().is_empty());
    saved.or_else(|| default.map(|d| d.to_string_lossy().into_owned()))
}

/// The folder `--library` names: `@app` is the desktop app's library ([`APP_LIBRARY`]).
fn library_arg(dir: &str) -> Result<String, String> {
    if dir != APP_LIBRARY {
        return Ok(dir.to_string());
    }
    let env_set = lcc_brand::env_os("LIBRARY").is_some_and(|v| !v.is_empty());
    let found = app_library_with(lcc_engine::config::config_dir(), env_set, lcc_engine::library::default_dir())
        .ok_or_else(|| "--library @app: no home folder to find the app's library in".to_string())?;
    eprintln!("{CLI}: the app's library is {found}");
    Ok(found)
}

/// Why `--library DIR` can't be opened; for a library open in another program, how to work with
/// that one instead (issue #99).
/// Print the open library's warnings (an unlockable library, damaged settings files) on stderr:
/// stdout carries command results / MCP protocol messages only.
fn library_warnings(session: &mut Session, who: &str) {
    for w in session.take_library_warnings() {
        eprintln!("{who}: warning: {w}");
    }
    for n in session.take_notices() {
        eprintln!("{who}: warning: {}", n.english());
    }
}

fn library_error(dir: &str, e: lcc_engine::EngineError) -> String {
    match e {
        lcc_engine::EngineError::LibraryInUse(why) => format!(
            "{dir}: {why}\nTo work with the library while the app has it open, start the app with `--control PORT` and use `{CLI} mcp --connect 127.0.0.1:PORT`."
        ),
        e @ lcc_engine::EngineError::LightroomCatalog { .. } => format!(
            "{e}\nOpen a library with `--library DIR` (an empty folder makes a new one) and run `library.importLightroom` with the catalog's path."
        ),
        e => format!("{dir}: {e}"),
    }
}

/// Run the command-line tool on this process's arguments and return its exit status.
pub fn main() -> ExitCode {
    main_with(std::env::args_os().skip(1))
}

/// Run the command-line tool on `args` (without the program name) and return its exit status.
pub fn main_with(args_os: impl IntoIterator<Item = std::ffi::OsString>) -> ExitCode {
    let code = run_with(args_os);
    // diagnostics (issue #1363): an orderly end, marked and written (no-op when off)
    lcc_diag::finish();
    code
}

fn run_with(args_os: impl IntoIterator<Item = std::ffi::OsString>) -> ExitCode {
    // `--features dhat-heap`: count allocations; the profile is written when `_heap` drops
    // (<PREFIX>_DHAT_FILE, default dhat-heap.json).
    #[cfg(feature = "dhat-heap")]
    let _heap = {
        let file = lcc_brand::env("DHAT_FILE").unwrap_or_else(|| "dhat-heap.json".into());
        lcc_engine::memory::set_heap_stats(|| {
            let s = dhat::HeapStats::get();
            lcc_engine::memory::HeapUsage { current: s.curr_bytes as u64, peak: s.max_bytes as u64 }
        });
        dhat::Profiler::builder().file_name(file).build()
    };
    // The desktop packages run the app's executable as this tool: never as the app that updates itself.
    lcc_updater::mark_command_line_tool();
    alloc_release::install();
    // Warnings (a GPU render redone on the CPU, an unknown backend name) on stderr; <PREFIX>_LOG
    // or RUST_LOG picks another level (#168).
    lcc_engine::logging::install("lcc-cli");
    // first start under this name: copy the settings folder of a previous name (never moved)
    if !lcc_brand::env_is_set("NO_PREFS") {
        match lcc_brand::migrate_legacy_settings() {
            Ok(Some(from)) => log::info!("settings copied from {}", from.display()),
            Ok(None) => {}
            Err(e) => log::warn!("could not copy the previous settings folder: {e}"),
        }
    }
    // `std::env::args` panics on an argument that isn't UTF-8: refuse it with a message instead
    let mut args: Vec<String> = Vec::new();
    for (index, arg) in args_os.into_iter().enumerate() {
        match arg.into_string() {
            Ok(arg) => args.push(arg),
            Err(_) => {
                eprintln!("{CLI}: argument {} is not valid UTF-8; use a UTF-8 encoded argument", index + 1);
                return ExitCode::FAILURE;
            }
        }
    }
    // the diagnostics recorder (off unless <PREFIX>_DIAG is set), after the settings migration; not for a question
    // about the tool itself
    if !matches!(args.first().map(String::as_str), None | Some("--version" | "-V" | "version" | "--help" | "-h" | "help")) {
        lcc_engine::logging::start_diagnostics(!lcc_brand::env_is_set("NO_PREFS"));
    }
    let r = match args.first().map(String::as_str) {
        Some("run") => run(args.get(1..).unwrap_or_default()),
        Some("run-action") => run_action::to_run_args(args.get(1..).unwrap_or_default()).and_then(|a| run(&a)),
        Some("sync-folder") => sync_folder::sync_folder_args(args.get(1..).unwrap_or_default()).and_then(|a| run(&a)),
        Some("open-url") => sync_folder::open_url_args(args.get(1..).unwrap_or_default()).and_then(|a| run(&a)),
        Some("mcp") => mcp(args.get(1..).unwrap_or_default()),
        Some("render") => render(args.get(1..).unwrap_or_default()),
        Some("snapshot") => snapshot(args.get(1..).unwrap_or_default()),
        Some("bench-cull") => bench_cull::run(args.get(1..).unwrap_or_default()),
        Some("bench-tiers") => bench_tiers::run(args.get(1..).unwrap_or_default()),
        Some("cull") => cull::to_run_args(args.get(1..).unwrap_or_default()).and_then(|a| run(&a)),
        Some("restore") => restore_cmd::run(args.get(1..).unwrap_or_default()),
        Some("quality-scan") => quality_scan::to_run_args(args.get(1..).unwrap_or_default()).and_then(|a| run(&a)),
        Some("commands") => commands(args.get(1..).unwrap_or_default()),
        Some("merge") => merge(args.get(1..).unwrap_or_default()),
        Some("synth-merge") => synth_merge(args.get(1..).unwrap_or_default()),
        Some("controls") => controls(args.get(1..).unwrap_or_default()),
        Some("denoise-serve") => denoise_serve(args.get(1..).unwrap_or_default()),
        Some("genfill-mock") => genfill_mock(args.get(1..).unwrap_or_default()),
        Some("calibrate") => calibrate(args.get(1..).unwrap_or_default()),
        Some("camdb") => camdb(args.get(1..).unwrap_or_default()),
        Some("calibrate-lightroom") => calibrate_lightroom::run(args.get(1..).unwrap_or_default()),
        Some("calibrate-chart") => calibrate_chart::run(args.get(1..).unwrap_or_default()),
        Some("compare") => compare::run(args.get(1..).unwrap_or_default()),
        Some("vignetting-calibration") => vignetting_calibration::run(args.get(1..).unwrap_or_default()),
        Some("--version" | "-V" | "version") => {
            println!("{CLI} {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--help" | "-h" | "help") | None => {
            print!("{}", usage());
            Ok(())
        }
        Some(other) => Err(format!("unknown subcommand `{other}`\n\n{}", usage())),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{CLI}: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Raw files below `path` (or `path` itself), skipping hidden and NAS metadata folders.
///
/// Folders go through the engine's bounded walk ([`lcc_engine::walk::files_in_entering`]): it enters a folder reached
/// through a link once at most and stops at a depth and an entry budget. A folder of links pointing back at their
/// parents made the old recursive walk re-read the same folders exponentially often before its depth limit cut it
/// off (upstream #3643).
fn raw_files(path: &Path, out: &mut Vec<std::path::PathBuf>) {
    let by_extension = |p: &Path| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| lcc_engine::camera_profiles::CALIBRATION_EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
    };
    raws_under("calibrate", path, by_extension, out);
}

/// `path` if it is a raw, else the raws below it: the walk of both calibration commands (`is_raw` says what each
/// takes as one).
fn raws_under(command: &str, path: &Path, is_raw: impl Fn(&Path) -> bool, out: &mut Vec<std::path::PathBuf>) {
    if path.is_file() {
        if is_raw(path) {
            out.push(path.to_path_buf());
        }
        return;
    }
    // (hidden entries are left out by the walk; `@eaDir` and other NAS metadata folders and files here, folders
    // before they are listed so their entries do not use up the walk's budget)
    let nas_metadata = |p: &Path| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('@'));
    let walked = lcc_engine::walk::files_in_entering(
        path,
        None,
        lcc_engine::walk::Limits::default(),
        |p| !nas_metadata(p) && p.is_file() && is_raw(p),
        |p| !nas_metadata(p),
    );
    if walked.truncated {
        eprintln!("{command}: {} has more folders or entries than a walk looks at; the rest is left out", path.display());
    }
    out.extend(walked.files);
}

/// `camdb extract`: entries from camera-native DNGs; `camdb show`: the entry a camera resolves to.
fn camdb(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("extract") => {
            let mut contributor = None;
            let mut files = Vec::new();
            let mut i = 1;
            while i < args.len() {
                match args.get(i).map_or("", String::as_str) {
                    "--contributor" => contributor = Some(take_value(args, &mut i, "--contributor")?.to_string()),
                    a if a.starts_with("--") => return Err(format!("unknown option `{a}`")),
                    f => files.push(f.to_string()),
                }
                i += 1;
            }
            if files.is_empty() {
                return Err("camdb extract needs camera-native DNG files".into());
            }
            let mut entries = Vec::new();
            for f in &files {
                let bytes = std::fs::read(f).map_err(|e| format!("{f}: {e}"))?;
                let mut entry = lcc_camdb::extract::from_dng(&bytes).map_err(|e| format!("{f}: {e}"))?;
                entry.provenance.contributor = contributor.clone();
                entries.push(entry);
            }
            print!("{}", lcc_camdb::to_toml(&entries).map_err(|e| e.to_string())?);
            Ok(())
        }
        Some("show") => {
            let (Some(make), Some(model)) = (args.get(1), args.get(2)) else {
                return Err("camdb show needs MAKE and MODEL".into());
            };
            let entry = lcc_camdb::find(Some(make), model).ok_or_else(|| format!("no camera database entry for {make} {model}"))?;
            print!("{}", lcc_camdb::to_toml(&[entry]).map_err(|e| e.to_string())?);
            Ok(())
        }
        _ => Err("camdb needs `extract` or `show`".into()),
    }
}

fn calibrate(args: &[String]) -> Result<(), String> {
    let mut max = 300usize;
    let mut out: Option<std::path::PathBuf> = None;
    let mut inputs = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args.get(i).map_or("", String::as_str) {
            "--max" => max = take_value(args, &mut i, "--max")?.parse().map_err(|_| "--max needs a number".to_string())?,
            "--out" => out = Some(take_value(args, &mut i, "--out")?.into()),
            a if a.starts_with("--") => return Err(format!("unknown option `{a}`")),
            f => inputs.push(f.to_string()),
        }
        i += 1;
    }
    if inputs.is_empty() {
        return Err("calibrate needs folders or raw files".into());
    }
    let mut files = Vec::new();
    for input in &inputs {
        raw_files(Path::new(input), &mut files);
    }
    files.sort();
    files.dedup();
    let found = files.len();
    if max > 0 && files.len() > max {
        // spread over all folders (dates, scenes) rather than the first N
        files = (0..max).filter_map(|k| files.get(k * found / max).cloned()).collect();
    }
    eprintln!("calibrate: {} of {found} raw files", files.len());
    let dir = out.or_else(lcc_engine::camera_profiles::dir).ok_or("no profiles folder: pass --out DIR")?;
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 6);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::atomic::AtomicUsize::new(0);
    let mut pools: Vec<(usize, lcc_engine::camera_profiles::Pool)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut pools = Vec::new();
                    loop {
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(path) = files.get(index) else { break };
                        let mut pool = lcc_engine::camera_profiles::Pool::default();
                        let result = std::fs::read(path).map_err(|e| e.to_string()).and_then(|bytes| pool.add(&bytes));
                        let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        match result {
                            Ok(Some(model)) => {
                                eprintln!("[{n}/{}] {} ({model})", files.len(), path.display());
                                pools.push((index, pool));
                            }
                            Ok(None) => eprintln!("[{n}/{}] {}: skipped (no usable camera JPEG or colour)", files.len(), path.display()),
                            Err(e) => eprintln!("[{n}/{}] {}: {e}", files.len(), path.display()),
                        }
                    }
                    pools
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).flatten().collect()
    });
    // The fitting holdout and floating-point sums depend on pair order. Keep parallel decoding, but merge
    // in the sorted input order rather than worker admission/completion order.
    pools.sort_by_key(|(index, _)| *index);
    let mut pool = lcc_engine::camera_profiles::Pool::default();
    for (_, p) in pools {
        pool.merge(p);
    }
    let mut written = 0;
    for result in pool.fit(5) {
        match result {
            Ok(profile) => {
                let path = lcc_engine::camera_profiles::save(&profile, &dir)?;
                println!(
                    "{}: {} photos, {} colour pairs, hue/saturation table {}, tone curve {} → {}",
                    profile.model,
                    profile.files,
                    profile.samples,
                    profile.hue_sat.is_some(),
                    profile.tone.is_some(),
                    path.display()
                );
                written += 1;
            }
            Err(e) => eprintln!("calibrate: {e}"),
        }
    }
    for (model, n) in pool.files() {
        if n < 5 {
            eprintln!("calibrate: {model}: only {n} usable photo(s), at least 5 needed");
        }
    }
    if written == 0 {
        return Err("no profile written".into());
    }
    Ok(())
}

fn mcp(args: &[String]) -> Result<(), String> {
    let mut connect: Option<String> = None;
    let mut demo = false;
    let mut library: Option<String> = None;
    let mut compact = false;
    let mut files = Vec::new();
    let mut i = 0;
    while i < args.len() {
        // `--connect [ADDR]`, read as `run` reads it (#1178)
        if let Some(addr) = run_opts::connect_option(args, &mut i)? {
            connect = Some(addr);
            i += 1;
            continue;
        }
        match args.get(i).map_or("", String::as_str) {
            "--headless" => connect = None,
            "--demo" => demo = true,
            "--compact" => compact = true,
            "--library" => library = Some(library_arg(take_value(args, &mut i, "--library")?)?),
            a if a.starts_with("--") => return Err(format!("unknown option `{a}`")),
            f => files.push(f.to_string()),
        }
        i += 1;
    }
    let backend: Box<dyn Backend> = match connect {
        Some(addr) => {
            if !files.is_empty() || demo || library.is_some() {
                return Err("FILES, --demo and --library apply to headless mode only (import through the `import` tool instead)".into());
            }
            match Remote::connect(&addr) {
                Ok(r) => {
                    eprintln!("{CLI} mcp: connected to {APP} at {addr}");
                    Box::new(r)
                }
                Err(e) => {
                    eprintln!("{CLI} mcp: {APP} is not reachable at {addr} yet ({e}); will retry on each call");
                    Box::new(Remote::lazy(&addr))
                }
            }
        }
        None => {
            let mut h = match &library {
                Some(dir) => {
                    let mut h = Headless::default();
                    // the presets and profiles every library shares (the settings folder's Library Store)
                    h.session.use_default_app_store();
                    catalog_migrate::migrate_with_progress(dir)?;
                    let r = h.session.open_library(dir, demo).map_err(|e| library_error(dir, e))?;
                    eprintln!("{CLI} mcp: opened library {dir} ({r:?})");
                    library_warnings(&mut h.session, &format!("{CLI} mcp"));
                    h
                }
                None if demo => Headless::demo(),
                None => Headless::default(),
            };
            if !files.is_empty() {
                let paths = expand_paths(&files);
                // A folder with no photos yet still serves (photos come later through `import`);
                // `library.import` refuses an empty list, which would end the server before it starts
                // (adapted from upstream #4538).
                if paths.is_empty() {
                    eprintln!("{CLI} mcp: no photos found in {}; nothing imported", files.join(", "));
                } else {
                    let r = h.session.execute("library.import", &json!({"paths": paths})).map_err(|e| e.to_string())?;
                    eprintln!("{CLI} mcp: imported {} photo(s)", r.get("imported").and_then(Value::as_array).map_or(0, Vec::len));
                }
            }
            Box::new(h)
        }
    };
    eprintln!("{CLI} mcp: serving MCP on stdio ({})", backend.describe());
    let mut server = Server::new(backend).with_command_tools(!compact);
    server.serve_stdio(std::io::stdout()).map_err(|e| e.to_string())
}

fn merge(args: &[String]) -> Result<(), String> {
    let cmd = match args.first().map(String::as_str) {
        Some("hdr") => "merge.hdr",
        Some("panorama" | "pano") => "merge.panorama",
        Some("hdr-panorama") => "merge.hdrPanorama",
        Some("hdr-batch") => "merge.hdrBatch",
        Some("focus" | "focus-stack") => "merge.focusStack",
        Some("pixel-shift" | "pixelshift") => "merge.pixelShift",
        _ => return Err("merge: expected hdr, panorama, hdr-panorama, hdr-batch, focus or pixel-shift".into()),
    };
    let mut p = serde_json::Map::new();
    let mut files = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args.get(i).map_or("", String::as_str) {
            "--deghost" => {
                p.insert("deghost".into(), json!(take_value(args, &mut i, "--deghost")?));
            }
            "--no-align" => {
                p.insert("align".into(), json!(false));
            }
            "--bracket" => {
                p.insert("bracket".into(), json!(take_value(args, &mut i, "--bracket")?.parse::<u64>().map_err(|e| e.to_string())?));
            }
            "--projection" => {
                p.insert("projection".into(), json!(take_value(args, &mut i, "--projection")?));
            }
            "--boundary-warp" => {
                p.insert("boundaryWarp".into(), json!(finite_number("--boundary-warp", take_value(args, &mut i, "--boundary-warp")?)?));
            }
            "--auto-crop" => {
                p.insert("autoCrop".into(), json!(true));
            }
            "--fill-edges" => {
                p.insert("fillEdges".into(), json!(true));
            }
            "--output-dir" => {
                p.insert("outputDir".into(), json!(take_value(args, &mut i, "--output-dir")?));
            }
            "--no-auto-settings" => {
                p.insert("autoSettings".into(), json!(false));
            }
            "--plain" => {
                if cmd != "merge.pixelShift" {
                    return Err("--plain is for pixel-shift merges".into());
                }
                p.insert("method".into(), json!("plain"));
            }
            "--preview" => {
                p.insert("preview".into(), json!(true));
                p.insert("previewPath".into(), json!(take_value(args, &mut i, "--preview")?));
                p.insert("showOverlay".into(), json!(true));
            }
            a if a.starts_with("--") => return Err(format!("unknown option `{a}`")),
            f => files.push(f.to_string()),
        }
        i += 1;
    }
    let mut s = Session::new().with_fs().with_default_denoise_models().with_default_genfill().with_system_clock().with_default_connections();
    let paths = expand_paths(&files);
    let r = s.execute("library.import", &json!({"paths": paths})).map_err(|e| e.to_string())?;
    let mut ids: Vec<u64> = r.get("imported").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
    // keep the command line's order
    ids.sort_by_key(|id| {
        paths.iter().position(|f| {
            s.catalog
                .photo(lcc_engine::catalog::PhotoId(*id))
                .is_some_and(|ph| matches!(&ph.source, lcc_engine::catalog::Source::File { path } if path == f))
        })
    });
    p.insert("ids".into(), json!(ids));
    let t0 = std::time::Instant::now();
    let mut out = s.execute(cmd, &Value::Object(p)).map_err(|e| e.to_string())?;
    crate::set_key(&mut out, "seconds", json!(t0.elapsed().as_secs_f64()));
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    // a pixel-shift merge that was not registered when it was asked to be says why
    if let Some(why) = out.get("fallback").and_then(|f| f.get("message")).and_then(Value::as_str) {
        eprintln!("{CLI} merge: pixel shift merged without registration: {why}");
    }
    Ok(())
}

fn synth_merge(args: &[String]) -> Result<(), String> {
    let kind = args.first().map(String::as_str).unwrap_or("");
    let mut dir = None;
    let mut i = 1;
    while i < args.len() {
        match args.get(i).map_or("", String::as_str) {
            "-o" | "--output" => dir = Some(take_value(args, &mut i, "-o")?.to_string()),
            a => return Err(format!("unknown option `{a}`")),
        }
        i += 1;
    }
    let dir = dir.ok_or("synth-merge needs -o DIR")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut written = Vec::new();
    match kind {
        "hdr" => {
            for (k, b) in lcc_merge::synth::bracket_dngs(1800, 1200, &[-2.0, 0.0, 2.0]).map_err(|e| e.to_string())?.into_iter().enumerate() {
                let p = Path::new(&dir).join(format!("bracket-{k}.dng"));
                std::fs::write(&p, b).map_err(|e| e.to_string())?;
                written.push(p);
            }
        }
        "panorama" | "pano" => {
            for (k, v) in
                lcc_merge::synth::pano_views(1200, 900, 1000.0, &[-50.0, -25.0, 0.0, 25.0, 50.0]).map_err(|e| e.to_string())?.into_iter().enumerate()
            {
                let p = Path::new(&dir).join(format!("view-{k}.png"));
                let img = v.to_srgb8();
                let png =
                    lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).map_err(|e| e.to_string())?;
                std::fs::write(&p, png).map_err(|e| e.to_string())?;
                written.push(p);
            }
        }
        "focus" | "focus-stack" => {
            let (_, frames) = lcc_merge::synth::focus_bracket(1800, 1200, 8).map_err(|e| e.to_string())?;
            for (k, v) in frames.into_iter().enumerate() {
                let p = Path::new(&dir).join(format!("focus-{k}.png"));
                let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&v.to_srgb8()), &lcc_codecs::EncodeMeta::default())
                    .map_err(|e| e.to_string())?;
                std::fs::write(&p, png).map_err(|e| e.to_string())?;
                written.push(p);
            }
        }
        _ => return Err("synth-merge: expected hdr, panorama or focus".into()),
    }
    for p in written {
        println!("{}", p.display());
    }
    Ok(())
}

/// One step of `<cli> run`: a command id (or control-protocol method) and its params.
#[derive(Debug, PartialEq)]
struct Step {
    id: String,
    params: Value,
}

/// Parse `CMD [key=value | {json}]… CMD …` into steps. A token without `=` that doesn't start
/// with `{` begins a new command; values are JSON when they parse, else strings.
fn parse_steps(tokens: &[String]) -> Result<Vec<Step>, String> {
    let mut steps: Vec<Step> = Vec::new();
    for t in tokens {
        if t.starts_with('{') {
            let v: Value = serde_json::from_str(t).map_err(|e| format!("bad JSON params `{t}`: {e}"))?;
            let step = steps.last_mut().ok_or_else(|| format!("params `{t}` before any command"))?;
            match (step.params.as_object_mut(), v) {
                (Some(o), Value::Object(m)) => o.extend(m),
                _ => return Err(format!("params `{t}` must be a JSON object")),
            }
        } else if let Some((k, v)) = t.split_once('=') {
            let step = steps.last_mut().ok_or_else(|| format!("param `{t}` before any command"))?;
            let v = serde_json::from_str(v).unwrap_or_else(|_| json!(v));
            crate::set_key(&mut step.params, k.trim(), v);
        } else {
            steps.push(Step { id: t.clone(), params: json!({}) });
        }
    }
    Ok(steps)
}

/// Run one step: control-protocol methods (`ui.*`, `engine.*`) directly, everything else as a
/// command through `engine.execute`.
fn run_step(b: &mut dyn Backend, s: &Step) -> Result<Value, BackendError> {
    let direct = s.id.starts_with("ui.") || s.id.starts_with("engine.") || s.id == "app.quit";
    if direct { b.call_typed(&s.id, s.params.clone()) } else { b.call_typed("engine.execute", json!({"command": s.id, "params": s.params})) }
}

fn run(args: &[String]) -> Result<(), String> {
    let mut connect: Option<String> = None;
    let mut demo = false;
    let mut library: Option<String> = None;
    let mut imports = Vec::new();
    let mut script: Option<String> = None;
    let mut keep_going = false;
    let mut shared_settings = false;
    let mut i = 0;
    while i < args.len() && args.get(i).is_some_and(|a| a.starts_with("--")) {
        let word = args.get(i).map_or("", String::as_str);
        if word == "--" {
            i += 1;
            break;
        }
        match run_opts::run_option(args, &mut i)? {
            Some(RunOption::Connect(addr)) => connect = Some(addr),
            Some(RunOption::Demo) => demo = true,
            Some(RunOption::Library(dir)) => library = Some(library_arg(&dir)?),
            Some(RunOption::Import(path)) => imports.push(path),
            Some(RunOption::Script(path)) => script = Some(path),
            Some(RunOption::KeepGoing) => keep_going = true,
            Some(RunOption::SharedSettings) => shared_settings = true,
            None => return Err(format!("unknown option `{word}`")),
        }
        i += 1;
    }
    let mut steps = parse_steps(args.get(i..).unwrap_or_default())?;
    if let Some(path) = &script {
        let text = if path == "-" {
            let mut s = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut s).map_err(|e| e.to_string())?;
            s
        } else {
            std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?
        };
        // Windows PowerShell 5.1 writes a UTF-8 BOM; it is not part of the first JSON line.
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty() && !l.trim_start().starts_with('#')) {
            let v: Value = serde_json::from_str(line).map_err(|e| format!("{path}:{}: {e}", n + 1))?;
            // `{"command": id, "params": …}` or a control request `{"method": m, "params": …}`
            let id = v
                .get("command")
                .or(v.get("method"))
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{path}:{}: needs `command` or `method`", n + 1))?;
            // a `params` that isn't an object is a mistake in the script: refuse it before any command runs
            let params = match v.get("params") {
                None | Some(Value::Null) => json!({}),
                Some(Value::Object(params)) => Value::Object(params.clone()),
                Some(_) => return Err(format!("{path}:{}: `params` must be a JSON object", n + 1)),
            };
            steps.push(Step { id: id.to_string(), params });
        }
    }
    if steps.is_empty() {
        return Err(format!("run: no command given (see `{CLI} commands`)"));
    }
    let mut backend: Box<dyn Backend> = match connect {
        Some(addr) => {
            if demo || library.is_some() || !imports.is_empty() || shared_settings {
                return Err("--demo, --library, --shared-settings and --import apply to headless mode only".into());
            }
            Box::new(Remote::connect(&addr).map_err(|e| match e.kind() {
                std::io::ErrorKind::PermissionDenied => format!("{APP} at {addr} refused the connection: {e}"),
                _ => format!("{APP} is not reachable at {addr} ({e}); start it with `{BIN} --control {}`", connect_port(&addr)),
            })?)
        }
        None => {
            let mut h = match &library {
                Some(dir) => {
                    let mut h = Headless::default();
                    h.session.use_default_app_store();
                    catalog_migrate::migrate_with_progress(dir)?;
                    h.session.open_library(dir, demo).map_err(|e| library_error(dir, e))?;
                    library_warnings(&mut h.session, "lcc-cli");
                    h
                }
                None if demo => Headless::demo(),
                None if shared_settings => {
                    // the shared presets and profiles without a library (`store.*`, presets)
                    let mut h = Headless::default();
                    h.session.use_default_app_store();
                    library_warnings(&mut h.session, "lcc-cli");
                    h
                }
                None => Headless::default(),
            };
            if !imports.is_empty() {
                let paths = expand_paths(&imports);
                let r = h.session.execute("library.import", &json!({"paths": paths})).map_err(|e| e.to_string())?;
                // what follows acts on the imported photos (already-known files are reported as duplicates)
                let mut ids: Vec<Value> = r.get("imported").and_then(Value::as_array).cloned().unwrap_or_default();
                ids.extend(
                    r.get("duplicates")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|d| d.get("existing").filter(|v| v.is_u64()).cloned()),
                );
                if let Some(first) = ids.first().cloned() {
                    h.session.execute("library.select", &json!({"ids": ids, "active": first})).map_err(|e| e.to_string())?;
                }
            }
            // the user at a shell may name the program Edit In starts; `mcp` may not
            h.trusted = true;
            Box::new(h)
        }
    };
    let mut out = std::io::stdout().lock();
    let mut failed = 0;
    for s in &steps {
        let t = std::time::Instant::now();
        let line = match run_step(backend.as_mut(), s) {
            Ok(r) => json!({"command": s.id, "ok": true, "result": r, "ms": (t.elapsed().as_secs_f64() * 1e4).round() / 10.0}),
            Err(e) => {
                failed += 1;
                let mut line = json!({"command": s.id, "ok": false, "error": e.message});
                lcc_engine::add_error_fields(&mut line, e.kind.as_deref(), e.data.as_ref());
                line
            }
        };
        writeln!(out, "{line}").map_err(|e| e.to_string())?;
        for warning in backend.take_warnings() {
            eprintln!("lcc-cli: warning: {warning}");
        }
        if failed > 0 && !keep_going {
            break;
        }
    }
    drop(backend); // a library session is flushed here
    if failed > 0 { Err(format!("{failed} command(s) failed")) } else { Ok(()) }
}

/// Sets `key` on a JSON object without `IndexMut` (which panics on a non-object). A `null` becomes an object first,
/// as `value[key] = …` would make it; any other value is left as it is.
pub(crate) fn set_key(value: &mut Value, key: impl Into<String>, field: Value) {
    if value.is_null() {
        *value = Value::Object(serde_json::Map::new());
    }
    if let Some(o) = value.as_object_mut() {
        o.insert(key.into(), field);
    }
}

/// `v` as a finite number. `nan` and `inf` read as numbers, but in a command's JSON params they become `null`, which
/// means "the default": the run would go ahead with a value nobody gave.
pub(crate) fn finite_number(flag: &str, v: &str) -> Result<f64, String> {
    v.trim().parse::<f64>().ok().filter(|n| n.is_finite()).ok_or_else(|| format!("{flag}: `{v}` is not a number"))
}

fn take_value<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    *i += 1;
    args.get(*i).map(String::as_str).ok_or_else(|| format!("{flag} needs a value"))
}

/// The port an `--connect` address names, for the recovery hint. The whole address when it has
/// no port, so a hint is never built from a guess.
fn connect_port(addr: &str) -> &str {
    addr.rsplit_once(':').map_or(addr, |(_, port)| port)
}

/// What `render --settings FILE` applies: a partial develop-settings object, or the one preset of
/// a preset file (`.lcpreset` from `preset.export`, XMP), applied as the app applies it. Merging a
/// `.lcpreset` as settings dropped its wrapper and applied nothing (#1730).
enum SettingsFile {
    Partial(Value),
    Preset(lcc_engine::develop::Preset),
}

fn read_settings(p: &str) -> Result<SettingsFile, String> {
    use lcc_engine::presets::{LCPRESET_EXT, parse_preset_file};
    let bytes = std::fs::read(p).map_err(|e| format!("{p}: {e}"))?;
    let ext = Path::new(p).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    // Windows text editors and PowerShell can put a UTF-8 BOM before the settings object.
    let json = serde_json::from_slice::<Value>(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes));
    // a settings object never has a top-level `presets` or `settings` key; a preset file always does
    let preset_file =
        ext == LCPRESET_EXT || ext == "xmp" || json.as_ref().is_ok_and(|v| v.is_array() || v.get("presets").is_some() || v.get("settings").is_some());
    if preset_file {
        let mut list = parse_preset_file(p, &bytes).map_err(|e| format!("{p}: {e}"))?;
        return match (list.pop(), list.len()) {
            (Some(preset), 0) => Ok(SettingsFile::Preset(preset)),
            (None, _) => Err(format!("{p}: no presets in this file")),
            (Some(_), n) => Err(format!("{p}: {} presets in this file; --settings applies one, export it on its own", n + 1)),
        };
    }
    match json.map_err(|e| format!("{p}: {e}"))? {
        v @ Value::Object(_) => Ok(SettingsFile::Partial(v)),
        _ => Err(format!("{p}: not a develop-settings object or a preset file")),
    }
}

/// Why `library.import` (report `r`) gave no photo for `input`: a file still being copied, else the reason it gives
/// for the file, else what it did instead (a skipped file, say), so a render that fails says what to fix rather than
/// only that it failed.
fn not_imported(input: &str, r: &Value) -> String {
    if r["still_copying"].as_array().is_some_and(|a| !a.is_empty()) {
        return format!("{input}: still being copied, try again shortly");
    }
    let reason = r["failed"].as_array().and_then(|f| f.iter().find_map(|e| e.get(1).and_then(Value::as_str)));
    match reason {
        Some(why) => format!("{input}: not imported: {why}"),
        None => format!("{input}: not a readable photo (the import added nothing: {r})"),
    }
}

/// The `app.export` targets `render` takes: `preset` starts from an export preset. Every other target says which
/// photos or where to, and `render` writes its one input to `-o`.
const RENDER_TAKES_TARGETS: &[&str] = &["preset"];

/// Whether `render --opt key=…` has no use for `key`: a target that is not [`RENDER_TAKES_TARGETS`], or one of the
/// options that choose a batch's folder and file names ([`PLACEMENT_PARAMS`](lcc_engine::export::PLACEMENT_PARAMS)).
/// Both come from the engine's own lists, so an option or target the engine gains is refused or taken by rule, not
/// by a copy that drifts: a picture option is taken, a new target or placement option is refused.
fn render_cannot_take(key: &str) -> bool {
    use lcc_engine::export::{PLACEMENT_PARAMS, TARGET_PARAMS};
    (TARGET_PARAMS.contains(&key) && !RENDER_TAKES_TARGETS.contains(&key)) || PLACEMENT_PARAMS.contains(&key)
}

/// The export options of `render … -o output` from `given` (`--size`, `--quality`, `--opt`): an export preset
/// (`preset=NAME`) is expanded under them, the format follows `output`'s extension when neither names one, an
/// existing `output` is replaced unless `conflict` is given on the command line (a preset saved from the Export
/// dialog carries its own, usually Add number, which does not decide here), and a movie name's extension picks the
/// movie format over a preset's unless `videoFormat` is given.
fn render_options(s: &Session, given: Value, output: &str) -> Result<lcc_engine::export::ExportOptions, String> {
    use lcc_engine::export::{ExportOptions, ExtensionPick};
    let mut p = given;
    // (the preset's format is checked against the file written)
    crate::set_key(&mut p, "path", json!(output));
    let own_video_format = p.get("videoFormat").is_some_and(|v| !v.is_null());
    // given before the preset is expanded, so it beats the preset's: `render … -o out.jpg` replaces `out.jpg` every time
    if p.get("conflict").is_none_or(Value::is_null) {
        crate::set_key(&mut p, "conflict", json!("overwrite"));
    }
    let mut p = s.export_params(&p)?;
    let pick = ExtensionPick::of(output);
    if p.get("format").is_none_or(Value::is_null) {
        match pick {
            // given before validating, so `bitDepth` is checked against the format written (issue #1952)
            Some(ExtensionPick::Still(f)) => crate::set_key(&mut p, "format", json!(f.name())),
            // a movie (.mp4 / .mov): a video clip exports as one; the format stays a rendered one
            Some(ExtensionPick::Movie(_)) => {}
            None => return Err(ExtensionPick::refusal(output, "--opt format=…")),
        }
    }
    if p.get("quality").is_none_or(Value::is_null) {
        crate::set_key(&mut p, "quality", json!(92));
    }
    let mut o = ExportOptions::from_params(&p).map_err(|e| e.to_string())?;
    if let Some(ExtensionPick::Movie(v)) = pick.filter(|_| !own_video_format) {
        o.video_format = v;
    }
    Ok(o)
}

/// A name that says what the file is not: a movie name for a still photo, or a still picture's name for a video clip
/// written as a movie, is refused before anything is written.
fn render_name_fits(input: &str, output: &str, clip: bool, o: &lcc_engine::export::ExportOptions) -> Result<(), String> {
    use lcc_engine::export::ExtensionPick;
    match ExtensionPick::of(output) {
        Some(ExtensionPick::Movie(_)) if !clip => {
            Err(format!("render: {output} is a movie name, but {input} is a still photo (use .jpg .png .tif …)"))
        }
        Some(ExtensionPick::Still(_)) if clip && o.format.is_rendered() => {
            Err(format!("render: {input} is a video clip, which is written as a movie: use .mp4 or .mov, not {output}"))
        }
        _ => Ok(()),
    }
}

fn render(args: &[String]) -> Result<(), String> {
    let mut input = None;
    let mut output = None;
    let mut values = serde_json::Map::new();
    let mut settings = None;
    let mut preset = None;
    let mut size: Option<u64> = None;
    let mut quality: Option<u8> = None;
    let mut opts = serde_json::Map::new();
    let mut trim: Option<Value> = None;
    let mut i = 0;
    while i < args.len() {
        match args.get(i).map_or("", String::as_str) {
            "--trim" => {
                let v = take_value(args, &mut i, "--trim")?;
                let (a, b) = v.split_once(',').ok_or_else(|| format!("--trim expects IN,OUT seconds (OUT may be empty = end), got `{v}`"))?;
                let num =
                    |x: &str| x.trim().parse::<f64>().ok().filter(|t| t.is_finite()).ok_or_else(|| format!("--trim: `{x}` is not a time in seconds"));
                let mut t = json!({"in": num(a)?});
                if !b.trim().is_empty() {
                    crate::set_key(&mut t, "out", json!(num(b)?));
                }
                trim = Some(t);
            }
            "-o" | "--output" => output = Some(take_value(args, &mut i, "-o")?.to_string()),
            "--set" => {
                let kv = take_value(args, &mut i, "--set")?;
                let (k, v) = kv.split_once('=').ok_or_else(|| format!("--set expects control=value, got `{kv}`"))?;
                let v: f64 =
                    v.trim().parse().ok().filter(|n: &f64| n.is_finite()).ok_or_else(|| format!("--set {k}: `{v}` is not a finite number"))?;
                values.insert(k.trim().to_string(), json!(v));
            }
            "--settings" => settings = Some(read_settings(take_value(args, &mut i, "--settings")?)?),
            "--preset" => preset = Some(take_value(args, &mut i, "--preset")?.to_string()),
            "--size" => size = Some(take_value(args, &mut i, "--size")?.parse().map_err(|_| "--size expects a number")?),
            "--quality" => quality = Some(take_value(args, &mut i, "--quality")?.parse().map_err(|_| "--quality expects 1..100")?),
            "--opt" => {
                let kv = take_value(args, &mut i, "--opt")?;
                let (k, v) = kv.split_once('=').ok_or_else(|| format!("--opt expects key=value, got `{kv}`"))?;
                if render_cannot_take(k.trim()) {
                    return Err(format!("--opt {}: render writes its one input to -o OUTPUT and has no use for it", k.trim()));
                }
                opts.insert(k.trim().to_string(), serde_json::from_str(v).unwrap_or_else(|_| json!(v)));
            }
            a if a.starts_with('-') => return Err(format!("unknown option `{a}`")),
            f if input.is_none() => input = Some(f.to_string()),
            f => return Err(format!("unexpected argument `{f}`")),
        }
        i += 1;
    }
    let input = input.ok_or("render: missing input file")?;
    let output = output.ok_or("render: missing -o OUTPUT")?;
    let mut s = Session::new().with_fs().with_default_denoise_models().with_default_genfill().with_system_clock().with_default_connections();
    let abs = expand_paths(std::slice::from_ref(&input));
    let r = s.execute("library.import", &json!({"paths": abs})).map_err(|e| e.to_string())?;
    let id = r.get("imported").and_then(|a| a.get(0)).and_then(Value::as_u64).ok_or_else(|| not_imported(&input, &r))?;
    let run = |s: &mut Session, cmd: &str, p: Value| s.execute(cmd, &p).map(|_| ()).map_err(|e| e.to_string());
    run(&mut s, "library.select", json!({"ids": [id], "active": id}))?;
    if let Some(p) = preset {
        run(&mut s, "preset.apply", json!({"id": p}))?;
    }
    match settings {
        Some(SettingsFile::Partial(st)) => run(&mut s, "develop.merge", json!({"settings": st}))?,
        Some(SettingsFile::Preset(mut p)) => {
            p.id = "cli.settings".into();
            s.presets.push(p);
            run(&mut s, "preset.apply", json!({"id": "cli.settings"}))?;
        }
        None => {}
    }
    if !values.is_empty() {
        run(&mut s, "develop.set", json!({"values": values}))?;
    }
    if let Some(t) = trim {
        run(&mut s, "video.setTrim", t).map_err(|e| format!("--trim: {e}"))?;
    }
    use lcc_engine::export::{BatchStop, Destination, prepare_batch, run_batch_outcome};
    let mut p = json!({});
    if let Some(q) = quality {
        crate::set_key(&mut p, "quality", json!(q));
    }
    if let Some(n) = size {
        crate::set_key(&mut p, "longEdge", json!(n));
    }
    for (k, v) in opts {
        crate::set_key(&mut p, k, v);
    }
    let o = render_options(&s, p, &output)?;
    let id = lcc_engine::catalog::PhotoId(id);
    render_name_fits(&input, &output, s.catalog.photo(id).is_some_and(|p| lcc_engine::export::is_video_clip(p)), &o)?;
    // Add to Apple Photos: refused before anything is written when it can't be done
    let after = s.after_export(&o)?;
    // the engine's one writer of a batch: the conflict policy, sidecars named as every export names them, and never over
    // the input or its sidecar, however it is spelled (`render IMG.jpg -o IMG.jpg`)
    let items = prepare_batch(&mut s, &[id], &o)?;
    let outcome = run_batch_outcome(
        items,
        &o,
        // (a name whose sidecar is another file's is refused: `OUT-2` is not what `-o OUT` asked for)
        &Destination { exact_refuses_another_files_sidecar: true, ..Destination::on_disk(String::new(), Some(output)) },
        &mut lcc_engine::export::write_file,
        &|path| Path::new(path).exists(),
        true,
        &mut |_, _| true,
    );
    if let Some(BatchStop::Failed(e)) = &outcome.stopped {
        return Err(format!("render: {e}"));
    }
    let file = outcome.files.first().ok_or("render: nothing was written")?;
    let text = |k: &str| file.get(k).and_then(Value::as_str);
    if let Some(path) = text("skipped") {
        eprintln!("{CLI}: {path} is already there: not written (conflict=skip)");
        return Ok(());
    }
    let written = text("path").ok_or("render: nothing was written")?;
    for sc in file.get("sidecars").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        eprintln!("{CLI}: wrote {sc}");
    }
    let number = |k: &str| file.get(k).and_then(Value::as_u64);
    let limit = number("quality")
        .filter(|q| *q < u64::from(o.quality))
        .zip(o.limit_kb)
        .map(|(q, kb)| format!(", JPEG quality {q} to fit {kb} KB"))
        .unwrap_or_default();
    eprintln!("{CLI}: wrote {written} ({}×{}{limit})", number("width").unwrap_or(0), number("height").unwrap_or(0));
    // what was left out or skipped without failing (metadata that did not fit, a plug-in filter)
    for line in warning_lines(file) {
        eprintln!("{line}");
    }
    if let Some(photos) = after.run(&outcome.files, false) {
        if let Some(err) = photos.get("error").and_then(Value::as_str) {
            return Err(format!("render: {written} was written, but {err}"));
        }
        eprintln!("{CLI}: added to Apple Photos: {photos}");
    }
    Ok(())
}

/// The lines `render` prints for the warnings of its file's result: every one, each on a line of its own (an export's
/// whole set; the apps' notices show a count and the first, a line being all a notice holds).
fn warning_lines(file: &Value) -> Vec<String> {
    lcc_engine::export_warnings::warnings_of(file).into_iter().map(|w| format!("{CLI}: warning: {w}")).collect()
}

fn snapshot(args: &[String]) -> Result<(), String> {
    use lcc_ui_egui::headless::Headless;
    use std::time::{Duration, Instant};
    let mut library: Option<String> = None;
    let mut script: Option<String> = None;
    let mut output: Option<String> = None;
    let mut size = [1600.0f32, 1000.0];
    let mut scale = 1.0f32;
    let mut example_machine = false;
    let mut files = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args.get(i).map_or("", String::as_str) {
            "--demo" => {}
            "--example-machine" => example_machine = true,
            "--library" => library = Some(library_arg(take_value(args, &mut i, "--library")?)?),
            "--script" => script = Some(take_value(args, &mut i, "--script")?.to_string()),
            "-o" | "--output" => output = Some(take_value(args, &mut i, "-o")?.to_string()),
            "--size" => {
                let v = take_value(args, &mut i, "--size")?;
                let (w, h) = v.split_once(['x', 'X']).ok_or("--size expects WxH, e.g. 1600x1000")?;
                size = [w.trim().parse().map_err(|_| "--size: bad width")?, h.trim().parse().map_err(|_| "--size: bad height")?];
            }
            "--scale" => scale = take_value(args, &mut i, "--scale")?.parse().map_err(|_| "--scale expects a number")?,
            a if a.starts_with('-') => return Err(format!("unknown option `{a}`")),
            f => files.push(f.to_string()),
        }
        i += 1;
    }
    if script.is_none() && output.is_none() {
        return Err("snapshot: give -o OUT.png and/or --script FILE".into());
    }
    lcc_ui_egui::headless::viewport_pixels(size, scale).map_err(|e| format!("snapshot: bad --size/--scale: {e}"))?;
    let t0 = Instant::now();
    let mut session = match &library {
        Some(dir) => {
            let mut s = Session::new()
                .with_fs()
                .with_default_denoise_models()
                .with_default_genfill()
                .with_system_clock()
                .with_default_connections()
                .with_default_face_models()
                .with_default_lens_profiles()
                .with_default_sam3_model()
                .with_legacy_slideshow_templates()
                .with_default_app_store();
            catalog_migrate::migrate_with_progress(dir)?;
            s.open_library(dir, false).map_err(|e| library_error(dir, e))?;
            s
        }
        None if files.is_empty() => Session::with_demo()
            .with_fs()
            .with_default_denoise_models()
            .with_default_genfill()
            .with_system_clock()
            .with_default_connections()
            .with_default_face_models()
            .with_default_lens_profiles()
            .with_default_sam3_model()
            .with_legacy_slideshow_templates(),
        None => Session::new()
            .with_fs()
            .with_default_denoise_models()
            .with_default_genfill()
            .with_system_clock()
            .with_default_connections()
            .with_default_face_models()
            .with_default_lens_profiles()
            .with_default_sam3_model()
            .with_legacy_slideshow_templates(),
    };
    // Apply compute policy before imports or the first scripted query can discover an adapter.
    session.execute("app.gpu", &json!({"enabled": false})).map_err(|e| e.to_string())?;
    if !files.is_empty() {
        let ti = Instant::now();
        let r = session.execute("library.import", &json!({"paths": expand_paths(&files)})).map_err(|e| e.to_string())?;
        let n = r.get("imported").and_then(Value::as_array).map_or(0, Vec::len);
        eprintln!("{CLI} snapshot: imported {n} files in {:.0} ms", ti.elapsed().as_secs_f64() * 1e3);
    }
    let services = lcc_ui_egui::Services {
        write_shared: Some(std::sync::Arc::new(lcc_engine::export::write_file)),
        write: Some(Box::new(lcc_engine::export::write_file)),
        write_new: Some(lcc_engine::export::write_file_new),
        png: Some(Box::new(|img: &lcc_raster::Rgba8| {
            lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(img), &lcc_codecs::EncodeMeta::default()).unwrap_or_default()
        })),
        ..Default::default()
    };
    let mut app = lcc_ui_egui::LccApp::new(session, services);
    // Snapshot sessions promise no GPU: disable photo compute as well as the compositor
    // before the first frame can start background adapter discovery.
    // This UI state is session-local: the CLI neither loads nor saves desktop ui.json.
    app.ui.settings.gpu = false;
    app.example_machine = example_machine.then(|| Box::new(lcc_ui_egui::example_machine::Machine::pictures()));
    // as the desktop app opens it: an empty library on the grid, where Import is offered
    lcc_ui_egui::panels::empty_library::open_on_empty_library(&mut app);
    let mut h = Headless::new(app, size, scale);
    let timeout = Duration::from_secs(60);
    let mut shots = 0usize;
    let next_path = |shots: &mut usize| -> Option<String> {
        let out = output.as_deref()?;
        *shots += 1;
        if *shots == 1 {
            return Some(out.to_string());
        }
        let p = Path::new(out);
        let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let ext = p.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_else(|| "png".into());
        Some(p.with_file_name(format!("{stem}-{shots}.{ext}")).to_string_lossy().to_string())
    };
    let mut wrote_output = false;
    // Issue #166: a scripted request that fails still gets its reply printed and the run carries
    // on (like `run --keep-going`), but the exit status reports it — CI judges by exit status.
    let mut failed = 0usize;
    if let Some(script) = &script {
        // `--script -` reads stdin a line at a time and answers each request as it arrives (flushed),
        // so a driver can hold a conversation with a real headless session (the SIL harness,
        // docs/testing-sil.md); EOF ends the run like the end of a script file.
        let lines: Box<dyn Iterator<Item = std::io::Result<String>>> = if script == "-" {
            Box::new(std::io::stdin().lines())
        } else {
            let text = std::fs::read_to_string(script).map_err(|e| format!("{script}: {e}"))?;
            // Windows PowerShell 5.1 writes a UTF-8 BOM; it is not part of the first JSON line.
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            Box::new(text.lines().map(|l| Ok(l.to_string())).collect::<Vec<_>>().into_iter())
        };
        let mut out = std::io::stdout().lock();
        for (n, line) in lines.enumerate() {
            let line = line.map_err(|e| format!("{script}: {e}"))?;
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                continue;
            }
            let msg: Value = serde_json::from_str(line).map_err(|e| format!("{script}:{}: {e}", n + 1))?;
            let id = msg.get("id").cloned().unwrap_or(json!(n + 1));
            let method = msg.get("method").and_then(Value::as_str).unwrap_or("").to_string();
            let mut params = msg.get("params").cloned().unwrap_or(json!({}));
            let ts = Instant::now();
            let mut reply = match method.as_str() {
                "ui.settle" => {
                    let ms = params.get("timeoutMs").and_then(Value::as_u64).unwrap_or(20_000);
                    // `frames`: run this many first (60 a second), so timed things on screen have run out
                    for _ in 0..params.get("frames").and_then(Value::as_u64).unwrap_or(0).min(36_000) {
                        h.step();
                    }
                    json!({"ok": true, "result": {"settled": h.settle(Duration::from_millis(ms))}})
                }
                "ui.screenshot" => {
                    if params.get("path").and_then(Value::as_str).is_none() {
                        match next_path(&mut shots) {
                            Some(p) => {
                                wrote_output = true;
                                // `params` is untrusted script JSON: `params["path"] = …` panics on
                                // an array or a string. Only an object (or null, like an absent
                                // `params`) may take the path.
                                if params.is_null() {
                                    params = json!({});
                                }
                                if let Some(o) = params.as_object_mut() {
                                    o.insert("path".into(), json!(p));
                                } else {
                                    return Err(format!("{script}:{}: ui.screenshot: `params` must be a JSON object", n + 1));
                                }
                            }
                            None => return Err(format!("{script}:{}: ui.screenshot needs a `path` (or give -o)", n + 1)),
                        }
                    }
                    h.request(&method, params, timeout)
                }
                _ => h.request(&method, params, timeout),
            };
            if reply.get("ok") != Some(&Value::Bool(true)) {
                failed += 1;
            }
            if let Some(o) = reply.as_object_mut() {
                o.insert("id".into(), id);
                // wall time of the request (incl. the frames it ran), and since the start
                o.insert("ms".into(), json!((ts.elapsed().as_secs_f64() * 1e4).round() / 10.0));
                o.insert("t".into(), json!((t0.elapsed().as_secs_f64() * 1e4).round() / 10.0));
            }
            writeln!(out, "{reply}").map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())?;
            if method == "ui.screenshot" {
                eprintln!(
                    "{CLI} snapshot: {} ({:.0} ms)",
                    reply.pointer("/result/path").and_then(Value::as_str).unwrap_or("?"),
                    ts.elapsed().as_secs_f64() * 1000.0
                );
            }
            if h.quit_requested() {
                break;
            }
        }
    }
    if !wrote_output && let Some(path) = next_path(&mut shots) {
        let r = h.request("ui.screenshot", json!({"path": path}), timeout);
        if r.get("ok") != Some(&Value::Bool(true)) {
            return Err(format!("screenshot failed: {}", r.get("error").unwrap_or(&Value::Null)));
        }
        eprintln!(
            "{CLI} snapshot: wrote {path} ({}×{})",
            r.pointer("/result/width").unwrap_or(&Value::Null),
            r.pointer("/result/height").unwrap_or(&Value::Null)
        );
    }
    // a background export started by the script finishes before we exit (its files would be cut off)
    if h.app.export.is_some() {
        eprintln!("{CLI} snapshot: waiting for the background export");
        let te = std::time::Instant::now();
        while h.app.export.is_some() && te.elapsed() < std::time::Duration::from_secs(3600) {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    eprintln!("{CLI} snapshot: done in {:.2} s ({} frames)", t0.elapsed().as_secs_f64(), h.frames());
    if failed > 0 { Err(format!("{failed} scripted request(s) failed")) } else { Ok(()) }
}

fn commands(args: &[String]) -> Result<(), String> {
    if let Some(arg) = args.iter().find(|arg| arg.as_str() != "--json") {
        return Err(format!("commands: unexpected argument `{arg}` (expected only --json)"));
    }
    let mut h = Headless::demo();
    let mut cmds = h.call("engine.commands", json!({}))?;
    // Listed by id so each family (`photo.*`, `mask.*`, …) reads together; the registry keeps its own order.
    if let Some(list) = cmds.as_array_mut() {
        list.sort_by(|a, b| a["id"].as_str().unwrap_or("").cmp(b["id"].as_str().unwrap_or("")));
    }
    let mut out = std::io::stdout().lock();
    if args.iter().any(|a| a == "--json") {
        writeln!(out, "{}", serde_json::to_string_pretty(&cmds).unwrap_or_default()).map_err(|e| e.to_string())?;
        return Ok(());
    }
    for c in cmds.as_array().into_iter().flatten() {
        let sc = c["shortcut"].as_str().map(|s| format!("  [{s}]")).unwrap_or_default();
        writeln!(
            out,
            "{:<28} {}{sc}\n{:<28} params: {}",
            c["id"].as_str().unwrap_or(""),
            c["label"].as_str().unwrap_or(""),
            "",
            c["params"].as_str().unwrap_or("")
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn controls(args: &[String]) -> Result<(), String> {
    if let Some(arg) = args.iter().find(|arg| arg.as_str() != "--json") {
        return Err(format!("controls: unexpected argument `{arg}` (expected only --json)"));
    }
    let mut s = Session::new();
    let v = s.execute("develop.controls", &json!({})).map_err(|e| e.to_string())?;
    let mut out = std::io::stdout().lock();
    if args.iter().any(|a| a == "--json") {
        writeln!(out, "{}", serde_json::to_string_pretty(&v).unwrap_or_default()).map_err(|e| e.to_string())?;
        return Ok(());
    }
    for c in v.as_array().into_iter().flatten() {
        writeln!(
            out,
            "{:<28} {:<22} {} .. {} (default {})",
            c["id"].as_str().unwrap_or(""),
            c["label"].as_str().unwrap_or(""),
            c["min"],
            c["max"],
            c["default"]
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// `genfill-mock`: the generative fill providers' request shapes on 127.0.0.1, answered with
/// the app's own content-aware fill (`lcc_genfill::cloud::mock`).
fn genfill_mock(args: &[String]) -> Result<(), String> {
    let (mut port, mut key, mut fill) = (18510u16, None::<String>, "patchmatch".to_string());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--port" => port = it.next().and_then(|v| v.parse().ok()).ok_or("genfill-mock: --port N")?,
            "--key" => key = Some(it.next().ok_or("genfill-mock: --key KEY")?.clone()),
            "--fill" => fill = it.next().ok_or("genfill-mock: --fill patchmatch|mean")?.clone(),
            other => return Err(format!("genfill-mock: unknown option `{other}`")),
        }
    }
    let filler: lcc_genfill::cloud::mock::Filler = match fill.as_str() {
        "mean" => lcc_genfill::cloud::mock::mean_filler(),
        "patchmatch" => std::sync::Arc::new(|w, h, rgb: &[u8], mask: &[u8], var| {
            let img: Vec<f32> = rgb.iter().map(|v| f32::from(*v) / 255.0).collect();
            let hole: Vec<bool> = mask.iter().map(|m| *m >= 128).collect();
            let p = lcc_inpaint::CompleteParams { seed: u64::from(var) + 1, ..Default::default() };
            let out = lcc_inpaint::complete(w, h, 3, &img, &hole, &p).unwrap_or_else(|| lcc_inpaint::membrane_fill(w, h, 3, &img, &hole));
            out.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect()
        }),
        other => return Err(format!("genfill-mock: --fill patchmatch|mean, not `{other}`")),
    };
    let server =
        lcc_genfill::cloud::mock::MockServer::start(port, key.as_deref(), filler).map_err(|e| format!("genfill-mock: 127.0.0.1:{port}: {e}"))?;
    eprintln!(
        "{} genfill-mock: listening on {} ({fill} fill{}); set {}={} for {} (a send still needs your press in the app)",
        lcc_brand::CLI_BINARY,
        server.base,
        if key.is_some() { ", key required" } else { "" },
        lcc_brand::env_var("GENFILL_MOCK"),
        server.base,
        lcc_brand::DISPLAY_NAME
    );
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}

/// `denoise-serve`: the remote half of AI Denoise (`lcc_denoise::remote`).
#[cfg(feature = "denoise")]
fn denoise_serve(args: &[String]) -> Result<(), String> {
    use lcc_denoise::remote::{DEFAULT_PORT, ServerOptions, serve};
    use lcc_engine::denoise::RunOn;
    let mut model: Option<String> = None;
    let mut dir: Option<String> = None;
    let mut listen = format!("127.0.0.1:{DEFAULT_PORT}");
    let mut token_env = lcc_brand::env_var("DENOISE_TOKEN");
    let mut run_on = RunOn::Auto;
    let mut max_connections = 8usize;
    let mut i = 0;
    while i < args.len() {
        match args.get(i).map_or("", String::as_str) {
            "--model" => model = Some(take_value(args, &mut i, "--model")?.to_string()),
            "--models" => dir = Some(take_value(args, &mut i, "--models")?.to_string()),
            "--listen" => listen = take_value(args, &mut i, "--listen")?.to_string(),
            "--token-env" => token_env = take_value(args, &mut i, "--token-env")?.to_string(),
            "--run-on" => {
                let v = take_value(args, &mut i, "--run-on")?;
                run_on = RunOn::parse(v).ok_or_else(|| format!("--run-on expects auto, gpu or cpu, not `{v}`"))?;
            }
            "--max-connections" => {
                max_connections = take_value(args, &mut i, "--max-connections")?.parse().map_err(|_| "--max-connections expects a number")?
            }
            other => return Err(format!("denoise-serve: unknown option `{other}`")),
        }
        i += 1;
    }
    let token = std::env::var(&token_env).map_err(|_| format!("denoise-serve: set the shared token in ${token_env}"))?;
    let s = lcc_engine::denoise::serving(dir.as_deref().map(Path::new), model.as_deref(), run_on)?;
    let listener = std::net::TcpListener::bind(&listen).map_err(|e| format!("denoise-serve: {listen}: {e}"))?;
    eprintln!("{CLI} denoise-serve: {} {} ({}) on {listen} via {}", s.model.id, s.model.version, s.model.sha256, s.device);
    if listen.starts_with("0.0.0.0") || listen.starts_with("[::]") {
        eprintln!("{CLI} denoise-serve: listening on every interface; firewall the port to your VPN/LAN (the protocol is not encrypted)");
    }
    let opts = ServerOptions { token, max_connections, ..Default::default() };
    serve(listener, s.model, s.tile, s.device, s.run, opts, std::sync::Arc::new(|m: &str| eprintln!("{CLI} denoise-serve: {m}")))
}

#[cfg(not(feature = "denoise"))]
fn denoise_serve(_: &[String]) -> Result<(), String> {
    Err("denoise-serve: this build has no denoise support (build with the `denoise` feature)".into())
}

#[cfg(test)]
mod tests {
    /// `render` prints every warning of its file, one line each and in order (the apps' notices show a count and the first;
    /// the whole set is for a person at a shell), and none for a file with none. Read from the result as every front end does
    /// (`lcc_engine::export_warnings`); the apps' side is `one_exports_whole_warning_set_reaches_every_app_front_end`.
    #[test]
    fn render_prints_every_warning() {
        let set = ["a.jpg: cut", "b.jpg: metadata left out", "c.jpg: image size"].map(String::from);
        let file = lcc_engine::export_warnings::with_warnings(serde_json::json!({"path": "/x/a.jpg"}), &set);
        let cli = super::CLI;
        let want: Vec<String> = set.iter().map(|w| format!("{cli}: warning: {w}")).collect();
        assert_eq!(super::warning_lines(&file), want);
        assert!(super::warning_lines(&serde_json::json!({"path": "/x/a.jpg"})).is_empty());
    }

    /// Settings saved with a UTF-8 BOM keep the same values as an ordinary JSON file.
    #[test]
    fn render_settings_accepts_a_utf8_bom() {
        use std::io::{Seek, Write};

        let path = std::env::temp_dir().join(format!("cli-settings-bom-{}.json", std::process::id()));
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).unwrap();
        let settings = serde_json::json!({"light": {"exposure": 0.7}, "profile": {"id": "\u{feff}kept"}});
        for prefix in ["", "\u{feff}"] {
            file.set_len(0).unwrap();
            file.rewind().unwrap();
            write!(file, "{prefix}{settings}").unwrap();
            let super::SettingsFile::Partial(actual) = super::read_settings(path.to_str().unwrap()).unwrap() else {
                panic!("partial settings were read as a preset");
            };
            assert_eq!(actual, settings);
        }
        drop(file);
        std::fs::remove_file(path).unwrap();
    }

    use super::*;

    /// `render` takes or refuses each export param by the engine's own lists: every target but `preset` and every
    /// option that chooses a batch's folder or file names is refused; every other option is taken. A param the engine
    /// gains lands on one side of that rule (placement options are a list of their own in the engine) with no list here
    /// to forget.
    #[test]
    fn render_takes_or_refuses_every_engine_param_by_rule() {
        use lcc_engine::export::{OPTION_PARAMS, PLACEMENT_PARAMS, TARGET_PARAMS};
        for key in TARGET_PARAMS {
            assert_eq!(render_cannot_take(key), *key != "preset", "target {key}");
        }
        for key in OPTION_PARAMS {
            assert_eq!(render_cannot_take(key), PLACEMENT_PARAMS.contains(key), "option {key}");
        }
        // what a caller can type that is no engine param at all is not this rule's to refuse (the engine's own check says so)
        assert!(!render_cannot_take("nonsense"));
        // a preset saved from the Export dialog holds every option: none of them is refused here but the placement ones
        let saved = lcc_engine::export::ExportOptions::default().to_json();
        for key in saved.as_object().into_iter().flat_map(|o| o.keys()) {
            assert_eq!(render_cannot_take(key), PLACEMENT_PARAMS.contains(&key.as_str()), "{key}");
        }
    }

    /// A preset saved from the Export dialog carries every option, `conflict: unique` and a movie format among them.
    /// `render -o OUT` still replaces `OUT` (the default of the help and the manual) and a movie name still picks its
    /// movie format, unless the person gave `conflict` / `videoFormat` on the command line; before, the preset's saved
    /// value beat both and every re-run wrote `OUT-2`.
    #[test]
    fn render_defaults_beat_a_saved_presets_but_not_the_command_line() {
        use lcc_engine::export::{Conflict, ExportOptions, ExportPreset};
        use lcc_engine::export_video::VideoFormat;
        let mut s = Session::new();
        let saved = ExportOptions { conflict: Conflict::Unique, video_format: VideoFormat::ProRes, quality: 70, ..Default::default() };
        let params = saved.to_json();
        assert!(params.get("conflict").is_some() && params.get("videoFormat").is_some(), "a saved preset holds both: {params}");
        s.export_presets.push(ExportPreset { name: "Mine".into(), params, unmapped: Vec::new(), group: String::new() });
        let opts = |given: Value, out: &str| render_options(&s, given, out).unwrap();
        // the conflict: the preset's Add number does not decide; the command line does
        assert_eq!(opts(json!({"preset": "Mine"}), "/x/out.jpg").conflict, Conflict::Overwrite);
        assert_eq!(opts(json!({"preset": "Mine", "conflict": "skip"}), "/x/out.jpg").conflict, Conflict::Skip);
        assert_eq!(opts(json!({"preset": "Mine", "conflict": "unique"}), "/x/out.jpg").conflict, Conflict::Unique);
        assert_eq!(opts(json!({"preset": "Mine", "conflict": null}), "/x/out.jpg").conflict, Conflict::Overwrite, "null is not given");
        // the rest of the preset still applies
        assert_eq!(opts(json!({"preset": "Mine"}), "/x/out.jpg").quality, 70);
        // the movie format: the extension wins over the preset's, an explicit videoFormat over the extension
        assert_eq!(opts(json!({"preset": "Mine"}), "/x/out.mp4").video_format, VideoFormat::H264);
        assert_eq!(opts(json!({"preset": "Mine"}), "/x/out.MOV").video_format, VideoFormat::ProRes);
        assert_eq!(opts(json!({"preset": "Mine", "videoFormat": "prores"}), "/x/out.mp4").video_format, VideoFormat::ProRes);
        // without a preset: as before
        assert_eq!(opts(json!({}), "/x/out.jpg").conflict, Conflict::Overwrite);
        assert_eq!(opts(json!({}), "/x/out.mov").video_format, VideoFormat::ProRes);
        // an extension that names nothing is refused with the ones that work, a preset's own format excepted
        let why = render_options(&s, json!({}), "/x/out.bin").unwrap_err();
        assert!(why.contains("unknown extension") && why.contains(".jpg") && why.contains(".mp4"), "{why}");
        assert!(render_options(&s, json!({"preset": "Mine"}), "/x/out.bin").is_ok());
    }

    // `--library @app` finds the library the app opens: its saved Settings → Open Library…
    // choice, unless the environment names one, else the default; anything else is passed through
    #[test]
    fn face_maintenance_is_listed_and_runnable_through_the_cli_engine_dispatch() {
        let mut backend = Headless::demo();
        let commands = backend.call("engine.commands", json!({})).unwrap();
        for id in ["faces.maintain", "faces.scanStatus", "faces.reset"] {
            assert!(commands.as_array().unwrap().iter().any(|command| command["id"] == id), "CLI command list includes {id}");
        }
        let status = backend.call("engine.execute", json!({"command": "faces.scanStatus", "params": {}})).unwrap();
        assert_eq!(status["state"], "idle");
        assert!(
            backend.call("engine.execute", json!({"command": "faces.reset", "params": {}})).is_err(),
            "the CLI dispatch enforces reset confirmation"
        );
    }

    #[test]
    fn library_at_app_reads_the_apps_saved_library() {
        let d = std::env::temp_dir().join(format!("cli-app-library-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let default = Some(std::path::PathBuf::from("/home/me/Pictures/Library"));
        let def = default.clone().map(|p| p.to_string_lossy().into_owned());
        assert_eq!(app_library_with(Some(d.clone()), false, default.clone()), def, "no settings yet");
        std::fs::write(d.join("ui.json"), br#"{"settings": {"libraryPath": "/Volumes/Photos/Lib"}}"#).unwrap();
        assert_eq!(app_library_with(Some(d.clone()), false, default.clone()).as_deref(), Some("/Volumes/Photos/Lib"));
        assert_eq!(app_library_with(Some(d.clone()), true, default.clone()), def, "the environment wins, as in the app");
        std::fs::write(d.join("ui.json"), br#"{"settings": {"libraryPath": ""}}"#).unwrap();
        assert_eq!(app_library_with(Some(d.clone()), false, default.clone()), def);
        std::fs::write(d.join("ui.json"), b"{not json").unwrap();
        assert_eq!(app_library_with(Some(d.clone()), false, default.clone()), def);
        assert_eq!(app_library_with(None, false, None), None);
        assert_eq!(library_arg("/some/dir").unwrap(), "/some/dir");
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod set_key_tests {
    use super::set_key;
    use serde_json::{Value, json};

    /// Setting a field never panics: objects and `null` take it, any other value is left alone (`IndexMut` panics there).
    #[test]
    fn set_key_never_panics_on_a_non_object() {
        let mut o = json!({"a": 1});
        set_key(&mut o, "b", json!(2));
        assert_eq!(o, json!({"a": 1, "b": 2}));
        let mut n = Value::Null;
        set_key(&mut n, "x", json!(true));
        assert_eq!(n, json!({"x": true}));
        for mut v in [json!([1, 2]), json!(3), json!("s"), json!(false)] {
            let before = v.clone();
            set_key(&mut v, "k", json!(0));
            assert_eq!(v, before);
        }
    }
}

#[cfg(test)]
mod raw_formats_tests {
    use super::raw_files;

    /// Every format whose camera JPEG the profile fit reads is collected, not only the ones the command was first
    /// written for (upstream #4284: a folder of Leica RWLs or Canon CRWs found nothing).
    #[test]
    fn formats_the_profile_fit_reads_are_collected() {
        let dir = std::env::temp_dir().join(format!("lcc-cli-raw-formats-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["a.RW2", "b.cr3", "c.ORF", "d.arw", "e.jpg", "f.rwl", "g.dng"] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let mut files = Vec::new();
        raw_files(&dir, &mut files);
        files.sort();
        let names: Vec<_> = files.iter().filter_map(|p| p.file_name().and_then(|n| n.to_str())).collect();
        assert_eq!(
            names,
            ["a.RW2", "b.cr3", "c.ORF", "d.arw", "f.rwl"],
            "RW2, CR3, ORF and the Leica RWL variant carry usable camera JPEGs; a JPEG or DNG is not a calibration input"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, unix))]
mod raw_files_tests {
    use super::raw_files;

    /// Both calibration commands' walks.
    type Walk = fn(&std::path::Path, &mut Vec<std::path::PathBuf>);

    /// Links back to their own folders are entered once, not once per path that reaches them: a
    /// handful of such links made the old walk list the same folders exponentially often.
    #[test]
    fn folder_links_back_up_are_walked_once() {
        let dir = std::env::temp_dir().join(format!("cli-raw-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = dir.join("a");
        std::fs::create_dir_all(a.join("@eaDir")).unwrap();
        std::fs::write(a.join("one.NEF"), b"").unwrap();
        std::fs::write(a.join("@eaDir").join("thumb.nef"), b"").unwrap();
        std::fs::write(a.join("notes.txt"), b"").unwrap();
        for i in 0..8 {
            std::os::unix::fs::symlink(&dir, a.join(format!("up{i}"))).unwrap();
        }
        for (name, walk) in [("calibrate", raw_files as Walk), ("calibrate-lightroom", crate::calibrate_lightroom::raws_in)] {
            let started = std::time::Instant::now();
            let mut files = Vec::new();
            walk(&dir, &mut files);
            assert!(started.elapsed() < std::time::Duration::from_secs(10), "{name}: walk took {:?}", started.elapsed());
            assert_eq!(files, vec![a.join("one.NEF")], "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
