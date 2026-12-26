//! Edit In (P4.4): external editor presets (`editors.json`), `photo.editIn`, `photo.openAsLayers` (layered PSD/PSB via `lcc-psd`), and PhotoCraft `--control` handoff.
//! Sources: own design; PSD layout from Adobe's public file format specification (via lcc-psd).

use std::path::{Path, PathBuf};

use lcc_catalog::{PhotoId, Source};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, bool_or, cmd, has_active, has_selection, str_param};
use crate::export_warnings::put_warnings;
use crate::{Result, Session};

pub mod editor;
pub mod link;
pub use link::stack_derived;

const EDITABLE: &[&str] = &["jpg", "jpeg", "tif", "tiff", "png", "psd", "psb", "webp"];
pub(crate) const MAX_LAYERS: usize = 64;
/// Max 16-bit canvas*layers pixels in memory for Open as Layers.
pub(crate) const MAX_LAYER_PIXELS: u64 = 800_000_000;
/// PSD v1 max side; larger documents use PSB.

/// How Edit In hands the photo over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    /// Render a copy with the edits (the only choice for raws).
    #[default]
    CopyWithAdjustments,
    /// Copy the original file, without the edits.
    Copy,
    /// The original file itself.
    Original,
    /// The photo's own file, whatever the app reads (a raw included): Lightroom's *Open Source
    /// File*. Nothing is made and the library is not touched.
    #[serde(rename = "sourceFile")]
    Source,
}

/// What Photo ▸ Edit In shows for a saved preset ([`EditorPreset::menu`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
    /// One item, *Edit in <name>*, handing over what the preset's mode says (a raw developer
    /// such as DxO PhotoLab).
    Single,
    /// Lightroom's choices: Edit a Copy with Adjustments, Edit a Copy, Edit Original (Open Source
    /// File on a raw).
    Choices,
    /// The preset's own items, each with its label and launch arguments (a denoiser's *Process
    /// with the Latest Settings*, *Process Immediately*, *Preview and Process*).
    Actions,
}

impl Menu {
    /// Defaults to `Choices` on unrecognized field for backwards compatibility with older `editors.json`.
    pub fn of(field: &str) -> Menu {
        match field {
            "single" => Menu::Single,
            "actions" => Menu::Actions,
            _ => Menu::Choices,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Menu::Single => "single",
            Menu::Choices => "choices",
            Menu::Actions => "actions",
        }
    }
}

pub const MAX_ACTIONS: usize = 8;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Action {
    /// What the menu shows.
    pub label: String,
    /// Arguments after the preset's own; one containing `{file}` takes the paths instead of
    /// them going last.
    pub args: Vec<String>,
}

/// File format of a rendered copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Format {
    #[default]
    Tiff,
    /// Layered Photoshop document (lcc-psd).
    Psd,
    /// 8- or 16-bit PNG, the linked XMP packet embedded.
    Png,
    /// Scene-linear OpenEXR (Rec. 2020 primaries): 16-bit half or 32-bit float; the colour space
    /// and tone curve choices don't apply. The linked XMP goes to a `.xmp` sidecar (EXR carries
    /// no metadata packets).
    Exr,
    /// The raw data as a DNG, the edits in its XMP (a raw only: a rendered photo has no raw data
    /// to keep). Bit depth and colour space don't apply.
    Dng,
}

impl Format {
    /// The format's value (case as saved; anything else is `None`).
    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_value::<Self>(serde_json::Value::String(s.into())).ok()
    }

    /// The bit depths `format` offers (as the export dialog's `ExportFormat::bit_depths`): PNG
    /// takes 8/16, TIFF 8/16/32, a layered PSD 8/16 (its writer has no float), EXR 16/32, and a
    /// DNG keeps the raw data's own (no choice). `None` = no choice.
    pub fn bit_depths(self) -> &'static [u8] {
        match self {
            Format::Tiff => &[16, 8, 32],
            Format::Psd => &[16, 8],
            Format::Png => &[8, 16],
            Format::Exr => &[16, 32],
            Format::Dng => &[],
        }
    }

    /// Whether `bit_depth` is one `format` takes (a DNG takes none: any depth is accepted and
    /// ignored, so an older `editors.json` with a depth next to a DNG still reads).
    fn takes_depth(self, bit_depth: u8) -> bool {
        match self {
            Format::Dng => true,
            _ => self.bit_depths().contains(&bit_depth),
        }
    }
}

/// A running PhotoCraft to send files to over its control channel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Control {
    pub port: u16,
    /// The file holding PhotoCraft's control token (`--control-token-file`).
    pub token_file: String,
    /// PhotoCraft's automation read root: the file must be inside it.
    pub root: String,
}

/// An external editor preset.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EditorPreset {
    pub name: String,
    /// Application: a program path or name (an app name on macOS); empty = the system's default.
    pub app: String,
    /// Arguments before the file; one containing `{file}` takes the path instead of it going last.
    pub args: Vec<String>,
    pub format: Format,
    /// `srgb`, `adobeRgb`, `displayP3`, `proPhoto` or `rec2020`. Not used by an EXR or DNG copy.
    pub color_space: String,
    /// 8, 16 or 32 as the format takes ([`Format::bit_depths`]).
    pub bit_depth: u8,
    pub mode: Mode,
    /// File name template (`{name}` = the original's name without extension).
    pub naming: String,
    /// Stack the new file on the original.
    pub stack: bool,
    /// Hand an Edit a Copy / Edit Original file an XMP sidecar too (metadata and edits, merged
    /// into one that is already there): a raw developer that reads Lightroom-style sidecars. A
    /// rendered copy carries its XMP in the file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub xmp: bool,
    /// What its menu shows: `choices`, `single` or `actions` ([`Menu`]).
    pub menu: String,
    /// The items of an `actions` menu.
    pub actions: Vec<Action>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control: Option<Control>,
}

impl Default for EditorPreset {
    fn default() -> Self {
        EditorPreset {
            name: String::new(),
            app: String::new(),
            args: Vec::new(),
            format: Format::Tiff,
            color_space: "adobeRgb".into(),
            bit_depth: 16,
            mode: Mode::CopyWithAdjustments,
            naming: "{name}-Edit".into(),
            stack: true,
            xmp: false,
            menu: Menu::Choices.as_str().into(),
            actions: Vec::new(),
            control: None,
        }
    }
}

impl EditorPreset {
    fn validate(&self) -> std::result::Result<(), String> {
        lcc_actions::validate_name(&self.name)?;
        space(&self.color_space)?;
        if !self.format.takes_depth(self.bit_depth) {
            let depths: Vec<String> = self.format.bit_depths().iter().map(|d| d.to_string()).collect();
            return Err(format!("bit depth {} for {} (one of {})", self.bit_depth, format_name(self.format), depths.join(", ")));
        }
        if self.naming.trim().is_empty() || self.naming.contains(['/', '\\']) || self.naming.len() > 200 {
            return Err("the file name template must be a plain name".into());
        }
        if !matches!(self.menu.as_str(), "single" | "choices" | "actions") {
            return Err(format!("unknown menu `{}` (single, choices, actions)", self.menu));
        }
        check_args(&self.args)?;
        if self.actions.len() > MAX_ACTIONS {
            return Err(format!("at most {MAX_ACTIONS} menu items"));
        }
        for a in &self.actions {
            lcc_actions::validate_name(&a.label).map_err(|_| "a menu item's label is empty, too long or holds control characters".to_string())?;
            check_args(&a.args)?;
        }
        Ok(())
    }
}

fn check_args(args: &[String]) -> std::result::Result<(), String> {
    if args.len() > 32 || args.iter().any(|a| a.len() > 1000) {
        return Err("too many or too long arguments".into());
    }
    Ok(())
}

/// Built-in presets: the system's editor for TIFFs, and PhotoCraft with layered PSDs.
pub fn builtin_presets() -> Vec<EditorPreset> {
    vec![
        EditorPreset { name: "External Editor".into(), ..Default::default() },
        EditorPreset {
            name: "PhotoCraft".into(),
            app: "photocraft".into(),
            format: Format::Psd,
            color_space: "proPhoto".into(),
            ..Default::default()
        },
    ]
}

pub(crate) fn space(s: &str) -> std::result::Result<lcc_pipeline::OutputSpace, String> {
    Ok(match s {
        "srgb" | "sRGB" => lcc_pipeline::OutputSpace::Srgb,
        "adobeRgb" => lcc_pipeline::OutputSpace::AdobeRgb,
        "displayP3" => lcc_pipeline::OutputSpace::DisplayP3,
        "proPhoto" | "prophoto" => lcc_pipeline::OutputSpace::ProPhoto,
        "rec2020" | "rec.2020" | "bt2020" => lcc_pipeline::OutputSpace::Rec2020,
        other => return Err(format!("unknown colour space `{other}` (srgb, adobeRgb, displayP3, proPhoto, rec2020)")),
    })
}

/// The format's name as errors and the commands show it.
pub(crate) fn format_name(f: Format) -> &'static str {
    match f {
        Format::Tiff => "TIFF",
        Format::Psd => "PSD",
        Format::Png => "PNG",
        Format::Exr => "OpenEXR",
        Format::Dng => "DNG",
    }
}

/// The user's presets (read from `editors.json` on first use; a damaged file is an error and is
/// not written over).
/// The user's saved presets, read without changing the session (the menu lists them): those read
/// for the session already, else `editors.json`.
pub fn presets_of(s: &Session) -> std::result::Result<Vec<EditorPreset>, String> {
    match &s.workflow.editors {
        Some(v) => Ok(v.clone()),
        None => read_presets(s.workflow.editors_file.as_deref()),
    }
}

/// Where the session keeps its saved presets (`None`: in memory only).
pub fn presets_file(s: &Session) -> Option<&Path> {
    s.workflow.editors_file.as_deref()
}

/// `editors.json` in `file` (nothing saved yet when there is none).
fn read_presets(file: Option<&Path>) -> std::result::Result<Vec<EditorPreset>, String> {
    let Some(f) = file else { return Ok(Vec::new()) };
    let b = match std::fs::read(f) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{} can't be read: {e}", f.display())),
    };
    if b.len() > 1 << 20 {
        return Err(format!("{} is too large", f.display()));
    }
    serde_json::from_slice::<Vec<EditorPreset>>(&b).map_err(|e| format!("{} can't be read: {e}", f.display()))
}

fn user_presets(s: &mut Session, cmd: &str) -> Result<Vec<EditorPreset>> {
    if let Some(v) = &s.workflow.editors {
        return Ok(v.clone());
    }
    let list = read_presets(s.workflow.editors_file.as_deref()).map_err(|e| bad(cmd, e))?;
    s.workflow.editors = Some(list.clone());
    Ok(list)
}

fn store_presets(s: &mut Session, cmd: &str, list: Vec<EditorPreset>) -> Result<()> {
    if let Some(f) = &s.workflow.editors_file {
        let bytes = serde_json::to_vec_pretty(&list).map_err(|e| bad(cmd, e.to_string()))?;
        if let Some(d) = f.parent() {
            std::fs::create_dir_all(d).map_err(|e| bad(cmd, format!("can't create {}: {e}", d.display())))?;
        }
        // temp file + rename; a failed write (full disk) removes the temp file
        lcc_catalog::safe_file::write_atomic(f, &bytes).map_err(|e| bad(cmd, format!("can't write {}: {e}", f.display())))?;
    }
    s.workflow.editors = Some(list);
    Ok(())
}

/// The commands whose parameters can choose a program for the app to start, and those parameters
/// (the last three are the desktop app's Edit In menu commands).
const PROGRAM_PARAMS: [(&str, &[&str]); 6] = [
    ("photo.editIn", &["app", "args", "control"]),
    ("photo.openAsLayers", &["app", "args", "control"]),
    ("editIn.savePreset", &["app", "args", "control"]),
    ("photo.editInPhotoCraft", &["app"]),
    ("photo.editInExternal", &["app"]),
    ("photo.openOriginalInExternal", &["app"]),
];

/// What of a preset chooses the program the app starts, and how it is started.
fn program_of(p: &EditorPreset) -> (String, Vec<String>, Option<Control>, Vec<Vec<String>>) {
    (p.app.clone(), p.args.clone(), p.control.clone(), p.actions.iter().map(|a| a.args.clone()).collect())
}

/// `Err` when running `command` with `params` would choose a program for the app to start.
///
/// MCP, the control channel and action playback ask this before they run a command: a request
/// there may come from an agent acting on text it didn't write (a caption, a keyword, a server's
/// data), so the program comes only from what the user set up (a saved Edit In preset, Settings ▸
/// External Editing). The command line and the app's own dialogs don't ask. `editIn.savePreset`
/// is refused only when the preset's program would change, so its other fields can still be saved.
pub fn refuse_program_choice(s: &mut Session, command: &str, params: &Value) -> std::result::Result<(), String> {
    let Some((_, keys)) = PROGRAM_PARAMS.iter().find(|(c, _)| *c == command) else { return Ok(()) };
    let chosen = if command == "editIn.savePreset" {
        let Ok(new) = serde_json::from_value::<EditorPreset>(params.clone()) else { return Ok(()) }; // the command reports it
        let name = new.name.trim();
        let old = user_presets(s, command).map_err(|e| e.to_string())?.into_iter().find(|x| x.name == name).unwrap_or_default();
        program_of(&new) != program_of(&old)
    } else {
        keys.iter().any(|k| params.get(*k).is_some_and(|v| !v.is_null()))
    };
    if !chosen {
        return Ok(());
    }
    let named = keys.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", ");
    Err(format!(
        "{command}: {named} choose the program the app starts, so they can be given only on the command line or in the app's \
         own dialogs, not over MCP, the control channel or in an action. Use a saved Edit In preset (`preset`; Photo ▸ Edit In \
         ▸ Edit In Presets…) or the editor set in Settings ▸ External Editing."
    ))
}

fn presets(s: &mut Session, _: &Value) -> Result<Value> {
    let user = user_presets(s, "editIn.presets")?;
    Ok(json!({"builtin": builtin_presets(), "user": user}))
}

fn save_preset(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "editIn.savePreset";
    let mut pr: EditorPreset = serde_json::from_value(p.clone()).map_err(|e| bad(C, e.to_string()))?;
    pr.name = pr.name.trim().to_string();
    pr.validate().map_err(|e| bad(C, e))?;
    if builtin_presets().iter().any(|b| b.name == pr.name) {
        return Err(bad(C, format!("`{}` is a built-in preset: choose another name", pr.name)));
    }
    let mut list = user_presets(s, C)?;
    match list.iter().position(|x| x.name == pr.name) {
        Some(i) => {
            if let Some(x) = list.get_mut(i) {
                *x = pr.clone();
            }
        }
        None if list.len() >= 100 => return Err(bad(C, "at most 100 presets")),
        None => list.push(pr.clone()),
    }
    store_presets(s, C, list)?;
    serde_json::to_value(pr).map_err(|e| bad(C, e.to_string()))
}

fn delete_preset(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "editIn.deletePreset";
    let name = str_param(p, "name").map(str::trim).ok_or_else(|| bad(C, "missing `name`"))?.to_string();
    let mut list = user_presets(s, C)?;
    let n = list.len();
    list.retain(|x| x.name != name);
    if list.len() == n {
        return Err(bad(C, format!("no preset `{name}`")));
    }
    store_presets(s, C, list)?;
    Ok(json!({"deleted": name}))
}

/// The preset `p` names (default: the first built-in), with the fields `p` gives on top.
fn resolve(s: &mut Session, p: &Value, cmd: &str) -> Result<EditorPreset> {
    let base = match str_param(p, "preset").map(str::trim) {
        Some(n) => builtin_presets()
            .into_iter()
            .chain(user_presets(s, cmd)?)
            .find(|x| x.name == n)
            .ok_or_else(|| bad(cmd, format!("no Edit In preset `{n}` (editIn.presets lists them)")))?,
        None => builtin_presets().into_iter().next().unwrap_or_default(),
    };
    let mut v = serde_json::to_value(&base).map_err(|e| bad(cmd, e.to_string()))?;
    for k in ["app", "args", "format", "colorSpace", "bitDepth", "mode", "naming", "stack", "xmp", "control", "menu", "actions"] {
        if let (Some(x), Some(o)) = (p.get(k), v.as_object_mut()) {
            o.insert(k.into(), x.clone());
        }
    }
    let pr: EditorPreset = serde_json::from_value(v).map_err(|e| bad(cmd, e.to_string()))?;
    let mut check = pr.clone();
    if check.name.is_empty() {
        check.name = "-".into();
    }
    check.validate().map_err(|e| bad(cmd, e))?;
    Ok(pr)
}

/// The folder a photo's copies go to: next to the file, or `dir` (required for demo photos).
fn out_dir(src: &Source, p: &Value, cmd: &str) -> Result<String> {
    if let Some(d) = str_param(p, "dir") {
        return Ok(d.to_string());
    }
    match src {
        Source::File { path } => Ok(Path::new(path).parent().map(|d| d.to_string_lossy().to_string()).unwrap_or_default()),
        Source::Demo { .. } => Err(bad(cmd, "a generated demo photo has no folder: give `dir`")),
    }
}

/// `dir/stem.ext`, or `dir/stem-2.ext`, … when taken.
fn unique_path(dir: &str, stem: &str, ext: &str) -> Result<PathBuf> {
    unique_path_group(dir, stem, &[ext])
}

/// [`unique_path`] for a file with sidecars: `dir/stem.ext` with `dir/stem.<sidecar>` for each of `exts[1..]`, or the
/// first `stem-N` at which none of the names `exts` gives is taken, so a sidecar is named for the file it goes with
/// (FX-235). `exts[0]` is the file's own; the path returned is that file's.
fn unique_path_group(dir: &str, stem: &str, exts: &[&str]) -> Result<PathBuf> {
    unique_path_below(dir, stem, exts, lcc_catalog::safe_file::NUMBERED_NAME_TRIES)
}

/// [`unique_path_group`] trying the numbers below `below` only.
fn unique_path_below(dir: &str, stem: &str, exts: &[&str], below: u32) -> Result<PathBuf> {
    copy_names(dir, stem, exts, below)
        .find(|p| !is_there(p))
        .ok_or_else(|| bad("photo.editIn", format!("no free file name for {stem}.{} in {dir}", exts.first().copied().unwrap_or_default())))
}

/// Whether something has the name `path`: a file, a folder, or a link to nowhere.
fn is_there(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// The names a copy may take, in order: `dir/stem.ext`, `stem-2.ext`, … (numbers below `below`), leaving out those at
/// which a sidecar (`exts[1..]`) is taken. Whether the file's own name is free is for the caller, or the write, to say.
fn copy_names<'a>(dir: &'a str, stem: &'a str, exts: &'a [&'a str], below: u32) -> impl Iterator<Item = PathBuf> + 'a {
    use lcc_catalog::safe_file::{numbered_name, split_extension};
    let first = exts.first().copied().unwrap_or_default();
    std::iter::once(format!("{stem}.{first}")).chain((2..below).map(move |n| numbered_name(stem, Some(first), n))).filter_map(move |name| {
        let sidecar_stem = split_extension(&name).0;
        let free = !exts.iter().skip(1).any(|x| is_there(&Path::new(dir).join(format!("{sidecar_stem}.{x}"))));
        free.then(|| Path::new(dir).join(&name))
    })
}

/// Write `bytes` as a new file, synced, under the first free name of [`copy_names`] → its path. Never over a file that
/// is there, also not one that appeared under the name picked while the copy was rendering.
fn write_new_copy(dir: &str, stem: &str, exts: &[&str], bytes: &[u8], cmd: &str) -> Result<PathBuf> {
    if !dir.is_empty() {
        std::fs::create_dir_all(dir).map_err(|e| bad(cmd, format!("{dir}: {e}")))?;
    }
    lcc_catalog::safe_file::write_new_unique(&mut copy_names(dir, stem, exts, lcc_catalog::safe_file::NUMBERED_NAME_TRIES), bytes)
        .map_err(|e| bad(cmd, format!("{}: {e}", Path::new(dir).join(format!("{stem}.{}", exts.first().copied().unwrap_or_default())).display())))
}

/// How many names an OpenEXR copy tries when another program keeps taking its sidecar's name.
const SIDECAR_TRIES: usize = 8;

/// [`write_new_copy`] of an OpenEXR and its XMP sidecar (`xmp`, when there is one), both new files of one stem: a
/// sidecar name taken meanwhile moves the pair to the next name, and a failed sidecar leaves neither.
fn write_new_with_xmp(dir: &str, stem: &str, bytes: &[u8], xmp: &dyn Fn(&Path) -> Option<String>, cmd: &str) -> Result<PathBuf> {
    for _ in 0..SIDECAR_TRIES {
        let dest = write_new_copy(dir, stem, &["exr", "xmp"], bytes, cmd)?;
        let Some(x) = xmp(&dest).filter(|x| !x.is_empty()) else { return Ok(dest) };
        let sidecar = dest.with_extension("xmp");
        let Err(e) = lcc_catalog::safe_file::write_new(&sidecar, x.as_bytes()) else { return Ok(dest) };
        // (the file just created, not one that was there)
        std::fs::remove_file(&dest).map_err(|r| bad(cmd, format!("{}: {e}; {} could not be removed: {r}", sidecar.display(), dest.display())))?;
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(bad(cmd, format!("{}: {e}", sidecar.display())));
        }
    }
    Err(bad(cmd, format!("no free file name for {stem}.exr and its .xmp in {dir}")))
}

/// The file name stem (no extension) of the copy an editor gets of `ph`, from the naming template:
/// a name every file system takes ([`crate::rename::portable_name`], no longer than [`capped_stem`] leaves it);
/// `{stem}-Edit` when nothing is left.
pub(crate) fn edit_stem(naming: &str, ph: &lcc_catalog::Photo) -> String {
    // (`{name}` is one of the expansion's tokens: a `{name}` inside a title or caption stays as it is)
    let stem = crate::rename::expand_tokens(naming, ph, 1, 3);
    let stem = crate::rename::portable_name(&stem, '_');
    capped_stem(if stem.is_empty() { format!("{}-Edit", crate::rename::portable_name(&stem_of(&ph.file_name), '_')) } else { stem })
}

/// `stem` cut to fit a file system's name length with the longest extension a copy takes (four bytes: `tiff`, `webp`)
/// and what is added after naming ([`crate::rename::cap_stem_bytes`]).
fn capped_stem(stem: String) -> String {
    crate::rename::cap_stem_bytes(stem, 4).0
}

fn stem_of(file_name: &str) -> String {
    Path::new(file_name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "photo".into())
}

/// Whether an editor can open photo `id`'s file itself (Edit a Copy / Edit Original): a JPEG,
/// TIFF, PNG, PSD or WebP on disk. Raws and demo photos only take a copy with the adjustments.
pub fn file_editable(s: &Session, id: PhotoId) -> bool {
    editable_path(s, id, "photo.editIn").is_ok()
}

fn editable_path(s: &Session, id: PhotoId, cmd: &str) -> Result<String> {
    let ph = s.catalog.photo(id).ok_or_else(|| bad(cmd, "no photo"))?;
    let Source::File { path } = &ph.source else {
        return Err(bad(cmd, "a generated demo photo has no file to edit: use mode copyWithAdjustments"));
    };
    let ext = Path::new(path).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if !EDITABLE.contains(&ext.as_str()) {
        return Err(bad(cmd, format!("an editor can't open the {} file itself: use mode copyWithAdjustments", ph.format)));
    }
    Ok(path.clone())
}

/// The photo's own file for Open Source File: whatever the app reads (a raw included), through
/// the gate every hand-over to another program goes through (#2135).
fn source_path(s: &Session, id: PhotoId, cmd: &str) -> Result<PathBuf> {
    let ph = s.catalog.photo(id).ok_or_else(|| bad(cmd, "no photo"))?;
    let Source::File { path } = &ph.source else {
        return Err(bad(cmd, "a generated demo photo has no file to open"));
    };
    crate::open_path::openable(path, &ph.file_name).map(PathBuf::from).map_err(|e| bad(cmd, e))
}

/// Stack the edited version `new` like Lightroom: directly above the photo it was made from,
/// inside that photo's stack when it has one (a re-edit of a version joins the same stack), else
/// a new `[new, on]` stack. An edit of an unstacked virtual copy also takes in its master (or joins
/// the master's stack). Expanded so the versions show.
pub(crate) fn stack_edit(s: &mut Session, new: PhotoId, on: PhotoId) -> Result<()> {
    let master = s.catalog.photo(on).and_then(|p| p.copy_of).filter(|m| s.catalog.photo(*m).is_some());
    let op = match (s.catalog.stack_of(on).is_some(), master) {
        // an unstacked virtual copy: the edit and the copy go directly above the master, in the
        // master's stack or a new one
        (false, Some(m)) => match s.catalog.stack_of(m).cloned() {
            Some(st) => {
                let mut photos: Vec<PhotoId> = st.photos.iter().copied().filter(|p| *p != new && *p != on).collect();
                let at = photos.iter().position(|p| *p == m).unwrap_or(0);
                photos.splice(at..at, [new, on]);
                let mut ops = s.catalog.remove_from_stacks_ops(&[new]);
                ops.retain(|o| !matches!(o, lcc_catalog::Op::SetStack { id, .. } | lcc_catalog::Op::RemoveStack { id } if *id == st.id));
                ops.push(lcc_catalog::Op::SetStack { id: st.id, photos, collapsed: false });
                Some(lcc_catalog::Op::Batch { ops })
            }
            None => s.catalog.group_ops(new, &[on, m], false),
        },
        _ => s.catalog.insert_above_ops(new, on, false),
    };
    match op {
        Some(op) => s.commit("Stack Edit", op),
        None => Ok(()),
    }
}

/// Add `path` to the library (stacked on `on` when asked) and select it. → the new photo
fn add_and_stack(s: &mut Session, path: &Path, on: PhotoId, stack: bool, cmd: &str) -> Result<u64> {
    let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]}))?;
    let new =
        r["imported"].get(0).and_then(Value::as_u64).ok_or_else(|| bad(cmd, format!("{} could not be added to the catalog", path.display())))?;
    // the round trip keeps the catalog's metadata (rating, label, title, keywords, camera…),
    // whatever the file format could carry
    if let Some(from) = s.catalog.photo(on).cloned() {
        let nid = PhotoId(new);
        let ops = vec![
            lcc_catalog::Op::SetRating { id: nid, rating: from.rating },
            lcc_catalog::Op::SetLabel { id: nid, label: from.label },
            lcc_catalog::Op::SetMeta { id: nid, meta: Box::new(from.meta.clone()) },
        ];
        s.commit("Edit In", lcc_catalog::Op::Batch { ops })?;
    }
    if stack {
        // import may already have stacked it from the file's DerivedFrom link: this places it
        // directly above `on` either way
        stack_edit(s, PhotoId(new), on)?;
    }
    s.selection = crate::Selection::single(PhotoId(new));
    Ok(new)
}

/// Edit a Copy: the same bytes as the original, so import would call it a duplicate. Add it as
/// its own photo instead (metadata kept, edits not: the editor gets the unedited file), stacked
/// on the original and selected. → the new photo
fn add_copy(s: &mut Session, ph: &lcc_catalog::Photo, dest: &Path, stack: bool) -> Result<u64> {
    let new = s.catalog.alloc_photo_id();
    let mut q = ph.clone();
    q.id = new;
    q.source = Source::File { path: dest.to_string_lossy().to_string() };
    q.file_name = dest.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
    q.content_hash = q.content_hash.map(|h| format!("{h}:dup{}", new.0));
    q.develop = q.import_look.clone().unwrap_or_default();
    (q.edited, q.copy_of, q.copy_name, q.sha1, q.xmp) = (None, None, None, None, None);
    q.history.clear();
    q.versions.clear();
    s.commit("Edit a Copy", lcc_catalog::Op::AddPhoto { photo: Box::new(q) })?;
    if stack {
        stack_edit(s, new, ph.id)?;
    }
    s.selection = crate::Selection::single(new);
    Ok(new.0)
}

/// A photo rendered with its edits: 16-bit RGB samples in `space`, and the profile.
struct Rendered16 {
    width: u32,
    height: u32,
    rgb: Vec<u16>,
    icc: Option<Vec<u8>>,
}

/// [`crate::export::export_photo`] for a copy Edit In makes: what the export reports without failing (a plug-in filter
/// or Lens Blur skipped, metadata left out) goes to `warnings`, for the command's result.
fn render_export(
    s: &mut Session,
    id: PhotoId,
    opts: &crate::export::ExportOptions,
    warnings: &mut Vec<String>,
    cmd: &str,
) -> Result<crate::export::Exported> {
    let mut e = crate::export::export_photo(s, id, opts, 1).map_err(|e| bad(cmd, e))?;
    warnings.append(&mut e.warnings);
    Ok(e)
}

fn render16(s: &mut Session, id: PhotoId, space: lcc_pipeline::OutputSpace, warnings: &mut Vec<String>, cmd: &str) -> Result<Rendered16> {
    let opts = crate::export::ExportOptions {
        format: crate::export::ExportFormat::Tiff,
        bit_depth: Some(16),
        color_space: space,
        tiff_compression: crate::export::TiffCompression::None,
        metadata: crate::export::MetadataPolicy::None,
        ..Default::default()
    };
    let e = render_export(s, id, &opts, warnings, cmd)?;
    decode_tiff16(&e.contents().map_err(|e| bad(cmd, e))?).map_err(|e| bad(cmd, format!("photo {}: {e}", id.0)))
}

/// Our own 16-bit RGB(A) TIFF back to samples (alpha dropped).
fn decode_tiff16(bytes: &[u8]) -> std::result::Result<Rendered16, String> {
    use tiff::decoder::{Decoder, DecodingResult, Limits};
    let mut d = Decoder::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?.with_limits(Limits::unlimited());
    let (w, h) = d.dimensions().map_err(|e| e.to_string())?;
    let spp = match d.colortype().map_err(|e| e.to_string())? {
        tiff::ColorType::RGB(16) => 3,
        tiff::ColorType::RGBA(16) => 4,
        other => return Err(format!("unexpected render layout {other:?}")),
    };
    let icc = d.get_tag_u8_vec(tiff::tags::Tag::Unknown(34675)).ok();
    let DecodingResult::U16(v) = d.read_image().map_err(|e| e.to_string())? else {
        return Err("unexpected render sample format".into());
    };
    let n = (w as usize).saturating_mul(h as usize);
    if v.len() < n.saturating_mul(spp) {
        return Err("render is short".into());
    }
    let rgb = if spp == 3 { v } else { v.as_chunks::<4>().0.iter().flat_map(|p| p.iter().take(3).copied()).collect() };
    Ok(Rendered16 { width: w, height: h, rgb, icc })
}

/// A photo rendered with its edits as linear float samples in `space` (a 32-bit float copy's
/// pixels): rendered through the float export, decoded back.
struct RenderedF32 {
    width: u32,
    height: u32,
    rgb: Vec<f32>,
    icc: Option<Vec<u8>>,
}

fn render32(s: &mut Session, id: PhotoId, space: lcc_pipeline::OutputSpace, warnings: &mut Vec<String>, cmd: &str) -> Result<RenderedF32> {
    let opts = crate::export::ExportOptions {
        format: crate::export::ExportFormat::Tiff,
        bit_depth: Some(32),
        color_space: space,
        tiff_compression: crate::export::TiffCompression::None,
        metadata: crate::export::MetadataPolicy::None,
        ..Default::default()
    };
    let e = render_export(s, id, &opts, warnings, cmd)?;
    decode_tiff_f32(&e.contents().map_err(|e| bad(cmd, e))?).map_err(|e| bad(cmd, format!("photo {}: {e}", id.0)))
}

/// Our own 32-bit float RGB(A) TIFF back to samples (alpha dropped).
fn decode_tiff_f32(bytes: &[u8]) -> std::result::Result<RenderedF32, String> {
    use tiff::decoder::{Decoder, DecodingResult, Limits};
    let mut d = Decoder::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?.with_limits(Limits::unlimited());
    let (w, h) = d.dimensions().map_err(|e| e.to_string())?;
    let spp = match d.colortype().map_err(|e| e.to_string())? {
        tiff::ColorType::RGB(32) => 3,
        tiff::ColorType::RGBA(32) => 4,
        other => return Err(format!("unexpected render layout {other:?}")),
    };
    let icc = d.get_tag_u8_vec(tiff::tags::Tag::Unknown(34675)).ok();
    let DecodingResult::F32(v) = d.read_image().map_err(|e| e.to_string())? else {
        return Err("unexpected render sample format".into());
    };
    let n = (w as usize).saturating_mul(h as usize);
    if v.len() < n.saturating_mul(spp) {
        return Err("render is short".into());
    }
    let rgb = if spp == 3 { v } else { v.as_chunks::<4>().0.iter().flat_map(|p| p.iter().take(3).copied()).collect() };
    Ok(RenderedF32 { width: w, height: h, rgb, icc })
}

/// A layered document's bytes and the extension its version goes by.
#[derive(Debug)]
pub(crate) struct LayeredDocument {
    pub bytes: Vec<u8>,
    /// `psd`, or `psb` when a PSD could not hold it.
    pub extension: &'static str,
}

/// 16-bit samples as the pixels of a PSD of 8 or 16 bits.
pub(crate) fn psd_pixels(v: Vec<u16>, eight: bool) -> lcc_psd::PixelData {
    if eight {
        lcc_psd::PixelData::Rgba8(v.into_iter().map(|x| ((u32::from(x) * 255 + 32_767) / 65_535) as u8).collect())
    } else {
        lcc_psd::PixelData::Rgba16(v)
    }
}

/// Serialize `b` (a PSB where a PSD cannot hold the document), stopping when `keep_going` says so.
pub(crate) fn layered_document(b: lcc_psd::PsdBuilder, keep_going: &dyn Fn() -> bool) -> std::result::Result<LayeredDocument, String> {
    let file = b.large_document_if_needed().build_cancellable(keep_going).map_err(|e| e.to_string())?;
    let extension = if file.header.version.is_psb() { "psb" } else { "psd" };
    Ok(LayeredDocument { bytes: file.to_bytes().map_err(|e| e.to_string())?, extension })
}

/// A layered PSD (PSB when a PSD cannot hold it): `layers` bottom to top, each centred on a
/// canvas as large as the largest, and the composite (layers are opaque: the topmost covering a
/// pixel shows; uncovered pixels are transparent, over white).
fn layered_psd(
    layers: &[(String, Rendered16)],
    depth: u8,
    icc: Option<Vec<u8>>,
    xmp: Option<String>,
) -> std::result::Result<LayeredDocument, String> {
    let w = layers.iter().map(|(_, r)| r.width).max().unwrap_or(0);
    let h = layers.iter().map(|(_, r)| r.height).max().unwrap_or(0);
    if w == 0 || h == 0 {
        return Err("nothing to write".into());
    }
    let canvas = (w as usize).saturating_mul(h as usize);
    // white under the transparency, for a reader that takes only the colour
    let mut comp = [u16::MAX, u16::MAX, u16::MAX, 0].repeat(canvas);
    // RLE: what every reader takes (ours reads no ZIP composites)
    let eight = depth == 8;
    let mut b = lcc_psd::PsdBuilder::new(w, h).depth(if eight { 8 } else { 16 });
    if let Some(icc) = icc {
        b = b.icc_profile(icc);
    }
    if let Some(x) = xmp {
        b = b.resource(lcc_psd::ImageResource::new(lcc_psd::resources::ids::XMP, x.into_bytes()));
    }
    for (name, r) in layers {
        let (lw, lh) = (r.width as usize, r.height as usize);
        let (left, top) = ((w - r.width) / 2, (h - r.height) / 2);
        let mut px = Vec::with_capacity(lw.saturating_mul(lh).saturating_mul(4));
        for (i, c) in r.rgb.as_chunks::<3>().0.iter().take(lw.saturating_mul(lh)).enumerate() {
            px.extend_from_slice(c);
            px.push(u16::MAX);
            let (x, y) = (left as usize + i % lw.max(1), top as usize + i / lw.max(1));
            if let Some(o) = comp.get_mut((y * w as usize + x) * 4..(y * w as usize + x) * 4 + 4) {
                o.copy_from_slice(&[c[0], c[1], c[2], u16::MAX]);
            }
        }
        let left = i32::try_from(left).map_err(|_| "too large")?;
        let top = i32::try_from(top).map_err(|_| "too large")?;
        b.push_layer(lcc_psd::LayerSpec::new(name.clone(), left, top, r.width, r.height, psd_pixels(px, eight)));
    }
    b.composite(psd_pixels(comp, eight));
    layered_document(b, &|| true)
}

fn xmp_of(s: &Session, id: PhotoId) -> Option<String> {
    let ph = s.catalog.photo(id)?;
    let o = crate::export::ExportOptions::default();
    crate::export::export_metadata(ph, &s.catalog, &o).map(|m| lcc_meta::write_xmp(&m, None))
}

/// The XMP packet of an edit made from `id`: its metadata plus a fresh document id and the
/// `xmpMM:DerivedFrom` link to the source ([`link`]).
fn linked_xmp(s: &Session, id: PhotoId, seed: &str) -> Option<String> {
    let ph = s.catalog.photo(id)?;
    let packet = xmp_of(s, id).unwrap_or_else(|| lcc_meta::write_xmp(&lcc_meta::Metadata::default(), None));
    let from = link::source_document_id(ph);
    Some(link::add_link(&packet, &link::new_document_id(seed), &from, &ph.file_name))
}

/// A TIFF of `id` rendered with its edits (8 or 16 bits in `space`, or 32-bit float linear), with
/// the export metadata (EXIF) and the linked XMP packet.
fn linked_tiff(
    s: &mut Session,
    id: PhotoId,
    space: lcc_pipeline::OutputSpace,
    depth: u8,
    seed: &str,
    warnings: &mut Vec<String>,
    cmd: &str,
) -> Result<Vec<u8>> {
    let ph = s.catalog.photo(id).cloned().ok_or_else(|| bad(cmd, "no photo"))?;
    let meta = crate::export::export_metadata(&ph, &s.catalog, &crate::export::ExportOptions::default());
    let exif = crate::export::exif_block(meta.as_ref()).map_err(|e| bad(cmd, e))?;
    let xmp = linked_xmp(s, id, seed);
    if depth == 32 {
        // 32-bit float TIFF is linear light (as an editor's float files are): rendered through
        // the float export and encoded with the metadata
        let r = render32(s, id, space, warnings, cmd)?;
        let embedded = crate::export::Embedded::new(space, r.icc.clone(), exif, xmp, None);
        let img = lcc_codecs::EncodeImage::new(r.width, r.height, 3, lcc_codecs::Samples::F32(&r.rgb));
        return lcc_codecs::encode_tiff(&img, lcc_codecs::TiffCompression::Deflate, &embedded.encode_meta()).map_err(|e| bad(cmd, e.to_string()));
    }
    let r = render16(s, id, space, warnings, cmd)?;
    let embedded = crate::export::Embedded::new(space, r.icc.clone(), exif, xmp, None);
    let eight: Vec<u8>;
    let img = if depth == 8 {
        eight = r.rgb.iter().map(|x| ((u32::from(*x) * 255 + 32_767) / 65_535) as u8).collect();
        lcc_codecs::EncodeImage::new(r.width, r.height, 3, lcc_codecs::Samples::U8(&eight))
    } else {
        lcc_codecs::EncodeImage::new(r.width, r.height, 3, lcc_codecs::Samples::U16(&r.rgb))
    };
    lcc_codecs::encode_tiff(&img, lcc_codecs::TiffCompression::Deflate, &embedded.encode_meta()).map_err(|e| bad(cmd, e.to_string()))
}

/// A PNG of `id` rendered with its edits (8 or 16 bits in `space`), with the export metadata
/// (EXIF) and the linked XMP packet embedded.
fn linked_png(
    s: &mut Session,
    id: PhotoId,
    space: lcc_pipeline::OutputSpace,
    depth: u8,
    seed: &str,
    warnings: &mut Vec<String>,
    cmd: &str,
) -> Result<Vec<u8>> {
    let r = render16(s, id, space, warnings, cmd)?;
    let ph = s.catalog.photo(id).cloned().ok_or_else(|| bad(cmd, "no photo"))?;
    let meta = crate::export::export_metadata(&ph, &s.catalog, &crate::export::ExportOptions::default());
    let exif = crate::export::exif_block(meta.as_ref()).map_err(|e| bad(cmd, e))?;
    let xmp = linked_xmp(s, id, seed);
    let embedded = crate::export::Embedded::new(space, r.icc.clone(), exif, xmp, None);
    let eight: Vec<u8>;
    let img = if depth == 8 {
        eight = r.rgb.iter().map(|x| ((u32::from(*x) * 255 + 32_767) / 65_535) as u8).collect();
        lcc_codecs::EncodeImage::new(r.width, r.height, 3, lcc_codecs::Samples::U8(&eight))
    } else {
        lcc_codecs::EncodeImage::new(r.width, r.height, 3, lcc_codecs::Samples::U16(&r.rgb))
    };
    lcc_codecs::encode_png(&img, &embedded.encode_meta()).map_err(|e| bad(cmd, e.to_string()))
}

/// A scene-linear OpenEXR of `id` with its edits: Rec. 2020 primaries (the pipeline's working
/// space), 16-bit half or 32-bit float. The colour space choice doesn't apply (a float render is
/// linear).
fn exr_copy(s: &mut Session, id: PhotoId, depth: u8, warnings: &mut Vec<String>, cmd: &str) -> Result<Vec<u8>> {
    let opts = crate::export::ExportOptions {
        format: crate::export::ExportFormat::Exr,
        bit_depth: Some(depth),
        color_space: lcc_pipeline::OutputSpace::Rec2020,
        exr_primaries: crate::export::ExrPrimaries::Rec2020,
        metadata: crate::export::MetadataPolicy::None,
        ..Default::default()
    };
    render_export(s, id, &opts, warnings, cmd)?.into_contents().map_err(|e| bad(cmd, e))
}

/// The raw data as a DNG, the edits in its XMP (the export's DNG path). A raw only: a rendered
/// photo has no raw data to keep.
fn dng_copy(s: &mut Session, id: PhotoId, warnings: &mut Vec<String>, cmd: &str) -> Result<Vec<u8>> {
    let opts = crate::export::ExportOptions { format: crate::export::ExportFormat::Dng, ..Default::default() };
    render_export(s, id, &opts, warnings, cmd)?.into_contents().map_err(|e| bad(cmd, e))
}

/// The mode Lightroom suggests for a photo: Edit Original for a PSD or TIFF (most likely an
/// earlier edit coming back), a rendered copy otherwise.
pub fn suggested_mode(file_name: &str) -> Mode {
    match Path::new(file_name).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).as_deref() {
        Some("psd" | "psb" | "tif" | "tiff") => Mode::Original,
        _ => Mode::CopyWithAdjustments,
    }
}

fn edit_in(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.editIn";
    let pr = resolve(s, p, C)?;
    let id = match p.get("id").and_then(Value::as_u64) {
        Some(i) => PhotoId(i),
        None => s.active().ok_or_else(|| bad(C, "no active photo"))?,
    };
    let ph = s.catalog.photo(id).cloned().ok_or_else(|| bad(C, format!("no photo {}", id.0)))?;
    let stem = edit_stem(&pr.naming, &ph);
    let mut warnings = Vec::new();
    let (path, new) = match pr.mode {
        Mode::Original => (PathBuf::from(editable_path(s, id, C)?), None),
        Mode::Source => (source_path(s, id, C)?, None),
        Mode::Copy => {
            let src = editable_path(s, id, C)?;
            let ext = Path::new(&src).extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
            let dir = out_dir(&ph.source, p, C)?;
            let bytes = std::fs::read(&src).map_err(|e| bad(C, format!("can't read {src}: {e}")))?;
            let dest = write_new_copy(&dir, &stem, &[&ext], &bytes, C)?;
            let n = add_copy(s, &ph, &dest, pr.stack)?;
            (dest, Some(n))
        }
        Mode::CopyWithAdjustments => {
            let space = space(&pr.color_space).map_err(|e| bad(C, e))?;
            let dir = out_dir(&ph.source, p, C)?;
            // (the name picked before the render seeds the copy's document id; the write picks again, so a file that
            // appeared meanwhile is left alone)
            let picked = |ext: &str| unique_path(&dir, &stem, ext).map(|p| p.to_string_lossy().to_string());
            let w = &mut warnings;
            let dest = match pr.format {
                Format::Tiff => {
                    let bytes = linked_tiff(s, id, space, pr.bit_depth, &picked("tif")?, w, C)?;
                    write_new_copy(&dir, &stem, &["tif"], &bytes, C)?
                }
                Format::Png => {
                    let bytes = linked_png(s, id, space, pr.bit_depth, &picked("png")?, w, C)?;
                    write_new_copy(&dir, &stem, &["png"], &bytes, C)?
                }
                Format::Exr => {
                    let bytes = exr_copy(s, id, pr.bit_depth, w, C)?;
                    // EXR carries no metadata packet: the linked XMP goes to a sidecar beside it (its name is
                    // reserved with the file's: the link goes with the file it is named for)
                    write_new_with_xmp(&dir, &stem, &bytes, &|dest| linked_xmp(s, id, &dest.to_string_lossy()), C)?
                }
                Format::Dng => {
                    if ph.kind != lcc_catalog::MediaKind::Raw {
                        return Err(bad(C, "a DNG copy keeps the raw data: give a raw photo, or choose TIFF, PSD, PNG or OpenEXR"));
                    }
                    let bytes = dng_copy(s, id, w, C)?;
                    write_new_copy(&dir, &stem, &["dng"], &bytes, C)?
                }
                Format::Psd => {
                    let r = render16(s, id, space, w, C)?;
                    let icc = r.icc.clone();
                    let xmp = linked_xmp(s, id, &picked("psd")?);
                    let doc = layered_psd(&[(stem_of(&ph.file_name), r)], pr.bit_depth, icc, xmp).map_err(|e| bad(C, e))?;
                    write_new_copy(&dir, &stem, &[doc.extension], &doc.bytes, C)?
                }
            };
            let n = add_and_stack(s, &dest, id, pr.stack, C)?;
            (dest, Some(n))
        }
    };
    let edited = new.unwrap_or(id.0);
    // (+XMP): the file the editor gets also gets the photo's metadata and edits as a sidecar,
    // merged into one that is already there. A rendered copy carries its XMP in the file (the
    // EXR's is beside it), so only a copy of, or the, original file takes the sidecar.
    let mut xmp_error = None;
    if pr.xmp && matches!(pr.mode, Mode::Copy | Mode::Original) {
        match write_edit_sidecar(s, PhotoId(edited), id) {
            Ok(()) => (),
            Err(e) => xmp_error = Some(e),
        }
    }
    let opened = hand_over(s, &pr, &path, edited, p, C)?;
    let mut out = json!({
        "path": path.to_string_lossy(),
        "id": edited,
        "original": id.0,
        "mode": pr.mode,
        "openWith": {"path": path.to_string_lossy(), "app": pr.app, "args": pr.args, "reload": [edited], "preset": pr.name, "control": pr.control},
        "opened": opened,
    });
    if let Some(e) = xmp_error {
        out["xmpError"] = json!(e);
    }
    put_warnings(&mut out, &warnings);
    Ok(out)
}

/// `photo.saveMetadataToFile` for the file the editor gets: its XMP sidecar (metadata and edits),
/// merged into one that is already there (an unreadable one is backed up first). A copy's sidecar
/// also names what it was made from (`xmpMM:DerivedFrom`), so a re-import of the file stacks it.
fn write_edit_sidecar(s: &mut Session, id: PhotoId, original: PhotoId) -> std::result::Result<(), String> {
    use crate::sidecar::{ForeignChange, LEFT_AS_IS_REASON, SidecarSaveOutcome};
    let owners = crate::sidecar::StemOwners::among(&s.catalog, &[id]);
    let saved = match s.save_sidecar_settled(id, &owners, ForeignChange::Overwrite).map_err(|e| e.to_string())? {
        SidecarSaveOutcome::Written(saved) => saved,
        SidecarSaveOutcome::LeftAsIs => return Err(LEFT_AS_IS_REASON.to_string()),
    };
    if id != original
        && let Some(packet) = (|| {
            let bytes = std::fs::read(&saved.path).ok()?;
            if bytes.len() > (1 << 20) {
                return None;
            }
            let text = String::from_utf8(bytes).ok()?;
            let ph = s.catalog.photo(original)?;
            let from = link::source_document_id(ph);
            Some(link::add_link(&text, &link::new_document_id(&saved.path.to_string_lossy()), &from, &ph.file_name))
        })()
        && lcc_catalog::safe_file::write_atomic(&saved.path, packet.as_bytes()).is_ok()
    {
        s.note_sidecar_write(&saved.path, packet.as_bytes());
        // (the link rewrote the file the save had recorded the photo in step with)
        s.record_xmp_stamps(&[id], false);
    }
    Ok(())
}

fn open_as_layers(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.openAsLayers";
    let pr = resolve(s, &json!({"preset": str_param(p, "preset").unwrap_or("PhotoCraft")}), C)?;
    let ids: Vec<PhotoId> = s.targets(p)?.into_iter().filter(|i| s.catalog.photo(*i).is_some()).collect();
    if ids.len() < 2 {
        return Err(bad(C, "select at least two photos"));
    }
    if ids.len() > MAX_LAYERS {
        return Err(bad(C, format!("at most {MAX_LAYERS} photos")));
    }
    let space = space(str_param(p, "colorSpace").unwrap_or(&pr.color_space)).map_err(|e| bad(C, e))?;
    let depth = match p.get("bitDepth").and_then(Value::as_u64) {
        None => pr.bit_depth,
        Some(8) => 8,
        Some(16) => 16,
        Some(d) => return Err(bad(C, format!("bit depth {d} (8 or 16)"))),
    };
    // memory: the canvas is as large as the largest photo, one copy per layer
    let mut long = (0f64, 0f64);
    for id in &ids {
        if let Some(ph) = s.catalog.photo(*id) {
            let (w, h) = crate::export::output_size(ph, &crate::export::ExportOptions::default());
            long = (long.0.max(w as f64), long.1.max(h as f64));
        }
    }
    let total = long.0 * long.1 * ids.len() as f64;
    if total > MAX_LAYER_PIXELS as f64 {
        return Err(bad(C, format!("{} photos of up to {:.0}×{:.0} px are too large to open as layers at once", ids.len(), long.0, long.1)));
    }
    let first = ids.first().copied().ok_or_else(|| bad(C, "no photos"))?;
    let on = s.active().filter(|a| ids.contains(a)).unwrap_or(first);
    let ph = s.catalog.photo(on).cloned().ok_or_else(|| bad(C, "no photo"))?;
    let dir = out_dir(&ph.source, p, C)?;
    // the first selected photo ends up on top
    let mut layers = Vec::with_capacity(ids.len());
    let mut icc = None;
    let mut warnings = Vec::new();
    for id in ids.iter().rev() {
        let name = s.catalog.photo(*id).map(|x| stem_of(&x.file_name)).unwrap_or_default();
        let mut said = Vec::new();
        let r = render16(s, *id, space, &mut said, C)?;
        // (which layer it is about)
        warnings.extend(said.into_iter().map(|w| format!("{name}: {w}")));
        icc = icc.or_else(|| r.icc.clone());
        layers.push((name, r));
    }
    let stem = str_param(p, "name").map(str::to_string).unwrap_or_else(|| format!("{}-Layers", stem_of(&ph.file_name)));
    if stem.contains(['/', '\\']) || stem.trim().is_empty() {
        return Err(bad(C, "`name` must be a plain file name"));
    }
    let stem = capped_stem(stem);
    let seed = unique_path(&dir, &stem, "psd")?;
    let xmp = linked_xmp(s, on, &seed.to_string_lossy());
    let doc = layered_psd(&layers, depth, icc, xmp).map_err(|e| bad(C, e))?;
    drop(layers);
    let dest = write_new_copy(&dir, &stem, &[doc.extension], &doc.bytes, C)?;
    let new = add_and_stack(s, &dest, on, bool_or(p, "stack", true), C)?;
    let opened = hand_over(s, &pr, &dest, new, p, C)?;
    let mut out = json!({
        "path": dest.to_string_lossy(),
        "id": new,
        "layers": ids.len(),
        "openWith": {"path": dest.to_string_lossy(), "app": pr.app, "args": pr.args, "reload": [new], "preset": pr.name, "control": pr.control},
        "opened": opened,
    });
    put_warnings(&mut out, &warnings);
    Ok(out)
}

/// Open the file in the editor when asked (`launch: true`): over PhotoCraft's control channel when
/// the preset has one, else by starting the application. With `wait: true` the application is
/// started with `--wait` and the command returns when it exits, after reloading photo `edited`
/// (the activity stack shows the edit meanwhile). → how it was opened (`null` = not)
fn hand_over(s: &mut Session, pr: &EditorPreset, path: &Path, edited: u64, p: &Value, cmd: &str) -> Result<Value> {
    if !bool_or(p, "launch", false) {
        return Ok(Value::Null);
    }
    if let Some(c) = &pr.control {
        return control_open(c, path)
            .map(|r| json!({"control": c.port, "result": r}))
            .map_err(|e| bad(cmd, format!("PhotoCraft's control channel: {e}")));
    }
    if bool_or(p, "wait", false) {
        let caps = editor::capabilities(&pr.app, &pr.args);
        let line = editor::wait_command_line(&pr.app, &pr.args, path, caps);
        let who = if pr.name.is_empty() { pr.app.clone() } else { pr.name.clone() };
        let task = s.activity.start(
            "editIn",
            &format!("Editing in {who}…"),
            crate::activity::Cancel::MustFinish("the editor has the photo; cut off, its saved edits are not reloaded"),
        );
        let saved = s.desktop.run_and_wait(&line).map_err(|e| bad(cmd, format!("couldn't start the editor: {e}")));
        drop(task);
        let saved = saved?;
        let r = s.execute("photo.reload", &json!({"ids": [edited]}))?;
        return Ok(json!({"waited": true, "saved": saved, "reloaded": r["reloaded"]}));
    }
    s.desktop
        .launch(&command_line(&pr.app, &pr.args, path))
        .map(|_| json!("launched"))
        .map_err(|e| bad(cmd, format!("couldn't start the editor: {e}")))
}

/// The command line that opens `path` in `app` with `args`.
pub fn command_line(app: &str, args: &[String], path: &Path) -> Vec<String> {
    let os = if cfg!(target_os = "macos") {
        Os::Mac
    } else if cfg!(windows) {
        Os::Windows
    } else {
        Os::Other
    };
    command_line_on(os, app, args, path)
}

/// The system a command line is built for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Os {
    Mac,
    Windows,
    Other,
}

/// [`command_line`] for `os`. The system default opener never goes through a shell: on Windows
/// it is Explorer, as in the desktop app, since `cmd /C start` would run a second command from a
/// file name holding `&`.
fn command_line_on(os: Os, app: &str, args: &[String], path: &Path) -> Vec<String> {
    let file = path.to_string_lossy().to_string();
    let mut v: Vec<String> = if app.is_empty() {
        match os {
            Os::Mac => vec!["open".into()],
            Os::Windows => vec!["explorer.exe".into()],
            Os::Other => vec!["xdg-open".into()],
        }
    } else if os == Os::Mac && !app.contains('/') {
        vec!["open".into(), "-a".into(), app.into(), "--args".into()]
    } else {
        vec![app.into()]
    };
    let mut placed = false;
    for a in args {
        if a.contains("{file}") {
            placed = true;
            v.push(a.replace("{file}", &file));
        } else {
            v.push(a.clone());
        }
    }
    if !placed {
        // `open -a App --args` passes later words to the app, not as files to open
        if v.get(3).is_some_and(|x| x == "--args") && args.is_empty() {
            v.truncate(3);
        }
        v.push(if os == Os::Windows && app.is_empty() { file.replace('/', "\\") } else { file });
    }
    v
}

/// Ask a PhotoCraft running with `--control` to open `path` (`auth`, then `app.open` with the path
/// relative to its automation read root). → its reply's result
#[cfg(not(target_arch = "wasm32"))]
pub fn control_open(c: &Control, path: &Path) -> std::result::Result<Value, String> {
    use std::io::{BufRead, BufReader, Write};
    let rel = path.strip_prefix(&c.root).map_err(|_| format!("{} is not inside PhotoCraft's read root {}", path.display(), c.root))?;
    let token = std::fs::read_to_string(&c.token_file).map_err(|e| format!("can't read the token file {}: {e}", c.token_file))?;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], c.port));
    let t = std::time::Duration::from_secs(10);
    let stream = std::net::TcpStream::connect_timeout(&addr, t).map_err(|e| format!("no PhotoCraft on port {}: {e}", c.port))?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(60))).map_err(|e| e.to_string())?;
    let mut w = stream.try_clone().map_err(|e| e.to_string())?;
    let mut r = BufReader::new(std::io::Read::take(stream, 1 << 20));
    let mut call = |id: &str, method: &str, params: Value| -> std::result::Result<Value, String> {
        let line = json!({"id": id, "method": method, "params": params}).to_string();
        w.write_all(line.as_bytes()).and_then(|_| w.write_all(b"\n")).map_err(|e| e.to_string())?;
        let mut reply = String::new();
        r.read_line(&mut reply).map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(reply.trim()).map_err(|e| format!("bad reply ({e})"))?;
        if v["ok"].as_bool() == Some(true) { Ok(v["result"].clone()) } else { Err(v["error"].as_str().unwrap_or("refused").to_string()) }
    };
    call("auth", "auth", json!({"token": token.trim()}))?;
    call("open", "app.open", json!({"path": rel.to_string_lossy()}))
}

#[cfg(target_arch = "wasm32")]
pub fn control_open(_: &Control, _: &Path) -> std::result::Result<Value, String> {
    Err("not available in the browser".into())
}

pub(super) fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "editIn.presets", "Edit In Presets", [], None, "{}: external editor presets → {builtin: [preset], user: [preset]}; a preset is {name, app, args, format: tiff|psd|png|exr|dng, colorSpace, bitDepth: 8|16|32, mode: copyWithAdjustments|copy|original|sourceFile, naming, stack, xmp?, control?: {port, tokenFile, root}}", always, presets),
        cmd!(
            "editIn.savePreset",
            "Save Edit In Preset",
            [],
            None,
            "{name, app?, args?: [..., \"{file}\"?], format?: tiff|psd|png|exr|dng, colorSpace?: srgb|adobeRgb|displayP3|proPhoto|rec2020, bitDepth?: 8|16|32 (as the format takes), mode?: copyWithAdjustments|copy|original|sourceFile, naming?: \"{name}-Edit\", stack?: true, xmp?: false, menu?: choices|single|actions, actions?: [{label, args?: [...]}], control?: {port, tokenFile, root}}: add or replace an external editor preset (kept in editors.json in the settings folder); app, args and control choose a program, so over MCP, the control channel or in an action they can't be set or changed → the preset",
            always,
            save_preset
        ),
        cmd!(
            "editIn.deletePreset",
            "Delete Edit In Preset",
            [],
            None,
            "{name}: delete a saved external editor preset → {deleted}",
            always,
            delete_preset
        ),
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.editIn",
                "Edit In…",
                ["Photo", "Edit In"],
                None,
                "{id?, preset?: name (default \"External Editor\"), mode?, format?: tiff|psd|png|exr|dng, colorSpace?: srgb|adobeRgb|displayP3|proPhoto|rec2020, bitDepth?: 8|16|32 (as the format takes), app?, args?, naming?, stack?, xmp?: false, dir?, launch?: false, wait?: false}: Edit In with Lightroom's options: copyWithAdjustments renders the photo with its edits (TIFF, a layered PSD, PNG, scene-linear OpenEXR in Rec. 2020, or a raw's DNG with the edits in its XMP), copy copies the original file, original edits the file itself (copy/original: JPEG, TIFF, PNG, PSD, WebP only), sourceFile opens the photo's own file, a raw included. xmp (copy/original) writes an XMP sidecar beside the file the editor gets, merged into one that is there. A new file is added to the library, stacked directly above the photo it was made from (inside that photo's stack when it has one) and selected; TIFF, PSD and PNG copies carry an xmpMM:DerivedFrom link to it (OpenEXR's beside the file), so a re-import stacks them again. launch opens it in the preset's application (or over PhotoCraft's control channel); app and args (and a preset's control) choose a program, so they're for the command line and the Edit In Presets dialog only: over MCP, the control channel or in an action, name a saved preset instead; wait (with launch) starts the application with --wait, returns when it exits and reloads the photo → {path, id, original, mode, openWith: {path, app, args, reload, preset, control}, opened, xmpError?, warnings?: [text] (what the render left out without failing)}; a copy never replaces a file (the next free numbered name)",
                has_active,
                edit_in
            )
        },
        cmd!(
            "photo.openAsLayers",
            "Open as Layers in PhotoCraft…",
            ["Photo", "Edit In"],
            None,
            "{ids?, preset?: \"PhotoCraft\", colorSpace?, bitDepth?: 8|16, name?, dir?, stack?: true, launch?: false} (app, args and control choose a program: command line only, never over MCP, the control channel or in an action): one layered PSD (16-bit unless the preset or bitDepth says 8) from the selected photos (2–64), each rendered with its edits as a layer named after it (the first selected on top), added to the library and stacked on the active photo → {path, id, layers, openWith, opened, warnings?: [text] (what a layer's render left out without failing)}",
            has_selection,
            open_as_layers
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A copy takes the first free `stem-N`, and a file with a sidecar takes a number at which neither the file's name
    /// nor its sidecar's is taken: the sidecar is named for its file, never for an older one (FX-235).
    #[test]
    fn a_copy_takes_the_first_free_number_and_a_sidecar_goes_with_its_file() {
        let d = std::env::temp_dir().join(format!("lcc-editin-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let dir = d.to_string_lossy().to_string();
        let put = |n: &str| std::fs::write(d.join(n), b"x").unwrap();
        assert_eq!(unique_path(&dir, "lake-Edit", "tif").unwrap(), d.join("lake-Edit.tif"));
        put("lake-Edit.tif");
        put("lake-Edit-3.tif");
        assert_eq!(unique_path(&dir, "lake-Edit", "tif").unwrap(), d.join("lake-Edit-2.tif"));
        // an OpenEXR copy and its XMP: the sidecar name taken (by another file) moves the pair to the next number
        assert_eq!(unique_path_group(&dir, "lake-Edit", &["exr", "xmp"]).unwrap(), d.join("lake-Edit.exr"));
        put("lake-Edit.xmp");
        assert_eq!(unique_path_group(&dir, "lake-Edit", &["exr", "xmp"]).unwrap(), d.join("lake-Edit-2.exr"));
        put("lake-Edit-2.xmp");
        assert_eq!(unique_path_group(&dir, "lake-Edit", &["exr", "xmp"]).unwrap(), d.join("lake-Edit-3.exr"));
        // …and the file's name taken with the sidecar's free: the pair still moves on together
        put("lake-Edit-3.exr");
        assert_eq!(unique_path_group(&dir, "lake-Edit", &["exr", "xmp"]).unwrap(), d.join("lake-Edit-4.exr"));
        // the bound: below / at / above the last number tried
        put("lake-Edit-2.tif");
        put("lake-Edit-4.tif");
        put("lake-Edit-5.tif");
        assert_eq!(unique_path_below(&dir, "lake-Edit", &["tif"], 7).unwrap(), d.join("lake-Edit-6.tif"));
        put("lake-Edit-6.tif");
        assert!(unique_path_below(&dir, "lake-Edit", &["tif"], 7).is_err(), "every number below the bound is taken");
        assert!(unique_path_below(&dir, "lake-Edit", &["tif"], 8).is_ok(), "one more number to try");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A copy is a new file: what is at the first name (a file that appeared while the copy rendered) stays, and an
    /// OpenEXR whose sidecar name is taken between the two writes moves to the next name, leaving nothing half.
    #[test]
    fn a_copy_is_never_written_over_a_file_that_appeared() {
        let d = std::env::temp_dir().join(format!("lcc-editin-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let dir = d.to_string_lossy().to_string();
        let read = |n: &str| std::fs::read_to_string(d.join(n)).unwrap();
        std::fs::write(d.join("lake-Edit.tif"), "theirs").unwrap();
        assert_eq!(write_new_copy(&dir, "lake-Edit", &["tif"], b"ours", "t").unwrap(), d.join("lake-Edit-2.tif"));
        assert_eq!((read("lake-Edit.tif").as_str(), read("lake-Edit-2.tif").as_str()), ("theirs", "ours"));
        // another program takes the sidecar's name after the EXR is written
        let took = std::cell::Cell::new(false);
        let xmp = |dest: &Path| {
            if !took.replace(true) {
                std::fs::write(dest.with_extension("xmp"), "theirs").unwrap();
            }
            Some("ours".to_string())
        };
        assert_eq!(write_new_with_xmp(&dir, "bay-Edit", b"exr", &xmp, "t").unwrap(), d.join("bay-Edit-2.exr"));
        assert_eq!((read("bay-Edit.xmp").as_str(), read("bay-Edit-2.xmp").as_str()), ("theirs", "ours"));
        assert!(!d.join("bay-Edit.exr").exists(), "the file without its sidecar is removed");
        // no sidecar to write: the file alone
        assert_eq!(write_new_with_xmp(&dir, "cay-Edit", b"exr", &|_| None, "t").unwrap(), d.join("cay-Edit.exr"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The stem leaves room for the longest extension a copy takes: at the limit it stays, one byte over it is cut, in
    /// both branches (the template's and the `-Edit` fallback); a `{name}` inside a title is the title's text.
    #[test]
    fn a_copy_name_fits_a_file_system_and_keeps_literal_braces() {
        let mut p = crate::rename::sample_photo();
        let room = crate::rename::MAX_NAME_BYTES - crate::rename::NAME_SPARE_BYTES - ".tiff".len();
        for (len, want) in [(room - 1, room - 1), (room, room), (room + 1, room)] {
            p.meta.title = "t".repeat(len);
            assert_eq!(edit_stem("{title}", &p).len(), want, "title of {len} bytes");
        }
        // nothing left of the expansion: the file's own stem and `-Edit`
        p.meta.title = String::new();
        p.file_name = format!("{}.NEF", "s".repeat(250));
        assert_eq!(edit_stem("{title}", &p), "s".repeat(room));
        p.file_name = "IMG_1.NEF".into();
        p.meta.title = "the {name} sign".into();
        assert_eq!(edit_stem("{title}", &p), "the {name} sign");
        assert_eq!(edit_stem("{name}-Edit", &p), "IMG_1-Edit");
    }

    #[test]
    fn command_line_places_the_file_and_the_default_opener_takes_it_without_a_shell() {
        // the command line places the file
        {
            let p = Path::new("/x/a b.psd");
            let l = command_line("/opt/pc/photocraft", &["--new-window".into()], p);
            assert_eq!(l, vec!["/opt/pc/photocraft", "--new-window", "/x/a b.psd"]);
            let l = command_line("/usr/bin/ed", &["--open={file}".into(), "-v".into()], p);
            assert_eq!(l, vec!["/usr/bin/ed", "--open=/x/a b.psd", "-v"]);
        }
        // The system default opener gets the file as one argument, never through a shell, so a name
        // holding `&` opens that file and starts nothing else.
        {
            let p = Path::new("C:/x/a&calc.jpg");
            assert_eq!(command_line_on(Os::Windows, "", &[], p), vec!["explorer.exe", "C:\\x\\a&calc.jpg"]);
            assert_eq!(command_line_on(Os::Mac, "", &[], p), vec!["open", "C:/x/a&calc.jpg"]);
            assert_eq!(command_line_on(Os::Other, "", &[], p), vec!["xdg-open", "C:/x/a&calc.jpg"]);
            // a program the user chose gets the path as written
            assert_eq!(command_line_on(Os::Windows, "C:/ed.exe", &[], p), vec!["C:/ed.exe", "C:/x/a&calc.jpg"]);
        }
    }

    /// A preset's menu style: the three values round-trip, and anything else (an older or
    /// hand-edited `editors.json`) is Lightroom's choices.
    #[test]
    fn a_presets_menu_style_is_read_leniently() {
        for m in [Menu::Single, Menu::Choices, Menu::Actions] {
            let p: EditorPreset = serde_json::from_value(json!({"name": "x", "menu": m.as_str()})).unwrap_or_default();
            assert_eq!((Menu::of(&p.menu), p.menu.as_str()), (m, m.as_str()));
        }
        let old: EditorPreset = serde_json::from_value(json!({"name": "x"})).unwrap_or_default();
        assert_eq!((Menu::of(&old.menu), old.actions.len()), (Menu::Choices, 0));
        assert_eq!(Menu::of("menu-of-anything"), Menu::Choices);
    }

    #[test]
    fn layered_psd_has_named_layers_and_a_composite() {
        let a = Rendered16 { width: 4, height: 2, rgb: vec![1000; 4 * 2 * 3], icc: None };
        let b = Rendered16 { width: 2, height: 2, rgb: vec![60000; 2 * 2 * 3], icc: None };
        let bytes = layered_psd(&[("bottom".into(), a), ("top".into(), b)], 16, None, Some("<x:xmpmeta/>".into())).unwrap().bytes;
        let f = lcc_psd::PsdFile::from_bytes(&bytes).unwrap();
        assert_eq!((f.header.width, f.header.height, f.header.depth), (4, 2, 16));
        assert_eq!(f.layer(0).unwrap().name(), "bottom");
        assert_eq!(f.layer(1).unwrap().name(), "top");
        // our own PSD reader sees the composite: the top layer centred over the bottom one
        let d = lcc_codecs::decode(&bytes, Default::default()).unwrap();
        assert_eq!((d.width, d.height), (4, 2));
        assert_eq!(d.xmp.as_deref(), Some("<x:xmpmeta/>"));
        let px = d.to_srgb8();
        assert!(px.data[0][0] < px.data[1][0], "left column is the dark bottom layer, centre the bright top one");
    }

    #[test]
    fn hostile_presets_are_refused_and_hostile_editors_json_never_panics() {
        // hostile presets are refused
        {
            let mut p = EditorPreset { name: "x".into(), ..Default::default() };
            p.bit_depth = 12;
            assert!(p.validate().is_err());
            let p = EditorPreset { name: "x".into(), naming: "../evil".into(), ..Default::default() };
            assert!(p.validate().is_err());
            let p = EditorPreset { name: "x".into(), color_space: "lab".into(), ..Default::default() };
            assert!(p.validate().is_err());
            for (menu, actions) in [
                ("everything", vec![]),
                ("actions", vec![Action { label: "  ".into(), args: Vec::new() }]),
                ("actions", vec![Action { label: "a\nb".into(), args: Vec::new() }]),
                ("actions", vec![Action { label: "ok".into(), args: vec![String::new(); 33] }]),
                ("actions", vec![Action::default(); MAX_ACTIONS + 1]),
            ] {
                let p = EditorPreset { name: "x".into(), menu: menu.into(), actions, ..Default::default() };
                assert!(p.validate().is_err(), "{menu}");
            }
            assert!(decode_tiff16(b"II*\0garbage").is_err());
        }
        // P6.2: a hand-edited or damaged `editors.json` never panics: every entry either fails to
        // parse or is checked like a preset saved through `editIn.savePreset`.
        {
            let values = [r#""""#, r#""../x""#, r#""{file}{file}""#, r#""\u0000""#, "1e308", "-1", "null", "[]", "{}", r#""a\nb""#, "255", "65536"];
            let keys = ["name", "app", "args", "format", "colorSpace", "bitDepth", "mode", "naming", "stack", "xmp", "control", "menu", "actions"];
            let extras = ["", r#","args":["{file}","-x"]"#, r#","control":{"port":99999,"tokenFile":"","root":"/"}"#];
            let mut n = 0;
            for (i, k) in keys.iter().enumerate() {
                for v in values {
                    for extra in extras {
                        let doc = format!(r#"[{{"name":"p{i}","{k}":{v}{extra}}}]"#);
                        let Ok(list) = serde_json::from_str::<Vec<EditorPreset>>(&doc) else { continue };
                        for p in list {
                            n += 1;
                            if p.validate().is_ok() {
                                let _ = command_line(&p.app, &p.args, std::path::Path::new("/tmp/x y.tif"));
                            }
                        }
                    }
                }
            }
            assert!(n > 20, "{n}");
        }
    }
}
