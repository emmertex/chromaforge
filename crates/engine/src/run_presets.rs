//! Process recipes (Capture One's term): export the same photos with several export presets in one
//! go (`export.runPresets {presetIds}`). Each photo is decoded once and that decode feeds every
//! preset's render of it ([`PreparedExport::share_decodes`]); the whole run is one row in the
//! activity stack, counting photos.
//!
//! Sources: own design after Capture One's process recipes (behaviour only).

use serde_json::{Value, json};

use crate::export::{
    BatchStop, Destination, DestinationMode, ExportOptions, FileOutcome, PreparedExport, TakenNames, prepare_batch_guarded, prepare_guarded,
    run_batch_sharing, set_video_hooks,
};
use crate::export_video::{VideoHooks, VideoProgress};

/// The most presets one run takes.
pub const MAX_PRESETS: usize = 32;

/// One preset of a run: its name, options and folder.
struct Recipe {
    name: String,
    opts: ExportOptions,
    to: Destination,
}

/// One photo's exports, one per recipe (in recipe order; a recipe is absent where it failed to prepare).
struct Step {
    photo: lcc_catalog::PhotoId,
    label: String,
    items: Vec<(usize, PreparedExport)>,
}

/// A run set up from the session ([`prepare`]); [`Prepared::run`] does the work without it.
pub struct Prepared {
    recipes: Vec<Recipe>,
    steps: Vec<Step>,
    /// Photos that couldn't be prepared for a recipe: `{photo, preset, error}`.
    failed: Vec<Value>,
    /// The plug-in export destination every file of the run goes to (`pluginDestination`), if one was named.
    destination: Option<Value>,
    /// Told how far the clip being encoded is ([`Prepared::on_video_progress`]).
    video_progress: Option<VideoProgress>,
}

/// What a run did.
pub struct Report {
    /// Per recipe: `{preset, files: [per-photo results as app.export reports them]}`.
    pub presets: Vec<Value>,
    /// Every per-photo result, all recipes.
    pub files: Vec<Value>,
    pub photos: usize,
    /// Source decodes made (one per photo and source level, shared by the recipes).
    pub decodes: usize,
    pub cancelled: bool,
}

impl Report {
    pub fn json(&self) -> Value {
        let (mut written, mut failed, mut skipped) = (0, 0, 0);
        for f in &self.files {
            match FileOutcome::of(f) {
                FileOutcome::Written { .. } => written += 1,
                FileOutcome::Failed { .. } => failed += 1,
                FileOutcome::Skipped { .. } => skipped += 1,
                FileOutcome::Unknown => {}
            }
        }
        json!({"presets": self.presets, "photos": self.photos, "decodes": self.decodes,
               "written": written, "failed": failed, "skipped": skipped, "cancelled": self.cancelled})
    }
}

/// The preset names of `p.presetIds`: a non-empty list of distinct (ignoring case) names of known presets.
fn preset_names(s: &crate::Session, p: &Value) -> Result<Vec<String>, String> {
    let list = p.get("presetIds").and_then(Value::as_array).ok_or("missing `presetIds`: a list of export preset names (see export.presets)")?;
    if list.is_empty() {
        return Err("`presetIds` is empty: name at least one export preset".into());
    }
    if list.len() > MAX_PRESETS {
        return Err(format!("`presetIds` names {} presets; at most {MAX_PRESETS}", list.len()));
    }
    let known = s.all_export_presets();
    let mut out: Vec<String> = Vec::new();
    for v in list {
        let name = v.as_str().map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| format!("`presetIds` holds {v}: each must be a preset name"))?;
        let (preset, _) = known
            .iter()
            .find(|(x, _)| x.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("unknown export preset `{name}` (see export.presets)"))?;
        if out.iter().any(|n| n.eq_ignore_ascii_case(&preset.name)) {
            return Err(format!("`presetIds` names `{name}` twice"));
        }
        out.push(preset.name.clone());
    }
    Ok(out)
}

/// The photos of `p.ids`, else the selection (else the active photo).
fn photo_ids(s: &crate::Session, p: &Value) -> Result<Vec<lcc_catalog::PhotoId>, String> {
    let ids: Vec<lcc_catalog::PhotoId> = match p.get("ids") {
        None | Some(Value::Null) => s.selected(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_u64().map(lcc_catalog::PhotoId).ok_or_else(|| format!("`ids` must be photo ids, got {v}")))
            .collect::<Result<_, _>>()?,
        Some(v) => return Err(format!("`ids` must be a list of photo ids, got {v}")),
    };
    if ids.is_empty() {
        return Err("no photos to export: select some or pass `ids`".into());
    }
    if let Some(id) = ids.iter().find(|id| s.catalog.photo(**id).is_none()) {
        return Err(format!("no photo with id {}", id.0));
    }
    let mut seen = std::collections::HashSet::new();
    Ok(ids.into_iter().filter(|id| seen.insert(*id)).collect())
}

/// A folder argument `key` of `p`: absent, or a non-empty path.
fn folder_arg(p: &Value, key: &str) -> Result<Option<String>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(d)) if !d.trim().is_empty() => Ok(Some(d.clone())),
        Some(v) => Err(format!("`{key}` must be a folder path, got {v}")),
    }
}

/// The plug-in export destination of `p.pluginDestination` (`{plugin, destination, args?}`): absent, or well formed.
fn destination_arg(p: &Value) -> Result<Option<Value>, String> {
    match p.get("pluginDestination") {
        None | Some(Value::Null) => Ok(None),
        Some(d) if crate::export::is_plugin_destination(d) => Ok(Some(d.clone())),
        Some(v) => Err(format!("`pluginDestination` must be {{plugin, destination, args?: object}}, got {v}")),
    }
}

/// Set up `export.runPresets {presetIds, ids?, dir?, fallbackDir?, pluginDestination?}`: every argument is checked and every recipe's
/// folder known before anything is decoded or written. `dir` replaces every preset's folder; `fallbackDir` is the
/// folder of the presets that name none (and export to a specific folder), the others keep their own.
pub fn prepare(s: &mut crate::Session, p: &Value) -> Result<Prepared, String> {
    let names = preset_names(s, p)?;
    let ids = photo_ids(s, p)?;
    let dir = folder_arg(p, "dir")?;
    let fallback = folder_arg(p, "fallbackDir")?;
    let destination = destination_arg(p)?;
    let mut recipes = Vec::with_capacity(names.len());
    for name in &names {
        let mut call = json!({"preset": name});
        if let Some(d) = &dir {
            call["dir"] = json!(d);
        }
        let mut params = s.export_params(&call)?;
        if dir.is_none()
            && let Some(d) = &fallback
            && params.get("dir").and_then(Value::as_str).is_none_or(|f| f.trim().is_empty())
        {
            call["dir"] = json!(d);
            params = s.export_params(&call)?;
        }
        let opts = ExportOptions::from_params(&params).map_err(|e| format!("preset `{name}`: {e}"))?;
        if opts.add_to_photos {
            return Err(format!("preset `{name}` adds to Apple Photos, which a run of several presets doesn't do; export with it on its own"));
        }
        let folder = params.get("dir").and_then(Value::as_str).unwrap_or("").to_string();
        if folder.trim().is_empty() && opts.destination_mode != DestinationMode::SameAsOriginal {
            return Err(format!("preset `{name}` names no folder: pass `fallbackDir` (or `dir`, for every preset)"));
        }
        recipes.push(Recipe { name: name.clone(), opts, to: Destination::on_disk(folder, None) });
    }
    let mut steps: Vec<Step> = ids
        .iter()
        .map(|id| Step { photo: *id, label: s.catalog.photo(*id).map(|ph| ph.file_name.clone()).unwrap_or_default(), items: Vec::new() })
        .collect();
    let mut failed = Vec::new();
    // one guard over the library's originals for the whole run, not one per preset and per photo (FX-231)
    let guard = std::sync::Arc::new(s.original_guard());
    for (ri, r) in recipes.iter().enumerate() {
        // per photo, so `{seq}` numbers as an export with this preset alone would and one photo's
        // problem (a demo photo exported as its original) doesn't stop the others
        match prepare_batch_guarded(s, &ids, &r.opts, &guard) {
            Ok(items) => {
                for (step, item) in steps.iter_mut().zip(items) {
                    step.items.push((ri, item));
                }
            }
            Err(_) => {
                for (seq, step) in steps.iter_mut().enumerate() {
                    match prepare_guarded(s, step.photo, &r.opts, seq + 1, guard.clone()) {
                        Ok(item) => step.items.push((ri, item)),
                        Err(e) => failed.push(json!({"photo": step.photo.0, "preset": r.name, "error": e})),
                    }
                }
            }
        }
    }
    Ok(Prepared { recipes, steps, failed, destination, video_progress: None })
}

impl Prepared {
    /// Take the privacy decisions of every export of the run again, from the session as it is as the run starts
    /// ([`crate::export::refresh_privacy_all`]). The run itself goes photo by photo on a worker, which has no session:
    /// what changes after it has started is not seen by it.
    pub fn refresh_privacy(&mut self, s: &crate::Session) {
        crate::export::refresh_privacy_all(self.steps.iter_mut().flat_map(|step| step.items.iter_mut().map(|(_, item)| item)), s);
    }

    /// Photos in the run.
    pub fn len(&self) -> usize {
        self.steps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// The photos of the run, each once, in the order of their first step: what Previous Export holds afterwards
    /// ([`crate::Session::record_export`], which keeps what it is given as it is).
    pub fn photos(&self) -> Vec<lcc_catalog::PhotoId> {
        let mut seen = std::collections::HashSet::new();
        self.steps.iter().map(|s| s.photo).filter(|id| seen.insert(*id)).collect()
    }

    /// The plug-in export destination the whole run was given (`pluginDestination`): it gets every file of every
    /// preset, after the export hooks.
    pub fn plugin_destination(&self) -> Option<&Value> {
        self.destination.as_ref()
    }

    /// Tell `progress` how far each video clip of the run is while it is encoded.
    pub fn on_video_progress(mut self, progress: VideoProgress) -> Self {
        self.video_progress = Some(progress);
        self
    }

    /// Export photo by photo, each decoded once for all recipes; `progress(done, file)` before each
    /// photo. A set `cancel` stops it at once: between photos and presets, and within the one in flight, which gives
    /// up at its next step (decode, render, encode) and writes nothing; the files written so far stay (FX-218). The
    /// run is one export as far as its own files go: one never replaces another, whichever photo and preset wrote it
    /// ([`TakenNames`]).
    pub fn run(self, cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>, progress: &mut dyn FnMut(usize, &str)) -> Report {
        use std::sync::atomic::Ordering;
        let Prepared { recipes, steps, failed, video_progress, .. } = self;
        // a clip being encoded stops on the run's cancel flag too, and says how far it is
        let hooks = VideoHooks { cancel: cancel.clone(), progress: video_progress };
        let mut per: Vec<Vec<Value>> = vec![Vec::new(); recipes.len()];
        for f in failed {
            if let Some(ri) = recipes.iter().position(|r| f.get("preset").and_then(Value::as_str) == Some(r.name.as_str())) {
                per[ri].push(f);
            }
        }
        let stopped = || cancel.load(Ordering::Relaxed);
        let (mut decodes, photos) = (0, steps.len());
        let mut cancelled = false;
        let mut taken = TakenNames::default();
        for (done, step) in steps.into_iter().enumerate() {
            progress(done, &step.label);
            if stopped() {
                cancelled = true;
                break;
            }
            let (which, mut items): (Vec<usize>, Vec<PreparedExport>) = step.items.into_iter().unzip();
            set_video_hooks(&mut items, &hooks);
            match PreparedExport::share_decodes(&mut items, &stopped) {
                Ok(n) => decodes += n,
                Err(_) => {
                    cancelled = true;
                    break;
                }
            }
            for (ri, item) in which.into_iter().zip(items) {
                if stopped() {
                    cancelled = true;
                    break;
                }
                let (Some(r), Some(out)) = (recipes.get(ri), per.get_mut(ri)) else { continue };
                // (the run's own cancel flag, so a cancel reaches the photo in flight; with a flag the batch's one photo
                // renders on a lane thread of its own, which is what lets the run leave at once)
                let outcome = run_batch_sharing(
                    vec![item],
                    &r.opts,
                    &r.to,
                    &mut crate::export::write_file,
                    &|path| std::path::Path::new(path).exists(),
                    false,
                    &mut |_, _| !stopped(),
                    Some(cancel.clone()),
                    &mut taken,
                );
                // (a failed photo is an entry of `files`: the run doesn't stop at a failure)
                out.extend(outcome.files);
                // a cancel the batch saw itself counts too, also one that came after the check above (FX-187)
                if outcome.stopped == Some(BatchStop::Cancelled) {
                    cancelled = true;
                }
            }
            if cancelled {
                break;
            }
        }
        progress(photos, "");
        let files: Vec<Value> = per.iter().flatten().cloned().collect();
        let presets = recipes.iter().zip(per).map(|(r, f)| json!({"preset": r.name, "files": f})).collect();
        Report { presets, files, photos, decodes, cancelled }
    }
}

/// `export.runPresets`: prepare, run with one activity row (✕ stops it), then what a single `app.export` does once
/// its files are written: mark the photos exported, make them Previous Export, run the plug-in export hooks and the
/// plug-in destination (`pluginDestination`; results in `plugins`).
///
/// The run is on the calling thread, as every engine command is (the CLI and the MCP server have no other; the desktop
/// app's control channel answers on its UI thread, where the row's ✕ can't be clicked until the run is over: a window
/// that wants the background run uses `app.runPresets`, which goes through [`prepare`] and [`Prepared::run`] on a
/// worker). Refused while another export is in flight ([`crate::export::ensure_none_running`]), as `app.runPresets` is
/// (FX-217).
///
/// Not done, because they can't mean one thing for several presets: Apple Photos (a preset that adds to it is
/// refused by [`prepare`]) and Export with Previous (`last_export` holds one preset's options, and a run has several).
pub fn run_command(s: &mut crate::Session, p: &Value) -> Result<Value, String> {
    crate::export::ensure_none_running(&s.activity)?;
    let mut prepared = prepare(s, p)?;
    prepared.refresh_privacy(s);
    let (photos, destination) = (prepared.photos(), prepared.plugin_destination().cloned());
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let row = s.activity.start_batch("export", "Exporting", crate::activity::Cancel::Flag(cancel.clone()));
    let total = prepared.len() as u64;
    row.progress(0, total);
    let detail = row.handle();
    let prepared = prepared.on_video_progress(std::sync::Arc::new(move |name: &str, x: f64| {
        detail.detail(&format!("{name} {:.0}%", x.clamp(0.0, 1.0) * 100.0));
    }));
    let report = prepared.run(&cancel, &mut |done, name| {
        if done > 0 {
            row.item_done();
        }
        row.detail(name);
    });
    drop(row);
    crate::export::mark_exported(s, &report.files);
    // the Previous Export source in the Library panel, as after `app.export`
    s.record_export(&photos);
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    let mut out = report.json();
    // plug-in export hooks, then the destination the run named: given every file the presets wrote
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(plugins) = crate::cmd::plugins::after_export(s, &report.files, destination.as_ref()) {
        out["plugins"] = json!(plugins);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = destination;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Session;

    fn session_with_presets(dir: &std::path::Path) -> Session {
        let mut s = Session::with_demo();
        for (name, edge) in [("Small", 64), ("Smaller", 48)] {
            let d = dir.join(name);
            s.execute("export.savePreset", &json!({"name": name, "params": {"format": "jpeg", "longEdge": edge, "dir": d.to_string_lossy()}}))
                .unwrap();
        }
        s
    }

    #[test]
    fn hostile_arguments_are_refused_before_anything_is_written() {
        let dir = lcc_testkit::TempDir::new("lcc-run-presets-bad");
        let mut s = session_with_presets(&dir);
        let id = s.visible_cloned()[0].0;
        for p in [
            json!({}),
            json!({"presetIds": []}),
            json!({"presetIds": "Small"}),
            json!({"presetIds": [1, 2]}),
            json!({"presetIds": [""]}),
            json!({"presetIds": ["No Such Preset"], "ids": [id]}),
            json!({"presetIds": ["Small", "small"], "ids": [id]}),
            json!({"presetIds": ["Small"], "ids": [u64::MAX]}),
            json!({"presetIds": ["Small"], "ids": [-1]}),
            json!({"presetIds": ["Small"], "ids": "x"}),
            json!({"presetIds": ["Small"], "ids": []}),
            json!({"presetIds": ["Small"], "ids": [id], "dir": 5}),
        ] {
            assert!(s.execute("export.runPresets", &p).is_err(), "{p}");
        }
        assert!(!dir.join("Small").exists() && !dir.join("Smaller").exists());
        // a preset naming no folder needs `dir`
        s.execute("export.savePreset", &json!({"name": "Nowhere", "params": {"format": "jpeg", "longEdge": 32}})).unwrap();
        let err = s.execute("export.runPresets", &json!({"presetIds": ["Nowhere"], "ids": [id]})).unwrap_err().to_string();
        assert!(err.contains("dir"), "{err}");
    }

    /// The cap is on the number of presets (FX-242): 33 distinct ones are refused, naming the cap, before anything is
    /// written; 32 are accepted, and so is one fewer. (33 copies of one name are refused too, but by the duplicate
    /// check, which says nothing of the cap.)
    #[test]
    fn at_most_the_cap_of_distinct_presets_are_accepted() {
        assert_eq!(MAX_PRESETS, 32, "the manual and this test name the number");
        let dir = lcc_testkit::TempDir::new("lcc-run-presets-cap");
        let mut s = Session::with_demo();
        let names: Vec<String> = (1..=MAX_PRESETS + 1).map(|i| format!("Preset {i:02}")).collect();
        for n in &names {
            let d = dir.join(n);
            s.execute("export.savePreset", &json!({"name": n, "params": {"format": "jpeg", "longEdge": 32, "dir": d.to_string_lossy()}})).unwrap();
        }
        let id = s.visible_cloned()[0].0;
        let mut try_with = |count: usize| prepare(&mut s, &json!({"presetIds": &names[..count], "ids": [id]})).map(|p| p.recipes.len());
        for count in [MAX_PRESETS - 1, MAX_PRESETS] {
            assert_eq!(try_with(count), Ok(count), "{count} presets");
        }
        let err = try_with(MAX_PRESETS + 1).expect_err("one past the cap is refused");
        assert!(err.contains("33 presets") && err.contains("at most 32"), "{err}");
        assert!(!dir.join(&names[0]).exists(), "nothing written for a refused run");
        // the cap counts the names given and is checked before the duplicate check: a long list of one name is a
        // list over the cap
        let twice = prepare(&mut s, &json!({"presetIds": vec![names[0].as_str(); MAX_PRESETS + 1], "ids": [id]})).err().unwrap();
        assert!(twice.contains("at most 32"), "the cap is checked first: {twice}");
    }

    /// A run takes its exports' privacy choices again as it starts (FX-243): a place marked private between `prepare`
    /// and the run is out of every file name and metadata record of every preset.
    #[test]
    fn a_prepared_run_takes_the_privacy_choices_it_starts_with() {
        let dir = lcc_testkit::TempDir::new("lcc-run-presets-privacy");
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0].0;
        s.execute("photo.setMeta", &json!({"ids": [id], "gps": [48.8566, 2.3522], "city": "Paris"})).unwrap();
        for name in ["Small", "Smaller"] {
            let d = dir.join(name);
            s.execute(
                "export.savePreset",
                &json!({"name": name, "params": {"format": "jpeg", "longEdge": 48, "naming": "trip_{city}", "dir": d.to_string_lossy()}}),
            )
            .unwrap();
        }
        let mut prepared = prepare(&mut s, &json!({"presetIds": ["Small", "Smaller"], "ids": [id]})).unwrap();
        let items = |p: &Prepared| p.steps.iter().flat_map(|st| st.items.iter().map(|(_, i)| i.name_and_notes().0)).collect::<Vec<_>>();
        assert_eq!(items(&prepared), ["trip_Paris.jpg", "trip_Paris.jpg"]);
        s.execute("map.saveLocation", &json!({"name": "Home", "lat": 48.8566, "lon": 2.3522, "radius": 2000, "private": true})).unwrap();
        prepared.refresh_privacy(&s);
        assert_eq!(items(&prepared), ["trip_.jpg", "trip_.jpg"]);
        let metadata: Vec<bool> =
            prepared.steps.iter().flat_map(|st| st.items.iter().map(|(_, i)| i.render_metadata().is_some_and(|m| m.gps.is_some()))).collect();
        assert_eq!(metadata, [false, false], "the position is out of both");
    }

    /// Previous Export holds each photo of a run once, in the run's order, however many presets exported it (and
    /// whatever the steps hold: the same photo twice, or in several steps, is one photo).
    #[test]
    fn previous_export_holds_each_photo_of_a_run_once_in_order() {
        let dir = lcc_testkit::TempDir::new("lcc-run-presets-once");
        let mut s = session_with_presets(&dir);
        let ids: Vec<u64> = s.visible_cloned().iter().take(3).map(|p| p.0).collect();
        // exported by two presets each, asked for in an order that is not the catalog's, one photo named twice
        let order = [ids[2], ids[0], ids[2], ids[1]];
        s.execute("export.runPresets", &json!({"presetIds": ["Small", "Smaller"], "ids": order})).unwrap();
        let prev: Vec<u64> = s.previous_export.iter().map(|p| p.0).collect();
        assert_eq!(prev, vec![ids[2], ids[0], ids[1]], "once each, first-seen order");
        // the photos of a run set up with a photo in several steps
        let mut prepared = prepare(&mut s, &json!({"presetIds": ["Small", "Smaller"], "ids": [ids[0], ids[1]]})).unwrap();
        for photo in [ids[1], ids[0], ids[1], ids[2]] {
            prepared.steps.push(Step { photo: lcc_catalog::PhotoId(photo), label: String::new(), items: Vec::new() });
        }
        let photos: Vec<u64> = prepared.photos().iter().map(|p| p.0).collect();
        assert_eq!(photos, vec![ids[0], ids[1], ids[2]]);
    }

    #[test]
    fn several_presets_share_one_decode_per_photo_and_one_activity_row() {
        let dir = lcc_testkit::TempDir::new("lcc-run-presets");
        let mut s = session_with_presets(&dir);
        let ids: Vec<u64> = s.visible_cloned().iter().take(2).map(|p| p.0).collect();
        let r = s.execute("export.runPresets", &json!({"presetIds": ["Small", "Smaller"], "ids": ids})).unwrap();
        assert_eq!(r["photos"], 2);
        assert_eq!(r["written"], 4, "{r}");
        // one decode per photo however many presets read it
        assert_eq!(r["decodes"], 2, "{r}");
        for (name, edge) in [("Small", 64), ("Smaller", 48)] {
            let files: Vec<_> = std::fs::read_dir(dir.join(name)).unwrap().collect();
            assert_eq!(files.len(), 2, "{name}");
            let f = r["presets"].as_array().unwrap().iter().find(|p| p["preset"] == name).unwrap();
            for file in f["files"].as_array().unwrap() {
                assert!(file["width"].as_u64().unwrap().max(file["height"].as_u64().unwrap()) <= edge);
            }
        }
        let rows = s.activity.finished();
        assert_eq!(rows.iter().filter(|b| b.label == "Exporting").count(), 1);
        assert!(s.activity.list().is_empty(), "the row ends with the run");
        // the photos are marked exported
        assert!(ids.iter().all(|id| s.catalog.photo(lcc_catalog::PhotoId(*id)).unwrap().exported.is_some()));
    }

    /// `export.runPresets` with `p`, again while a plug-in call answered "busy": the plug-in manager is process-wide,
    /// so an export of any other test running now calls this test's hook too, and holds it for that moment.
    #[cfg(not(target_arch = "wasm32"))]
    fn run_with_the_plugin_free(s: &mut Session, p: Value) -> Value {
        let t0 = std::time::Instant::now();
        loop {
            let r = s.execute("export.runPresets", &p).unwrap();
            let busy = r["plugins"].as_array().is_some_and(|a| a.iter().any(|v| v["error"].as_str().is_some_and(|e| e.contains("busy"))));
            if !busy || t0.elapsed().as_secs() > 60 {
                return r;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// What a single `app.export` does once its files are written (FX-193): the photos become Previous Export, the
    /// plug-in export hooks get the files, and a plug-in destination the run names gets them after the hooks.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_run_makes_previous_export_and_runs_the_plugin_hooks_and_destination() {
        use crate::cmd::plugins::{
            manager,
            tests::{hook_module, turn},
        };
        let _plugins = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        manager().get_or_insert_with(lcc_plugins::Manager::in_memory).install_bytes(&hook_module("test.runpresets"), None, false).unwrap();
        let dir = lcc_testkit::TempDir::new("lcc-run-presets-after");
        let mut s = session_with_presets(&dir);
        let ids: Vec<u64> = s.visible_cloned().iter().take(2).map(|p| p.0).collect();
        assert!(s.previous_export.is_empty());
        let dest = json!({"plugin": "test.runpresets", "destination": "d"});
        let r = run_with_the_plugin_free(&mut s, json!({"presetIds": ["Small", "Smaller"], "ids": ids, "pluginDestination": dest}));
        assert_eq!(r["written"], 4, "{r}");
        // Previous Export is the run's photos
        let mut prev: Vec<u64> = s.previous_export.iter().map(|p| p.0).collect();
        prev.sort_unstable();
        let mut want = ids.clone();
        want.sort_unstable();
        assert_eq!(prev, want);
        // the export hook ran, then the destination (the last entry)
        let plugins = r["plugins"].as_array().unwrap_or_else(|| panic!("no plug-in results: {r}"));
        assert_eq!(plugins.len(), 2, "{plugins:?}");
        assert!(plugins[0]["plugin"] == "test.runpresets" && plugins[0]["ok"]["seen"] == true, "{plugins:?}");
        assert!(plugins[1]["destination"] == "d" && plugins[1]["ok"]["seen"] == true, "{plugins:?}");
        // without a destination only the hook runs; a destination that isn't there is reported, not skipped
        let r = run_with_the_plugin_free(&mut s, json!({"presetIds": ["Small"], "ids": ids}));
        assert_eq!(r["plugins"].as_array().unwrap().len(), 1, "{r}");
        let gone = json!({"plugin": "test.runpresets", "destination": "nope"});
        let r = run_with_the_plugin_free(&mut s, json!({"presetIds": ["Small"], "ids": ids, "pluginDestination": gone}));
        assert!(r["plugins"].as_array().unwrap().last().unwrap()["error"].is_string(), "{r}");
        manager().get_or_insert_with(lcc_plugins::Manager::in_memory).uninstall("test.runpresets").unwrap();
        // no plug-in, no `plugins`; the photos are still Previous Export
        let r = s.execute("export.runPresets", &json!({"presetIds": ["Small"], "ids": [ids[0]]})).unwrap();
        assert!(r.get("plugins").is_none(), "{r}");
        assert_eq!(s.previous_export.iter().map(|p| p.0).collect::<Vec<_>>(), vec![ids[0]]);
    }

    #[test]
    fn a_malformed_plugin_destination_is_refused_before_anything_is_written() {
        let dir = lcc_testkit::TempDir::new("lcc-run-presets-dest");
        let mut s = session_with_presets(&dir);
        let id = s.visible_cloned()[0].0;
        for d in [
            json!("d"),
            json!(5),
            json!([]),
            json!({}),
            json!({"plugin": "p"}),
            json!({"destination": "d"}),
            json!({"plugin": 1, "destination": "d"}),
            json!({"plugin": "p", "destination": "d", "args": 3}),
        ] {
            let p = json!({"presetIds": ["Small"], "ids": [id], "pluginDestination": d});
            assert!(s.execute("export.runPresets", &p).is_err(), "{d}");
        }
        assert!(!dir.join("Small").exists());
        assert!(s.previous_export.is_empty(), "a refused run leaves Previous Export alone");
        // null is "none"
        let p = json!({"presetIds": ["Small"], "ids": [id], "pluginDestination": null});
        assert!(s.execute("export.runPresets", &p).is_ok());
    }

    #[test]
    fn a_cancelled_run_stops_between_photos() {
        let dir = lcc_testkit::TempDir::new("lcc-run-presets-cancel");
        let mut s = session_with_presets(&dir);
        let ids: Vec<u64> = s.visible_cloned().iter().take(3).map(|p| p.0).collect();
        let prepared = prepare(&mut s, &json!({"presetIds": ["Small", "Smaller"], "ids": ids})).unwrap();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let report = prepared.run(&cancel, &mut |done, _| {
            if done == 1 {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
        assert!(report.cancelled);
        assert_eq!(report.json()["written"], 2);
    }

    /// A cancel reaches the photo in flight (FX-218): the run leaves at once though that photo's decode is stuck, and
    /// writes nothing more. The run used to hand its photos a flag of its own that nothing set, so it waited for the
    /// photo in flight to finish, however long that took.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_cancel_interrupts_the_photo_in_flight() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex, mpsc};
        use std::time::Duration;
        let dir = lcc_testkit::TempDir::new("lcc-run-presets-inflight");
        let (mut s, ids, _lib) = crate::tests_export::library_of_jpegs("run-presets-inflight", 2);
        let out = dir.join("Small");
        s.execute("export.savePreset", &json!({"name": "Small", "params": {"format": "jpeg", "longEdge": 64, "dir": out.to_string_lossy()}}))
            .unwrap();
        // the first decode (the run's shared one) fails, which leaves the photo to its own export, whose decode then
        // blocks, so the photo is in flight when the cancel comes
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (entered_tx, release_rx) = (Mutex::new(entered_tx), Mutex::new(release_rx));
        let calls = AtomicUsize::new(0);
        let inner = s.media.file_loader.clone().expect("a session with file hooks");
        s.media.file_loader = Some(Arc::new(move |path: &str, edge, options| match calls.fetch_add(1, Ordering::SeqCst) {
            0 => Err("the shared decode fails".to_string()),
            1 => {
                entered_tx.lock().unwrap().send(()).ok();
                release_rx.lock().unwrap().recv_timeout(Duration::from_secs(30)).ok();
                Err("released".to_string())
            }
            _ => inner(path, edge, options),
        }));
        let raw: Vec<u64> = ids.iter().map(|p| p.0).collect();
        let prepared = prepare(&mut s, &json!({"presetIds": ["Small"], "ids": raw})).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = mpsc::channel();
        let c = cancel.clone();
        let worker = std::thread::spawn(move || {
            let report = prepared.run(&c, &mut |_, _| {});
            done_tx.send((report.cancelled, report.files.len())).ok();
        });
        entered_rx.recv_timeout(Duration::from_secs(30)).expect("the first photo is in flight");
        cancel.store(true, Ordering::Relaxed);
        let result = done_rx.recv_timeout(Duration::from_secs(10));
        // (let the photo in flight go whatever happened, so the run ends)
        release_tx.send(()).ok();
        let (cancelled, files) = result.expect("the run leaves within moments of the cancel, the photo in flight still stuck");
        worker.join().unwrap();
        assert!(cancelled);
        assert_eq!(files, 0, "the photo in flight wrote nothing");
        assert!(std::fs::read_dir(&out).map(|d| d.count()).unwrap_or(0) == 0, "nothing was written");
    }

    /// A cancel ends the shared decode's wait for memory (FX-220): the run leaves at once though the first photo is
    /// still waiting for the export memory, and writes nothing. The decode takes its memory from the same gate as the
    /// export, and an uninterruptible wait for it would have made the cancel wait for whoever holds it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_cancel_ends_the_wait_for_memory_of_the_shared_decode() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, mpsc};
        use std::time::Duration;
        let dir = lcc_testkit::TempDir::new("lcc-run-presets-gatewait");
        let mut s = session_with_presets(&dir);
        let ids: Vec<u64> = s.visible_cloned().iter().take(2).map(|p| p.0).collect();
        let prepared = prepare(&mut s, &json!({"presetIds": ["Small", "Smaller"], "ids": ids})).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        // every other photo of the process waits for memory while this test holds the gate: the first photo of the
        // run is then waiting for its memory when the cancel comes
        let gate = crate::memory::export_gate();
        let held = gate.acquire(gate.usage().1);
        let c = cancel.clone();
        let worker = std::thread::spawn(move || {
            let report = prepared.run(&c, &mut |done, _| {
                if done == 0 {
                    started_tx.send(()).ok();
                }
            });
            done_tx.send((report.cancelled, report.files.len())).ok();
        });
        started_rx.recv_timeout(Duration::from_secs(30)).expect("the run starts");
        std::thread::sleep(Duration::from_millis(200));
        cancel.store(true, Ordering::Relaxed);
        let result = done_rx.recv_timeout(Duration::from_secs(10));
        // (give the memory back whatever happened, so the run and the other tests can go on)
        drop(held);
        let (cancelled, files) = result.expect("the run leaves within moments of the cancel, the first photo still waiting for memory");
        worker.join().unwrap();
        assert!(cancelled);
        assert_eq!(files, 0, "nothing was written");
        std::thread::sleep(Duration::from_millis(300));
        for name in ["Small", "Smaller"] {
            let written = std::fs::read_dir(dir.join(name)).map(|d| d.count()).unwrap_or(0);
            assert_eq!(written, 0, "{name}: nothing was written");
        }
    }

    /// A run's presets of a photo whose decoder panics (FX-220): that photo fails for each preset, with the panic as
    /// its error, and the run goes on with the others instead of ending ("stopped unexpectedly", nothing marked
    /// exported, no plug-in hooks). Every decode, the shared one included, holds the export memory gate.
    #[test]
    fn a_decoder_panic_is_that_photos_error_and_the_run_goes_on() {
        use std::sync::{Arc, Mutex};
        let dir = lcc_testkit::TempDir::new("lcc-run-presets-panic");
        let (mut s, ids, _lib) = crate::tests_export::library_of_jpegs("run-presets-panic", 3);
        for (name, edge) in [("Small", 64), ("Smaller", 48)] {
            let d = dir.join(name);
            s.execute("export.savePreset", &json!({"name": name, "params": {"format": "jpeg", "longEdge": edge, "dir": d.to_string_lossy()}}))
                .unwrap();
        }
        let held = Arc::new(Mutex::new(Vec::new()));
        let h = held.clone();
        crate::tests_export::decoder_panics_on(&mut s, "IMG_2.jpg", move |bytes| h.lock().unwrap().push(bytes));
        let raw: Vec<u64> = ids.iter().map(|p| p.0).collect();
        let r = s.execute("export.runPresets", &json!({"presetIds": ["Small", "Smaller"], "ids": raw})).expect("the run ends, not in the panic");
        assert_eq!((r["photos"].as_u64(), r["written"].as_u64(), r["cancelled"].as_bool()), (Some(3), Some(4), Some(false)), "{r}");
        assert_eq!(r["decodes"], 2, "the two photos that decode: {r}");
        for p in r["presets"].as_array().unwrap() {
            let files = p["files"].as_array().unwrap();
            let failed: Vec<_> = files.iter().filter(|f| f.get("error").is_some()).collect();
            assert_eq!(failed.len(), 1, "{p}");
            assert_eq!((failed[0]["photo"].as_u64(), failed[0]["file"].as_str()), (Some(ids[1].0), Some("IMG_2.jpg")), "{p}");
            let why = failed[0]["error"].as_str().unwrap_or_default();
            assert!(why.contains("failed unexpectedly") && why.contains("decoder bug"), "{p}");
            assert_eq!(files.len(), 3, "{p}");
        }
        // the photos that exported are marked, the one that failed is not
        let exported = |i: usize| s.catalog.photo(ids[i]).unwrap().exported.is_some();
        assert_eq!((exported(0), exported(1), exported(2)), (true, false, true));
        // each decode held the export memory
        let held = held.lock().unwrap();
        assert!(!held.is_empty() && held.iter().all(|b| *b > 0), "{held:?}");
    }
}
