use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::json_ext::JsonExt as _;
use lcc_engine::creations::JobOutput;
use lcc_engine::job_memory::JobBudget;
use lcc_print::review::SelectionBasis;

use crate::CommandError;
use crate::popup_typeahead::PopupItems;
use egui::{Align2, Color32, Pos2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use lcc_catalog::PhotoId;
use lcc_layout::tokens::PhotoInfo;
use lcc_layout::{Align, CellKind, Document};
use lcc_print::job::{PAPERS, builtin_templates};
use lcc_print::{Destination, LayoutStyle, PrintSettings};
use serde_json::{Value, json};

use crate::LccApp;
use crate::module::{Edge, Module, ModuleId, ModuleKey, PanelId};
use crate::theme::Tokens;
use crate::widgets::register;

const MAX_JOB_PHOTOS: usize = lcc_print::job::MAX_PHOTOS;

/// The ids a print command names (`ids`), if it does.
fn named_ids(p: &Value) -> Result<Option<Vec<PhotoId>>, String> {
    let Some(v) = p.get("ids").filter(|v| !v.is_null()) else { return Ok(None) };
    let list = v.as_array().ok_or("ids must be an array of photo ids")?;
    list.iter().map(|v| v.as_u64().map(PhotoId).ok_or_else(|| format!("ids must be photo ids, not {v}"))).collect::<Result<_, _>>().map(Some)
}
const RULER: f32 = 18.0;

const RESIZE_HANDLE: f32 = 10.0;

/// The unit rulers, dimensions and typed lengths use (`printui.guides {units}`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Unit {
    #[default]
    #[serde(rename = "in")]
    Inches,
    #[serde(rename = "cm")]
    Centimeters,
    #[serde(rename = "mm")]
    Millimeters,
    #[serde(rename = "pt")]
    Points,
}

impl Unit {
    /// How many of this unit make an inch.
    pub fn per_inch(self) -> f64 {
        match self {
            Unit::Inches => 1.0,
            Unit::Centimeters => 2.54,
            Unit::Millimeters => 25.4,
            Unit::Points => 72.0,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Unit::Inches => "in",
            Unit::Centimeters => "cm",
            Unit::Millimeters => "mm",
            Unit::Points => "pt",
        }
    }
}

/// What a Custom Package cell snaps to while it is dragged or resized (`printui.guides {snap}`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Snap {
    Off,
    /// Page edges, margins, centre lines, guides and the other cells.
    #[default]
    Cells,
    /// The grid: every [`PrintUi::grid_size`] points from the margins' top-left corner.
    Grid,
}

/// Grid snap spacing limits (points): 1/72 inch to 10 inches.
const MIN_GRID_PT: f32 = 1.0;
const MAX_GRID_PT: f32 = 720.0;

#[derive(Clone, Debug, PartialEq)]
pub struct UserTemplate {
    pub name: String,
    pub folder: Option<String>,
    pub settings: PrintSettings,
    /// Keys of its `print.json` entry this version doesn't know, written back as they were.
    pub extra: serde_json::Map<String, Value>,
}

impl lcc_engine::template_folders::Foldered for UserTemplate {
    fn name(&self) -> &str {
        &self.name
    }
    fn folder(&self) -> Option<&str> {
        self.folder.as_deref()
    }
    fn set_folder(&mut self, folder: Option<String>) {
        self.folder = folder;
    }
}

#[derive(Clone, Debug)]
pub struct PrintUi {
    pub settings: PrintSettings,

    pub template: Option<String>,

    pub user_templates: Vec<UserTemplate>,

    pub template_folders: Vec<String>,

    pub page: usize,

    pub show: bool,
    pub rulers: bool,
    pub margins: bool,
    pub cells: bool,
    pub bleed: bool,
    pub dimensions: bool,

    pub info_overlay: bool,
    pub printer_uri: String,
    pub cups_server: String,
    pub printers: Vec<lcc_print::ipp::PrinterEntry>,
    pub output_path: String,
    pub busy: bool,
    pub last: Option<Value>,

    pub creation: Option<u64>,

    pub media: Vec<lcc_print::ipp::Media>,

    pub loaded: bool,

    pub stored: Option<Value>,

    pub save_failed: Option<(Value, u32)>,

    pub profile_name: Option<String>,

    pub options: lcc_print::ipp::PrinterOptions,

    pub untrusted: Option<(String, String)>,

    pub trusted_certs: Vec<(String, String)>,

    pub trust_on_first_use: bool,

    pub units: Unit,

    pub snap: Snap,
    /// Grid snap spacing in points.
    pub grid_size: f32,

    pub selected: Option<usize>,

    pub new_cell: (f32, f32),

    pub open_paper: bool,

    pub store: Store,
}

/// What `print.json` holds that isn't in the fields of [`PrintUi`], and whether it may be written.
#[derive(Clone, Debug, Default)]
pub struct Store {
    /// Keys this version doesn't know.
    keys: serde_json::Map<String, Value>,
    /// Saved templates and certificates that couldn't be read, kept as they were.
    templates: Vec<Value>,
    certificates: Vec<Value>,
    hold: Hold,
    /// What couldn't be read, in words for the person; reported by `printui.state`.
    pub problem: Option<String>,
    /// `problem` hasn't been shown on screen yet.
    unshown: bool,
    /// Why the last write of the file failed.
    pub error: Option<String>,
}

/// What must happen before `print.json` is written.
#[derive(Clone, Debug, Default)]
enum Hold {
    #[default]
    None,
    /// Part of the file couldn't be read: keep a copy of these, its bytes, first.
    CopyFirst(Vec<u8>),
    /// The file couldn't be read at all, so what writing it would lose isn't known: don't.
    Unreadable(String),
}

/// The layout of `print.json`. A file from a later one is copied before it is rewritten.
const STORE_VERSION: u64 = 1;
/// Most saved print templates `printui.saveTemplate` adds. Every one in the file is loaded.
const MAX_USER_TEMPLATES: usize = 500;
/// Largest `print.json` read or written.
const MAX_STORE_BYTES: u64 = 64 << 20;
/// Most trusted printer certificates used; more are kept in the file.
const MAX_CERTIFICATES: usize = 500;
/// Most copies of an unreadable `print.json` kept beside it.
const MAX_STORE_COPIES: u32 = 100;

impl Default for PrintUi {
    fn default() -> Self {
        let (name, settings) = builtin_templates().into_iter().next().unwrap_or_else(|| ("Default".into(), PrintSettings::default()));
        PrintUi {
            settings,
            template: Some(name),
            user_templates: Vec::new(),
            template_folders: Vec::new(),
            page: 0,
            show: true,
            rulers: true,
            margins: true,
            cells: true,
            bleed: true,
            dimensions: false,
            info_overlay: false,
            printer_uri: String::new(),
            cups_server: "localhost:631".into(),
            printers: Vec::new(),
            output_path: String::new(),
            profile_name: None,
            busy: false,
            last: None,
            creation: None,
            media: Vec::new(),
            loaded: false,
            stored: None,
            options: Default::default(),
            untrusted: None,
            trusted_certs: Vec::new(),
            trust_on_first_use: false,
            save_failed: None,
            units: Unit::Inches,
            snap: Snap::Cells,
            grid_size: 18.0,
            selected: None,
            new_cell: (360.0, 504.0),
            open_paper: false,
            store: Store::default(),
        }
    }
}

pub const COMMANDS: &[crate::menus::UiCommand] = &[
    ("printui.template", "Apply Print Template", None, ""),
    ("printui.set", "Print Settings", None, ""),
    ("printui.pageSetup", "Page Setup", None, ""),
    ("printui.page", "Print Preview Page", None, ""),
    ("printui.guides", "Print Guides", None, ""),
    ("printui.toggleGuides", "Show Guides", None, ""),
    ("printui.toggleRulers", "Show Rulers", None, ""),
    ("printui.infoOverlay", "Show Info Overlay", None, ""),
    ("printui.print", "Print", None, ""),
    ("printui.printOne", "Print One", None, ""),
    ("printui.printers", "Find Printers", None, ""),
    ("printui.profile", "Printer Color Profile", None, ""),
    ("printui.saveTemplate", "New Print Template", None, ""),
    ("printui.deleteTemplate", "Delete Print Template", None, ""),
    ("printui.createTemplateFolder", "New Print Template Folder", None, ""),
    ("printui.renameTemplateFolder", "Rename Print Template Folder", None, ""),
    ("printui.deleteTemplateFolder", "Delete Print Template Folder", None, ""),
    ("printui.moveTemplate", "Move Print Template to Folder", None, ""),
    ("printui.media", "Printer Paper Sizes", None, ""),
    ("printui.state", "Print State", None, ""),
    ("printui.saveCreation", "Create Saved Print", None, ""),
    ("printui.openCreation", "Open Saved Print", None, ""),
    ("printui.driver", "Printer Options", None, ""),
    ("printui.trustCertificate", "Trust Printer Certificate", None, ""),
    ("printui.trustOnFirstUse", "Trust Printer Certificates on First Use", None, ""),
    ("printui.cell", "Print Cell Size", None, ""),
];

/// Adds the certificates of `print.json` to the process's trust list; returns how many couldn't be. Those are
/// kept in [`PrintUi::store`], so that they stay in the file.
fn apply_trust(pu: &mut PrintUi) -> usize {
    let mut refused = Vec::new();
    pu.trusted_certs.retain(|(printer, fingerprint)| {
        lcc_print::ipp::trust_certificate(printer, fingerprint)
            .inspect_err(|e| {
                log::warn!("a saved trusted certificate for {printer} was not used: {e}");
                refused.push(json!({"printer": printer, "fingerprint": fingerprint}));
            })
            .is_ok()
    });
    let count = refused.len();
    pu.store.certificates.extend(refused);
    if pu.trust_on_first_use {
        lcc_print::ipp::set_trust_on_first_use(true);
    }
    count
}

fn sync_trust(pu: &mut PrintUi) {
    pu.trusted_certs = lcc_print::ipp::trusted_certificates();
}

/// `warnings`, and the one about the renders if there is one.
fn with_warning(mut warnings: Vec<String>, renders: &Option<String>) -> Vec<String> {
    warnings.extend(renders.clone());
    warnings
}

/// How many photos a print would take, without listing them.
fn job_count(app: &mut LccApp, one: bool) -> usize {
    if one {
        return usize::from(app.session.active().is_some());
    }
    let selected = app.session.selection.ids.len();
    if selected > 0 { selected } else { app.session.visible().len() }
}

/// Most photos in a saved print: its pages are kept in the catalog, which holds a layout up to a set size.
const MAX_SAVED_PHOTOS: usize = 5_000;

/// Refuses a print or saved print of more photos than it holds (`max`), rather than leaving some out.
fn check_job_count(count: usize, what: &str, max: usize) -> Result<(), String> {
    if count > max {
        return Err(format!("{count} photos are selected and {what} takes at most {max}: select fewer photos"));
    }
    Ok(())
}

/// The commands that start a print. They come here and not through the module's other commands so that a job too
/// large for this computer keeps its figures. `None`: not one of them.
pub(crate) fn job_command(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, CommandError>> {
    Some(match id {
        // File ▸ Print… / Printer…, Print ▸ Print…, ⌘P: the Print module; in it, its Print button (to the printer or
        // file its Print Job panel names)
        "dialog.print" if app.ui.module != crate::module::ModuleId::Print => app.run_typed("module.print", json!({})),
        "dialog.print" => app.run_typed("printui.print", p.clone()),
        // Print to PDF: the Print module's layout and Print Job settings, as a PDF file
        "app.print" => {
            let mut params = p.clone();
            if !params.is_object() {
                params = json!({});
            }
            *params.field_mut("destination") = json!("pdf");
            app.run_typed("printui.print", params)
        }
        "printui.print" | "printui.printOne" => {
            ensure_loaded(app);
            let r = start(app, id, p);
            if r.is_ok() {
                persist_reported(app, None);
            }
            r
        }
        _ => return None,
    })
}

/// `p[key]`, if it was given, as `read` takes it; a value it doesn't take is refused, not skipped.
fn param<'a, T>(p: &'a Value, key: &str, what: &str, read: impl FnOnce(&'a Value) -> Option<T>) -> Result<Option<T>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => read(v).map(Some).ok_or_else(|| format!("{key} must be {what}, not {v}")),
    }
}

fn string_param<'a>(p: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    param(p, key, "text", Value::as_str)
}

fn bool_param(p: &Value, key: &str) -> Result<Option<bool>, String> {
    param(p, key, "true or false", Value::as_bool)
}

/// The saved template `name` names, ignoring case (as folders and moving do).
fn user_template_at(list: &[UserTemplate], name: &str) -> Option<usize> {
    list.iter().position(|t| t.name.eq_ignore_ascii_case(name.trim()))
}

/// Longest name a new saved template takes, in characters.
const MAX_TEMPLATE_NAME: usize = 80;

/// Saves the module's settings as the template `name`: a new one, or, only with `replace`, over the one of that name
/// (any case; its spelling stays, and its folder unless `folder` moves it). The rule of the slideshow's templates: a
/// name typed in the box never overwrites another template's settings.
fn save_template(pu: &mut PrintUi, name: &str, folder: Option<Option<String>>, replace: bool) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("missing name".into());
    }
    let settings = pu.settings.clone();
    let named = |v: &Value| v.get("name").and_then(Value::as_str).is_some_and(|n| n.trim().eq_ignore_ascii_case(name));
    let at = user_template_at(&pu.user_templates, name);
    // (an entry this version couldn't read is a template of the person's too)
    if !replace && (at.is_some() || pu.store.templates.iter().any(named)) {
        return Err(crate::i18n::tr_format!(
            "A template named {name} already exists: choose another name, or to save over it apply it, type its name in the Template Browser and press + (a script can give `replace: true`)",
            name = name
        ));
    }
    let stored = match at.and_then(|i| pu.user_templates.get_mut(i)) {
        Some(t) => {
            t.settings = settings;
            if let Some(f) = folder {
                t.folder = f;
            }
            t.name.clone()
        }
        None => {
            if name.chars().count() > MAX_TEMPLATE_NAME || name.chars().any(char::is_control) {
                return Err(format!("a template name is 1 to {MAX_TEMPLATE_NAME} characters without control characters"));
            }
            if builtin_templates().iter().any(|t| t.0.eq_ignore_ascii_case(name)) {
                return Err(format!("{name} is a built-in template; choose another name"));
            }
            if pu.user_templates.len() >= MAX_USER_TEMPLATES {
                return Err(format!("at most {MAX_USER_TEMPLATES} templates; delete one first"));
            }
            let (folder, name) = (folder.flatten(), name.to_string());
            pu.user_templates.push(UserTemplate { name: name.clone(), folder, settings, extra: Default::default() });
            name
        }
    };
    // an unread entry of this name is replaced too, or a later version would see two
    pu.store.templates.retain(|v| !v.get("name").and_then(Value::as_str).is_some_and(|n| n.trim().eq_ignore_ascii_case(&stored)));
    pu.template = Some(stored);
    Ok(())
}

/// The photos a print takes: the active one, else the selection, else everything shown.
pub fn job_photos(app: &mut LccApp, one: bool) -> Vec<PhotoId> {
    if one {
        return app.session.active().into_iter().collect();
    }

    let sel = app.session.selection.ids.clone();
    if !sel.is_empty() {
        return sel;
    }
    app.session.visible().to_vec()
}

fn ids_text(ids: &[PhotoId]) -> Vec<String> {
    ids.iter().map(|i| i.0.to_string()).collect()
}

fn info_of(app: &LccApp, id: &str, codes: lcc_layout::tokens::TextCodes) -> PhotoInfo {
    crate::book::photo_info(app, id, codes)
}

/// The photos a Custom Package already has in a cell ([`PrintSettings::placed_photos`]): an id written some other
/// way than [`ids_text`] writes it is not one of them, as in the job itself.
fn placed_ids(settings: &PrintSettings) -> HashSet<u64> {
    settings.placed_photos().iter().filter_map(|p| p.parse().ok().filter(|id: &u64| id.to_string() == *p)).collect()
}

/// The photos a job deals into its cells, in order: the selection, else everything shown, less the placed ones.
fn dealt_photos<'a>(settings: &PrintSettings, session: &'a mut lcc_engine::Session) -> Cow<'a, [PhotoId]> {
    let placed = placed_ids(settings);
    let all: &[PhotoId] = if session.selection.ids.is_empty() { session.visible() } else { &session.selection.ids };
    if placed.is_empty() { all.into() } else { all.iter().filter(|id| !placed.contains(&id.0)).copied().collect() }
}

/// The page of the job the preview shows, its number and how many there are. Only the photos on that page are
/// listed, so a job of the whole catalog costs no more to preview than a short one.
fn page_document(app: &mut LccApp, page: usize) -> Result<(Document, usize, usize), String> {
    let count = job_count(app, false);
    check_job_count(count, "a print", MAX_JOB_PHOTOS)?;
    let settings = &app.print.settings;
    let photos = dealt_photos(settings, &mut app.session);
    let pages = settings.page_count(photos.len()).map_err(|e| e.to_string())?;
    let page = page.min(pages.saturating_sub(1));
    let doc = settings.build_page(photos.len(), page, |range| ids_text(photos.get(range).unwrap_or_default())).map_err(|e| e.to_string())?;
    Ok((doc, page, pages))
}

/// How many pages the job has, and how many photos.
fn job_size(app: &mut LccApp) -> Result<(usize, usize), String> {
    let count = job_count(app, false);
    check_job_count(count, "a print", MAX_JOB_PHOTOS)?;
    let placed = placed_ids(&app.print.settings);
    let dealt = if placed.is_empty() {
        count
    } else {
        let all: &[PhotoId] = if app.session.selection.ids.is_empty() { app.session.visible() } else { &app.session.selection.ids };
        all.iter().filter(|id| !placed.contains(&id.0)).count()
    };
    Ok((app.print.settings.page_count(dealt).map_err(|e| e.to_string())?, count))
}

fn document(app: &mut LccApp) -> Result<(Document, Vec<PhotoId>), String> {
    let ids = job_photos(app, false);
    let doc = app.print.settings.build(&ids_text(&ids)).map_err(|e| e.to_string())?;
    Ok((doc, ids))
}

pub fn enabled(app: &LccApp, id: &str) -> Option<bool> {
    if !COMMANDS.iter().any(|c| c.0 == id) {
        return None;
    }
    Some(match id {
        "printui.print" | "printui.printOne" => !app.print.busy && !app.session.catalog.is_empty(),
        _ => true,
    })
}

pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    if !COMMANDS.iter().any(|c| c.0 == id) {
        return None;
    }
    ensure_loaded(app);
    let r = run_inner(app, id, p);
    if r.is_ok() {
        persist_reported(app, None);
    }
    Some(r)
}

#[cfg(not(target_arch = "wasm32"))]
fn store_path(app: &LccApp) -> Option<std::path::PathBuf> {
    app.session.remote.connections_path.as_ref().and_then(|p| p.parent()).map(|d| d.join("print.json"))
}

#[cfg(target_arch = "wasm32")]
fn store_path(_app: &LccApp) -> Option<std::path::PathBuf> {
    None
}

/// The Guides panel's switches: (`printui.guides` and `print.json` key, label, value).
fn guide_flags(pu: &mut PrintUi) -> [(&'static str, &'static str, &mut bool); 6] {
    [
        ("show", "Show Guides", &mut pu.show),
        ("rulers", "Rulers", &mut pu.rulers),
        ("margins", "Margins and Gutters", &mut pu.margins),
        ("cells", "Image Cells", &mut pu.cells),
        ("bleed", "Page Bleed", &mut pu.bleed),
        ("dimensions", "Dimensions", &mut pu.dimensions),
    ]
}

fn guides_json(pu: &PrintUi) -> serde_json::Map<String, Value> {
    // only the switches are copied: this runs on every frame, and `pu` can hold a whole unread settings file
    let mut copy = PrintUi {
        show: pu.show,
        rulers: pu.rulers,
        margins: pu.margins,
        cells: pu.cells,
        bleed: pu.bleed,
        dimensions: pu.dimensions,
        ..PrintUi::default()
    };
    guide_flags(&mut copy).into_iter().map(|(k, _, v)| (k.to_string(), Value::Bool(*v))).collect()
}

fn stored_json(pu: &PrintUi) -> Value {
    let certificates = pu.trusted_certs.iter().map(|(h, f)| json!({"printer": h, "fingerprint": f}));
    let templates = pu.user_templates.iter().map(|t| {
        let mut v = t.extra.clone();
        v.insert("name".into(), json!(t.name));
        v.insert("settings".into(), serde_json::to_value(&t.settings).unwrap_or(Value::Null));
        if let Some(f) = &t.folder {
            v.insert("folder".into(), json!(f));
        }
        Value::Object(v)
    });
    let mut out = pu.store.keys.clone();
    let known = json!({
        "version": STORE_VERSION,
        "settings": serde_json::to_value(&pu.settings).unwrap_or(Value::Null),
        "template": pu.template,
        "userTemplates": templates.chain(pu.store.templates.iter().cloned()).collect::<Vec<_>>(),
        "templateFolders": pu.template_folders,
        "printerUri": pu.printer_uri,
        "cupsServer": pu.cups_server,
        "trustedCertificates": certificates.chain(pu.store.certificates.iter().cloned()).collect::<Vec<_>>(),
        "trustOnFirstUse": pu.trust_on_first_use,
        "units": pu.units,
        "snap": pu.snap,
        "gridSize": pu.grid_size,
        "guides": guides_json(pu),
        "infoOverlay": pu.info_overlay,
    });
    if let Value::Object(known) = known {
        out.extend(known);
    }
    Value::Object(out)
}

/// The template names already taken while `print.json` is read. Looking one up stays quick however many templates
/// share a name, so no file can hold up the Print module.
#[derive(Default)]
struct Names {
    /// Every name taken, in lower case: names differ by more than case.
    taken: HashSet<String>,
    /// Per shared name, the next number to try.
    next: HashMap<String, usize>,
}

impl Names {
    /// `name` if it isn't taken (any case), else the first of `name 2`, `name 3`… that isn't; taken from now on.
    fn take(&mut self, name: &str) -> String {
        let key = name.to_ascii_lowercase();
        if self.taken.insert(key.clone()) {
            return name.to_string();
        }
        let i = self.next.entry(key).or_insert(2);
        loop {
            let free = format!("{name} {i}");
            *i = i.saturating_add(1);
            if self.taken.insert(free.to_ascii_lowercase()) {
                return free;
            }
        }
    }
}

/// What [`apply_stored`] couldn't use of a `print.json`.
#[derive(Default)]
struct Unread {
    /// Writing the settings would change or drop these: the file is copied first.
    lost: Vec<String>,
    /// Templates and certificates that are written back as they were.
    kept: Vec<String>,
    /// How many templates were renamed because their name was taken: the file is copied first too.
    renamed: usize,
}

/// Reads `print.json`'s contents into `pu`. Templates and certificates that can't be read, and keys of the
/// file or of a template entry that this version doesn't know, are kept in [`PrintUi::store`] and written back.
fn apply_stored(pu: &mut PrintUi, v: &Value) -> Unread {
    let mut problems = Vec::new();
    let mut kept = Vec::new();
    let mut renamed = 0usize;
    let Some(root) = v.as_object() else {
        return Unread { lost: vec!["it does not hold a JSON object".into()], kept, renamed: 0 };
    };
    let known = stored_json(&PrintUi::default());
    pu.store.keys = root.iter().filter(|(k, _)| known.get(k.as_str()).is_none()).map(|(k, v)| (k.clone(), v.clone())).collect();

    /// The settings `x` holds, and a key of it that they would drop.
    fn settings(x: &Value) -> Result<(PrintSettings, Option<String>), String> {
        let s = PrintSettings::from_json(&x.to_string()).map_err(|e| e.to_string())?;
        let dropped = s.dropped_key(x);
        Ok((s, dropped))
    }
    fn typed<T>(root: &serde_json::Map<String, Value>, key: &str, problems: &mut Vec<String>, read: impl FnOnce(&Value) -> Option<T>) -> Option<T> {
        let v = root.get(key)?;
        let out = read(v);
        if out.is_none() {
            problems.push(format!("{key} can't be read"));
        }
        out
    }
    let flag = |x: &Value| x.as_bool();
    let text = |x: &Value| x.as_str().map(str::to_string);
    let list = |x: &Value| x.as_array().cloned();

    if let Some(n) = typed(root, "version", &mut problems, Value::as_u64)
        && n > STORE_VERSION
    {
        problems.push(format!("it is from a later version (format {n})"));
    }
    if let Some(x) = root.get("settings") {
        match settings(x) {
            Ok((s, dropped)) => {
                pu.settings = s;
                problems.extend(dropped.map(|k| format!("settings.{k} is unknown")));
            }
            Err(e) => problems.push(format!("settings: {e}")),
        }
    }
    if let Some(t) = typed(root, "template", &mut problems, |x| (x.is_null() || x.is_string()).then(|| text(x))) {
        pu.template = t;
    }
    if let Some(entries) = typed(root, "userTemplates", &mut problems, list) {
        let mut names = Names::default();
        for t in builtin_templates() {
            names.take(&t.0);
        }
        pu.user_templates.clear();
        pu.store.templates.clear();
        for entry in entries {
            let read = entry.as_object().ok_or_else(|| "not an object".to_string()).and_then(|o| {
                let name = o.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).ok_or("no name")?;
                let folder = match o.get("folder") {
                    None | Some(Value::Null) => None,
                    Some(f) => Some(f.as_str().ok_or("folder is not a name")?.to_string()),
                };
                let (s, dropped) = settings(o.get("settings").ok_or("no settings")?)?;
                let extra = o.iter().filter(|(k, _)| !matches!(k.as_str(), "name" | "folder" | "settings"));
                Ok((name.to_string(), folder, s, extra.map(|(k, v)| (k.clone(), v.clone())).collect(), dropped))
            });
            match read {
                Ok((name, folder, settings, extra, dropped)) => {
                    problems.extend(dropped.map(|k| format!("a saved template: {k} is unknown")));
                    // a name two templates share, or a built-in's, would leave one that can't be applied
                    let free = names.take(&name);
                    if free != name {
                        renamed = renamed.saturating_add(1);
                    }
                    pu.user_templates.push(UserTemplate { name: free, folder, settings, extra });
                }
                Err(e) => {
                    kept.push(format!("a saved template: {e}"));
                    pu.store.templates.push(entry);
                }
            }
        }
    }
    if let Some(entries) = typed(root, "templateFolders", &mut problems, list) {
        pu.template_folders = entries.iter().filter_map(text).collect();
        let listed = pu.template_folders.clone();
        lcc_engine::template_folders::tidy_folders(&mut pu.template_folders, &mut pu.user_templates);
        let lost = listed.len() != entries.len() || listed.iter().any(|f| !pu.template_folders.iter().any(|k| k.eq_ignore_ascii_case(f.trim())));
        if lost {
            problems.push("a template folder can't be read".into());
        }
    } else {
        lcc_engine::template_folders::tidy_folders(&mut pu.template_folders, &mut pu.user_templates);
    }
    if let Some(u) = typed(root, "printerUri", &mut problems, text) {
        pu.printer_uri = u;
    }
    if let Some(u) = typed(root, "cupsServer", &mut problems, text)
        && !u.trim().is_empty()
    {
        pu.cups_server = u;
    }
    if let Some(entries) = typed(root, "trustedCertificates", &mut problems, list) {
        pu.trusted_certs.clear();
        pu.store.certificates.clear();
        for entry in entries {
            let pair = entry.get("printer").and_then(Value::as_str).zip(entry.get("fingerprint").and_then(Value::as_str));
            match pair.filter(|(_, f)| lcc_print::ipp::is_fingerprint(f)) {
                Some((h, f)) if pu.trusted_certs.len() < MAX_CERTIFICATES => pu.trusted_certs.push((h.to_string(), f.to_string())),
                Some(_) => {
                    kept.push(format!("more than {MAX_CERTIFICATES} trusted certificates"));
                    pu.store.certificates.push(entry);
                }
                None => {
                    kept.push("a trusted certificate can't be read".into());
                    pu.store.certificates.push(entry);
                }
            }
        }
    }
    if let Some(on) = typed(root, "trustOnFirstUse", &mut problems, flag) {
        pu.trust_on_first_use = on;
    }
    if let Some(u) = typed(root, "units", &mut problems, |x| serde_json::from_value::<Unit>(x.clone()).ok()) {
        pu.units = u;
    }
    if let Some(s) = typed(root, "snap", &mut problems, |x| serde_json::from_value::<Snap>(x.clone()).ok()) {
        pu.snap = s;
    }
    let grid = |x: &Value| x.as_f64().map(|g| g as f32).filter(|g| (MIN_GRID_PT..=MAX_GRID_PT).contains(g));
    if let Some(g) = typed(root, "gridSize", &mut problems, grid) {
        pu.grid_size = g;
    }
    if let Some(flags) = typed(root, "guides", &mut problems, |x| x.as_object().cloned()) {
        for (key, _, v) in guide_flags(pu) {
            if let Some(on) = typed(&flags, key, &mut problems, flag) {
                *v = on;
            }
        }
    }
    if let Some(on) = typed(root, "infoOverlay", &mut problems, flag) {
        pu.info_overlay = on;
    }
    Unread { lost: problems, kept, renamed }
}

pub fn ensure_loaded(app: &mut LccApp) {
    use lcc_engine::bounded_read::ReadError;
    if app.print.loaded {
        return;
    }
    app.print.loaded = true;
    let Some(path) = store_path(app) else { return };
    let pu = &mut app.print;
    match lcc_engine::bounded_read::read_bounded(&path, MAX_STORE_BYTES) {
        Ok(bytes) => {
            let mut unread = match serde_json::from_slice::<Value>(&bytes) {
                Ok(v) => apply_stored(pu, &v),
                Err(e) => Unread { lost: vec![e.to_string()], ..Unread::default() },
            };
            let refused = apply_trust(pu);
            if refused > 0 {
                unread.kept.push(format!("{refused} trusted certificate(s) can't be used"));
            }
            // a copy only when something would be lost: one made for entries that stay in the file would be made
            // again every session, until no more could be and nothing was saved
            let message = if !unread.lost.is_empty() {
                log::warn!("{}: {}; a copy is kept before it is rewritten", path.display(), [unread.lost, unread.kept].concat().join("; "));
                pu.store.hold = Hold::CopyFirst(bytes);
                Some(
                    crate::i18n::tr("Some saved print settings could not be read. A copy of print.json is kept beside it before it is changed.")
                        .to_string(),
                )
            } else {
                let mut said = Vec::new();
                if unread.renamed > 0 {
                    log::warn!(
                        "{}: {} templates renamed, their names were taken; a copy is kept before it is rewritten",
                        path.display(),
                        unread.renamed
                    );
                    pu.store.hold = Hold::CopyFirst(bytes);
                    said.push(
                        crate::i18n::tr(
                            "Some print templates had a name already in use and were renamed. A copy of print.json is kept beside it before it is changed.",
                        )
                        .to_string(),
                    );
                }
                if !unread.kept.is_empty() {
                    log::warn!("{}: {}; left in the file", path.display(), unread.kept.join("; "));
                    said.push(crate::i18n::tr("Some saved print settings could not be read. They are left in print.json, unused.").to_string());
                }
                (!said.is_empty()).then(|| said.join(" "))
            };
            if let Some(message) = message {
                pu.store.problem = Some(message.to_string());
                pu.store.unshown = true;
            }
        }
        Err(ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            log::warn!("{}: {e}; print settings will not be saved", path.display());
            let message = crate::i18n::tr_format!("Print settings could not be read, so changes to them will not be saved: {e}", e = e);
            pu.store.hold = Hold::Unreadable(message.clone());
            pu.store.problem = Some(message);
            pu.store.unshown = true;
        }
    }
    app.print.stored = Some(stored_json(&app.print));
}

/// Writes `bytes`, a `print.json` this version couldn't read in full, to a name beside it that holds nothing else.
fn keep_copy(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    for i in 1..=MAX_STORE_COPIES {
        let copy = path.with_file_name(if i == 1 { "print-unread.json".to_string() } else { format!("print-unread-{i}.json") });
        let held = lcc_engine::bounded_read::read_bounded(&copy, MAX_STORE_BYTES);
        if held.is_ok_and(|held| held == bytes) || lcc_engine::export::write_file_new_durable(&copy.to_string_lossy(), bytes)? {
            return Ok(());
        }
    }
    Err(format!("{}: too many print-unread copies are beside it", path.display()))
}

fn write_store(pu: &mut PrintUi, path: &std::path::Path, now: &Value) -> Result<(), String> {
    match &pu.store.hold {
        Hold::None => {}
        // (with nothing at the path any more, writing loses nothing)
        Hold::Unreadable(why) => match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => pu.store.hold = Hold::None,
            _ => return Err(why.clone()),
        },
        Hold::CopyFirst(bytes) => {
            keep_copy(path, bytes)?;
            pu.store.hold = Hold::None;
        }
    }
    let bytes = serde_json::to_vec_pretty(now).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_STORE_BYTES {
        return Err("the print settings and templates are too large to save".into());
    }
    lcc_engine::export::write_file_durable(&path.to_string_lossy(), &bytes)
}

const SAVE_ATTEMPTS: u32 = 3;

pub fn persist(app: &mut LccApp) -> Result<(), String> {
    let now = stored_json(&app.print);
    if app.print.stored.as_ref() == Some(&now) {
        return Ok(());
    }
    if let Some((v, n)) = &app.print.save_failed
        && *v == now
        && *n >= SAVE_ATTEMPTS
    {
        return Ok(());
    }
    let Some(path) = store_path(app) else { return Ok(()) };
    match write_store(&mut app.print, &path, &now) {
        Ok(()) => {
            app.print.stored = Some(now);
            app.print.save_failed = None;
            app.print.store.error = None;
            Ok(())
        }
        Err(e) => {
            let n = match &app.print.save_failed {
                Some((v, n)) if *v == now => n + 1,
                _ => 1,
            };
            app.print.save_failed = Some((now, n));
            let e = format!("{}: {e}", path.display());
            app.print.store.error = Some(e.clone());
            Err(e)
        }
    }
}

fn persist_reported(app: &mut LccApp, ctx: Option<&egui::Context>) {
    if let Err(e) = persist(app) {
        log::warn!("print settings not saved: {e}");
        if let (Some(ctx), Some((_, SAVE_ATTEMPTS))) = (ctx, &app.print.save_failed) {
            app.toast_error(ctx, crate::i18n::tr_format!("Print settings not saved: {e}", e = e));
        }
    }
}

fn state_json(app: &mut LccApp) -> Value {
    let (pages, photos, err) = match job_size(app) {
        Ok((pages, photos)) => (pages, photos, None),
        Err(e) => (0, 0, Some(e)),
    };
    let pu = &app.print;
    let mut guides = guides_json(pu);
    for (k, v) in [("units", json!(pu.units)), ("snap", json!(pu.snap)), ("gridSize", json!(pu.grid_size)), ("gridSizeUnit", json!("pt"))] {
        guides.insert(k.into(), v);
    }
    json!({
        "template": pu.template,
        "settings": serde_json::to_value(&pu.settings).unwrap_or(Value::Null),
        "page": pu.page + 1,
        "pages": pages,
        "photos": photos,
        "error": err,
        "infoOverlay": pu.info_overlay,
        "guides": guides,
        "selectedCell": pu.selected,
        "printer": pu.printer_uri,
        "profileName": pu.profile_name,
        "printers": pu.printers.iter().map(|p| json!({"name": p.name, "uri": p.uri, "info": p.info})).collect::<Vec<_>>(),
        "busy": pu.busy,
        "creation": pu.creation,
        "last": pu.last,
        "templates": builtin_templates().into_iter().map(|t| t.0).chain(pu.user_templates.iter().map(|t| t.name.clone())).collect::<Vec<_>>(),
        "userTemplates": pu.user_templates.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
        "templateFolders": crate::template_browser::listing(&pu.template_folders, &pu.user_templates),
        "media": pu.media.iter().map(|m| json!({"name": m.name, "w": m.size.w, "h": m.size.h, "margins": m.margins})).collect::<Vec<_>>(),
        "printerOptions": {
            "mediaTypes": pu.options.media_types, "mediaTypeDefault": pu.options.media_type_default,
            "mediaSources": pu.options.media_sources, "mediaSourceDefault": pu.options.media_source_default,
            "qualities": pu.options.qualities, "qualityDefault": pu.options.quality_default,
            "sides": pu.options.sides, "sidesDefault": pu.options.sides_default,
        },
        "driver": serde_json::to_value(&pu.settings.job.driver).unwrap_or(Value::Null),
        "untrustedCertificate": pu.untrusted.as_ref().map(|(h, f)| json!({"printer": h, "fingerprint": f})),
        "trustedCertificates": pu.trusted_certs.iter().map(|(h, f)| json!({"printer": h, "fingerprint": f})).collect::<Vec<_>>(),
        "trustOnFirstUse": pu.trust_on_first_use,
        "storeWarning": pu.store.problem,
        "saveError": pu.store.error,
    })
}

const MIN_CELL_PT: f32 = 7.2;
const MAX_CELL_PT: f32 = 2160.0;

pub(crate) const MAX_CELLS: usize = 64;

fn pt_per(unit: Unit) -> f32 {
    (72.0 / unit.per_inch()) as f32
}

/// `g` (a JSON number in `unit`) as a grid size in points, if it is one the grid takes (1 to 720 pt).
/// A limit written in another unit (720 pt is 10 in, 25.4 cm or 254 mm) comes out of f32 or f64
/// arithmetic a hair either side of the edge, so the edges are given 0.001 pt (a size 0.0000139 in
/// off the edge is the edge) and the result is held to the range.
fn grid_size_pt(g: &Value, unit: Unit) -> Option<f32> {
    let (lo, hi) = (f64::from(MIN_GRID_PT), f64::from(MAX_GRID_PT));
    let pt = g.as_f64()? * 72.0 / unit.per_inch();
    (lo - 0.001..=hi + 0.001).contains(&pt).then(|| pt.clamp(lo, hi) as f32)
}

fn fmt_len(pt: f32, unit: Unit) -> String {
    format!("{} {}", fmt_num(pt, unit), unit.label())
}

fn fmt_num(pt: f32, unit: Unit) -> String {
    let d = match unit {
        Unit::Inches | Unit::Centimeters => 2,
        Unit::Millimeters | Unit::Points => 1,
    };
    let v = format!("{:.*}", d, pt / pt_per(unit));
    if v.contains('.') { v.trim_end_matches('0').trim_end_matches('.').to_string() } else { v }
}

fn parse_len(text: &str, unit: Unit) -> Option<f32> {
    let t = text.trim().replace(',', ".");
    let split = t.find(|c: char| c.is_ascii_alphabetic() || c == '"').unwrap_or(t.len());
    let (num, suffix) = t.split_at(split);
    let unit = match suffix.trim() {
        "" => unit,
        "in" | "\"" => Unit::Inches,
        "cm" => Unit::Centimeters,
        "mm" => Unit::Millimeters,
        "pt" => Unit::Points,
        _ => return None,
    };
    let v: f32 = num.trim().parse().ok()?;
    (v.is_finite() && v > 0.0).then(|| v * pt_per(unit))
}

fn len_param(p: &Value, key: &str, unit: Unit) -> Result<Option<f32>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| format!("{key} must be a number"))?;
            Ok(Some(n as f32 * pt_per(unit)))
        }
    }
}

fn check_side(key: &str, pt: f32, unit: Unit) -> Result<f32, String> {
    if (MIN_CELL_PT..=MAX_CELL_PT).contains(&pt) {
        Ok(pt)
    } else {
        Err(format!("{key} must be between {} and {}", fmt_len(MIN_CELL_PT, unit), fmt_len(MAX_CELL_PT, unit)))
    }
}

/// Which of a Custom Package's pages the preview's page `shown` is, and so the one its cells are edited on:
/// the job repeats the pages in turn.
fn package_page(pages: usize, shown: usize) -> usize {
    shown % pages.max(1)
}

/// The preview's page, within the job.
fn shown_page(app: &mut LccApp) -> usize {
    job_size(app).map_or(app.print.page, |(pages, _)| app.print.page.min(pages.saturating_sub(1)))
}

/// Holds cell rectangle `r` to a page of `size`.
fn place_on_page(r: &mut lcc_layout::Rect, size: lcc_layout::Size) {
    r.w = r.w.min(size.w);
    r.h = r.h.min(size.h);
    r.x = r.x.clamp(0.0, (size.w - r.w).max(0.0));
    r.y = r.y.clamp(0.0, (size.h - r.h).max(0.0));
}

fn edit_cell(s: &mut PrintSettings, p: &Value, unit: Unit, shown: usize) -> Result<Value, String> {
    let index = match p.get("index") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or("index must be a cell number from 0")? as usize),
    };
    let remove = bool_param(p, "remove")?.unwrap_or(false);
    if remove && index.is_none() {
        return Err("remove needs the index of the cell".into());
    }
    let w = len_param(p, "w", unit)?.map(|v| check_side("w", v, unit)).transpose()?;
    let h = len_param(p, "h", unit)?.map(|v| check_side("h", v, unit)).transpose()?;
    let x = len_param(p, "x", unit)?;
    let y = len_param(p, "y", unit)?;
    let content = s.page.content();
    let size = s.page.size;
    let (index, cells) = match &mut s.layout {
        LayoutStyle::SingleImage { .. } => return Err("cells are sized in Picture Package and Custom Package; the grid sizes its own".into()),
        LayoutStyle::PicturePackage(spec) => {
            if x.is_some() || y.is_some() {
                return Err("Picture Package places its cells itself: give w and h only".into());
            }
            let i = match (index, remove) {
                (None, _) => {
                    if spec.cells.len() >= MAX_CELLS {
                        return Err(format!("a package holds at most {MAX_CELLS} cells"));
                    }
                    let (w, h) = w.zip(h).ok_or("a new cell needs w and h")?;
                    spec.cells.push(lcc_layout::Size::new(w, h));
                    spec.cells.len() - 1
                }
                (Some(i), true) => {
                    if i >= spec.cells.len() {
                        return Err(format!("no cell {i}"));
                    }
                    spec.cells.remove(i);
                    i
                }
                (Some(i), false) => {
                    let c = spec.cells.get_mut(i).ok_or_else(|| format!("no cell {i}"))?;
                    c.w = w.unwrap_or(c.w);
                    c.h = h.unwrap_or(c.h);
                    i
                }
            };
            (i, spec.cells.iter().map(|c| json!({"w": c.w, "h": c.h})).collect::<Vec<_>>())
        }
        LayoutStyle::CustomPackage { pages } => {
            if pages.is_empty() {
                pages.push(lcc_layout::PageLayout { cells: Vec::new(), guides: Vec::new() });
            }
            let at = package_page(pages.len(), shown);
            let Some(pg) = pages.get_mut(at) else { return Err("no page".into()) };
            let i = match (index, remove) {
                (None, _) => {
                    if pg.cells.len() >= MAX_CELLS {
                        return Err(format!("a package holds at most {MAX_CELLS} cells"));
                    }
                    let (w, h) = w.zip(h).ok_or("a new cell needs w and h")?;
                    let mut r = lcc_layout::Rect::new(x.unwrap_or(content.x), y.unwrap_or(content.y), w, h);
                    place_on_page(&mut r, size);
                    pg.cells.push(lcc_layout::Cell::photo(r));
                    pg.cells.len() - 1
                }
                (Some(i), true) => {
                    if i >= pg.cells.len() {
                        return Err(format!("no cell {i}"));
                    }
                    pg.cells.remove(i);
                    i
                }
                (Some(i), false) => {
                    let c = pg.cells.get_mut(i).ok_or_else(|| format!("no cell {i}"))?;
                    let r = &mut c.rect;
                    r.w = w.unwrap_or(r.w);
                    r.h = h.unwrap_or(r.h);
                    r.x = x.unwrap_or(r.x);
                    r.y = y.unwrap_or(r.y);
                    place_on_page(r, size);
                    i
                }
            };
            (i, pg.cells.iter().map(|c| json!({"x": c.rect.x, "y": c.rect.y, "w": c.rect.w, "h": c.rect.h})).collect::<Vec<_>>())
        }
    };
    let index = (!remove).then_some(index);
    Ok(json!({"index": index, "cells": cells, "unit": unit}))
}

/// Drops what was read of the chosen printer (its paper sizes and options).
fn forget_printer(pu: &mut PrintUi) {
    pu.media.clear();
    pu.options = Default::default();
    pu.untrusted = None;
}

/// Whether `printer`'s paper sizes and options are asked for over IPP: not for a Windows printer name,
/// which goes to the system's spooler.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))] // the web build asks no printer
fn asks_over_ipp(printer: &str, windows: bool) -> bool {
    !(windows && lcc_print::send::is_system_printer(printer))
}

fn new_cell_row(ui: &mut egui::Ui, ctx: &egui::Context, cell: &mut (f32, f32), unit: Unit) -> bool {
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Custom Size"));
        if let Some(v) = len_field(ui, "print:newCellW", cell.0, unit) {
            cell.0 = v;
        }
        ui.label("×");
        if let Some(v) = len_field(ui, "print:newCellH", cell.1, unit) {
            cell.1 = v;
        }
        ui.label(unit.label());
        let b = ui.button(crate::i18n::tr("Add Cell"));
        register(ctx, "print:addCustomCell", b.rect);
        b.clicked()
    })
    .inner
}

fn pos_field(ui: &mut egui::Ui, id: &str, pt: f32, unit: Unit) -> Option<f32> {
    let key = egui::Id::new(("print-len", id));
    let mut text = ui.data_mut(|d| d.get_temp::<String>(key)).unwrap_or_else(|| fmt_num(pt, unit));
    let r = crate::text_field::TextField::singleline(id, &mut text).width(52.0).select_on_focus(true).show(ui);
    let out = if r.committed() && text != fmt_num(pt, unit) {
        let t = text.trim();
        if t.trim_end_matches(|c: char| c.is_ascii_alphabetic()).trim().parse::<f32>() == Ok(0.0) { Some(0.0) } else { parse_len(t, unit) }
    } else {
        None
    };
    if r.editing && !r.committed() && !r.cancelled() {
        ui.data_mut(|d| d.insert_temp(key, text));
    } else {
        ui.data_mut(|d| d.remove::<String>(key));
    }
    out
}

fn len_field(ui: &mut egui::Ui, id: &str, pt: f32, unit: Unit) -> Option<f32> {
    len_field_in(ui, id, pt, unit, (MIN_CELL_PT, MAX_CELL_PT))
}

/// What a length box commits: `text` in `unit` (or its own), held to `limits` (points); `None` for text that isn't a length.
fn commit_len(text: &str, unit: Unit, limits: (f32, f32)) -> Option<f32> {
    parse_len(text, unit).map(|v| v.clamp(limits.0, limits.1))
}

/// [`len_field`] for a length with its own `limits` (points).
fn len_field_in(ui: &mut egui::Ui, id: &str, pt: f32, unit: Unit, limits: (f32, f32)) -> Option<f32> {
    let key = egui::Id::new(("print-len", id));
    let mut text = ui.data_mut(|d| d.get_temp::<String>(key)).unwrap_or_else(|| fmt_num(pt, unit));
    let r = crate::text_field::TextField::singleline(id, &mut text).width(52.0).select_on_focus(true).show(ui);
    // (leaving a box as it was shown must not round the length to what is shown)
    let out = if r.committed() && text != fmt_num(pt, unit) { commit_len(&text, unit, limits) } else { None };
    if r.editing && !r.committed() && !r.cancelled() {
        ui.data_mut(|d| d.insert_temp(key, text));
    } else {
        ui.data_mut(|d| d.remove::<String>(key));
    }
    out
}

fn run_inner(app: &mut LccApp, id: &str, p: &Value) -> Result<Value, String> {
    match id {
        "printui.template" => {
            let name = p.get("name").and_then(Value::as_str).ok_or("missing name")?.trim();
            let builtin = builtin_templates().into_iter().find(|t| t.0.eq_ignore_ascii_case(name));
            let found = builtin.or_else(|| {
                let t = app.print.user_templates.get(user_template_at(&app.print.user_templates, name)?)?;
                Some((t.name.clone(), t.settings.clone()))
            });
            let (n, s) = found.ok_or_else(|| format!("no print template named {name}"))?;
            app.print.settings = s;
            app.print.template = Some(n);
            app.print.page = 0;
        }
        "printui.set" => {
            let patch = p.get("settings").unwrap_or(p);
            app.print.settings = app.print.settings.patched(patch).map_err(|e| e.to_string())?;
        }
        "printui.pageSetup" => {
            let mut s = app.print.settings.clone();
            let cur = s.page.size;
            let landscape = bool_param(p, "landscape")?.unwrap_or(cur.w > cur.h);
            let (size, margins) = match (string_param(p, "paper")?, string_param(p, "media")?) {
                (Some(_), Some(_)) => return Err("give paper or media, not both".into()),
                (Some(k), None) => (lcc_print::job::paper(k).ok_or_else(|| format!("unknown paper {k}"))?.size, None),
                (None, Some(m)) => match app.print.media.iter().find(|x| x.name == m) {
                    Some(x) => (x.size, Some(x.margins)),
                    None => (lcc_print::ipp::pwg_media_size(m).ok_or_else(|| format!("unknown printer paper {m}"))?, None),
                },
                (None, None) => (cur, None),
            };
            s.set_paper(size, landscape);
            if let Some(m) = margins {
                s.fit_printer_margins(m);
            }
            // a refused size leaves the layout as it was
            s.validate().map_err(|e| e.to_string())?;
            app.print.settings = s;
        }
        "printui.page" => {
            let int = |key| param(p, key, "a whole number", Value::as_i64);
            let (page, delta) = (int("page")?, int("delta")?);
            let last = i64::try_from(job_size(app)?.0.max(1) - 1).unwrap_or(i64::MAX);
            let want = match (page, delta) {
                (Some(pg), _) => Some(pg.saturating_sub(1)),
                (None, Some(d)) => Some(i64::try_from(app.print.page).unwrap_or(i64::MAX).saturating_add(d)),
                (None, None) => None,
            };
            if let Some(want) = want {
                let want = usize::try_from(want.clamp(0, last)).unwrap_or(0);
                if want != app.print.page {
                    // the selected cell was one of the page left behind
                    app.print.selected = None;
                }
                app.print.page = want;
            }
        }
        "printui.infoOverlay" => {
            let on = bool_param(p, "on")?;
            let pu = &mut app.print;
            pu.info_overlay = on.unwrap_or(!pu.info_overlay);
        }
        "printui.guides" => {
            // everything is read and checked first, so a refused call changes nothing
            let unit_of = |u: &Value| serde_json::from_value::<Unit>(u.clone()).map_err(|_| format!("unknown unit {u}: in, cm, mm or pt"));
            let units = p.get("units").map(unit_of).transpose()?;
            let snap = match p.get("snap") {
                Some(s) => Some(serde_json::from_value::<Snap>(s.clone()).map_err(|_| format!("unknown snap {s}: off, cells or grid"))?),
                None => None,
            };
            let unit = p.get("unit").map(unit_of).transpose()?;
            let grid = match p.get("gridSize") {
                Some(g) => {
                    // in `unit`, else in the panel's units (as it stands after this call's `units`)
                    let unit = unit.or(units).unwrap_or(app.print.units);
                    Some(grid_size_pt(g, unit).ok_or_else(|| {
                        // the exact limits are in points: the unit's figures are rounded (1 pt is 0.01 in)
                        format!(
                            "gridSize must be a number of {} from {} to {} (1 to 720 pt)",
                            unit.label(),
                            fmt_num(MIN_GRID_PT, unit),
                            fmt_num(MAX_GRID_PT, unit)
                        )
                    })?)
                }
                None if unit.is_some() => return Err("unit is the unit of gridSize: give gridSize too".into()),
                None => None,
            };
            // the flags: a value that is not true or false is refused, not skipped
            let flags = guides_json(&app.print);
            if let Some((k, v)) = flags.keys().find_map(|k| p.get(k).filter(|v| !v.is_boolean()).map(|v| (k, v))) {
                return Err(format!("{k} must be true or false, not {v}"));
            }
            let pu = &mut app.print;
            for (k, _, f) in guide_flags(pu) {
                if let Some(v) = p.get(k).and_then(Value::as_bool) {
                    *f = v;
                }
            }
            pu.units = units.unwrap_or(pu.units);
            pu.snap = snap.unwrap_or(pu.snap);
            pu.grid_size = grid.unwrap_or(pu.grid_size);
        }
        "printui.toggleGuides" => app.print.show = !app.print.show,
        "printui.toggleRulers" => app.print.rulers = !app.print.rulers,
        "printui.cell" => {
            let unit = match p.get("unit") {
                Some(u) => serde_json::from_value(u.clone()).map_err(|_| format!("unknown unit {u}: in, cm, mm or pt"))?,
                None => app.print.units,
            };
            let shown = shown_page(app);
            let out = edit_cell(&mut app.print.settings, p, unit, shown)?;
            if matches!(app.print.settings.layout, LayoutStyle::CustomPackage { .. }) {
                app.print.selected = out.get("index").and_then(Value::as_u64).map(|i| i as usize);
            }
            return Ok(out);
        }
        "printui.saveTemplate" => {
            let name = p.get("name").and_then(Value::as_str).ok_or("missing name")?;
            let folder = crate::template_browser::folder_param(&app.print.template_folders, p)?;
            let replace = match p.get("replace") {
                None | Some(Value::Null) => false,
                Some(v) => v.as_bool().ok_or_else(|| format!("`replace` must be true or false, not {v}"))?,
            };
            save_template(&mut app.print, name, folder, replace)?;
        }
        "printui.createTemplateFolder" | "printui.renameTemplateFolder" | "printui.deleteTemplateFolder" | "printui.moveTemplate" => {
            let op = match id {
                "printui.createTemplateFolder" => "create",
                "printui.renameTemplateFolder" => "rename",
                "printui.deleteTemplateFolder" => "delete",
                _ => "move",
            };
            let pu = &mut app.print;
            return crate::template_browser::folder_command(op, &mut pu.template_folders, &mut pu.user_templates, p);
        }
        "printui.deleteTemplate" => {
            let name = p.get("name").and_then(Value::as_str).ok_or("missing name")?;
            let at = user_template_at(&app.print.user_templates, name).ok_or_else(|| format!("no user print template named {name}"))?;
            let gone = app.print.user_templates.remove(at).name;
            if app.print.template.as_deref() == Some(gone.as_str()) {
                app.print.template = None;
            }
        }
        "printui.media" => {
            let uri = string_param(p, "uri")?.unwrap_or(&app.print.printer_uri).trim().to_string();
            if uri.is_empty() {
                return Err("no printer: give uri or choose one (printui.printers)".into());
            }
            app.print.printer_uri = uri.clone();
            // what was read of the printer before is not this one's
            forget_printer(&mut app.print);
            #[cfg(not(target_arch = "wasm32"))]
            {
                if !asks_over_ipp(&uri, cfg!(windows)) {
                    return Ok(state_json(app));
                }
                let asked = uri.clone();
                crate::tasks::spawn(
                    app,
                    "Reading printer paper sizes",
                    crate::tasks::Row::Show("printer", lcc_engine::activity::Cancel::Drop("asks the printer about itself; writes nothing")),
                    move || lcc_print::ipp::printer_info(&uri),
                    move |app, ctx, r| {
                        sync_trust(&mut app.print);
                        // another printer was chosen while this one was being asked
                        if app.print.printer_uri.trim() != asked {
                            return;
                        }
                        match r {
                            Ok(info) => {
                                let n = info.media.len();
                                app.print.media = info.media;
                                app.print.options = info.options;
                                app.print.untrusted = None;
                                app.toast(ctx, crate::i18n::tr_format!("{n} paper size(s) from the printer", n = n));
                            }
                            Err(lcc_print::PrintError::UntrustedCertificate { printer, fingerprint }) => {
                                let e = lcc_print::PrintError::UntrustedCertificate { printer: printer.clone(), fingerprint: fingerprint.clone() };
                                app.print.untrusted = Some((printer, fingerprint));
                                app.toast_error(ctx, e.to_string());
                            }
                            Err(e) => app.toast_error(ctx, e.to_string()),
                        }
                    },
                )?;
                return Ok(json!({"background": true}));
            }
            #[cfg(target_arch = "wasm32")]
            return Err("printing is not available in the browser".into());
        }
        "printui.driver" => {
            let mut d = app.print.settings.job.driver.clone();
            let keyword = |k: &str| -> Result<Option<Option<String>>, String> {
                match p.get(k) {
                    None => Ok(None),
                    Some(Value::Null) => Ok(Some(None)),
                    Some(Value::String(v)) if v.trim().is_empty() => Ok(Some(None)),
                    Some(Value::String(v)) if lcc_print::ipp::is_keyword(v) => Ok(Some(Some(v.clone()))),
                    Some(_) => Err(format!("{k} must be a printer keyword (no spaces) or null")),
                }
            };
            if let Some(v) = keyword("mediaType")? {
                d.media_type = v;
            }
            if let Some(v) = keyword("mediaSource")? {
                d.media_source = v;
            }
            if let Some(v) = keyword("sides")? {
                d.sides = v;
            }
            match p.get("printQuality") {
                None => {}
                Some(Value::Null) => d.print_quality = None,
                Some(v) => {
                    let q = v
                        .as_i64()
                        .or_else(|| match v.as_str() {
                            Some("draft") => Some(3),
                            Some("normal") => Some(4),
                            Some("high") => Some(5),
                            _ => None,
                        })
                        .filter(|&q| i32::try_from(q).is_ok_and(|q| lcc_print::ipp::QUALITIES.contains(&q)))
                        .ok_or("printQuality must be 3 (draft), 4 (normal), 5 (high), their names, or null")?;
                    d.print_quality = Some(q as i32);
                }
            }
            app.print.settings.job.driver = d;
        }
        "printui.trustCertificate" => {
            let uri = string_param(p, "uri")?.map(str::to_string).unwrap_or_else(|| app.print.printer_uri.clone());
            let fp = match string_param(p, "fingerprint")? {
                Some(f) => f.to_string(),
                None => app.print.untrusted.as_ref().map(|u| u.1.clone()).ok_or("no refused printer certificate: give fingerprint")?,
            };
            if uri.trim().is_empty() {
                return Err("no printer: give uri".into());
            }
            lcc_print::ipp::trust_certificate(&uri, &fp).map_err(|e| e.to_string())?;
            sync_trust(&mut app.print);
            app.print.untrusted = None;
            return Ok(json!({"trusted": app.print.trusted_certs.iter().map(|(h, f)| json!({"printer": h, "fingerprint": f})).collect::<Vec<_>>()}));
        }
        "printui.trustOnFirstUse" => {
            let on = p.get("on").and_then(Value::as_bool).ok_or("on must be true or false")?;
            app.print.trust_on_first_use = on;
            lcc_print::ipp::set_trust_on_first_use(on);
        }
        "printui.profile" => {
            let path = match p.get("path") {
                Some(Value::Null) => None,
                Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
                Some(_) => return Err("path must be an ICC profile file or null".into()),
                None => {
                    let req =
                        crate::pick::PickRequest::file(crate::i18n::tr("Choose Printer Profile"), crate::i18n::tr("ICC profile"), &["icc", "icm"]);
                    match crate::pick::ask(app, id, p, "path", req, |_| None) {
                        crate::pick::Picked::Now(paths) => Some(paths.into_iter().next().ok_or("cancelled")?),
                        crate::pick::Picked::Later => return Ok(json!({"pending": "path"})),
                        crate::pick::Picked::Unavailable => return Err("no file dialog on this platform; supply path".into()),
                    }
                }
            };
            let mut color = app.print.settings.job.color.clone();
            color.profile = path;
            let job = lcc_print::color::ColorJob::load(&color).map_err(|e| e.to_string())?;
            app.print.settings.job.color = color;
            app.print.profile_name = job.profile_name;
        }
        "printui.printers" => {
            let server = string_param(p, "server")?.unwrap_or(&app.print.cups_server).trim().to_string();
            if server.is_empty() {
                return Err("server must name a print server, such as localhost:631".into());
            }
            app.print.cups_server = server.clone();
            #[cfg(not(target_arch = "wasm32"))]
            {
                crate::tasks::spawn(
                    app,
                    "Finding printers",
                    crate::tasks::Row::Show("printer", lcc_engine::activity::Cancel::Drop("asks the print server for its printers; writes nothing")),
                    move || lcc_print::send::find_printers(&server),
                    |app, ctx, r| match r {
                        Ok(list) => {
                            if app.print.printer_uri.is_empty()
                                && let Some(first) = list.first()
                            {
                                app.print.printer_uri = first.uri.clone();
                            }
                            let n = list.len();
                            app.print.printers = list;
                            app.toast(ctx, crate::i18n::tr_format!("{n} printer(s) found", n = n));
                        }
                        Err(e) => app.toast_error(ctx, e.to_string()),
                    },
                )?;
                return Ok(json!({"background": true}));
            }
            #[cfg(target_arch = "wasm32")]
            return Err("printing is not available in the browser".into());
        }
        "printui.saveCreation" => {
            let count = job_count(app, false);
            check_job_count(count, "a saved print", MAX_SAVED_PHOTOS)?;
            let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).ok_or("missing name")?.to_string();
            let (_, ids) = document(app)?;
            if ids.is_empty() {
                return Err("no photos to save in the print".into());
            }
            let settings = serde_json::to_value(&app.print.settings).map_err(|e| e.to_string())?;

            let same = app.print.creation.filter(|c| {
                app.session
                    .catalog
                    .album(lcc_catalog::AlbumId(*c))
                    .is_some_and(|a| a.name == name && a.creation.as_ref().is_some_and(|k| k.kind == "print"))
            });
            let cid = match same {
                Some(c) => {
                    app.run("creation.update", json!({"id": c, "settings": settings, "ids": ids}))?;
                    c
                }
                None => app
                    .run("creation.save", json!({"kind": "print", "name": name, "settings": settings, "ids": ids}))?
                    .get("id")
                    .and_then(Value::as_u64)
                    .ok_or("the print was not saved")?,
            };
            app.print.creation = Some(cid);
        }
        "printui.openCreation" => {
            let cid = p.get("id").and_then(Value::as_u64).ok_or("missing id")?;
            let r = app.run("creation.get", json!({"id": cid}))?;
            if r.field("kind") != "print" {
                return Err("not a Saved Print".into());
            }

            if let Some(st) = r.field("document").get("settings").filter(|v| v.is_object()) {
                app.print.settings = PrintSettings::from_json(&st.to_string()).map_err(|e| e.to_string())?;
                app.print.template = None;
            }
            app.print.creation = Some(cid);
            app.print.page = 0;
        }
        _ => {}
    }
    Ok(state_json(app))
}

/// Writes `files` (path, bytes) with `write`, after every path is checked against the library's
/// originals once more: the pages were rendered since the first check, and a name that was free
/// then may be a link to an original now. Any path refused means nothing is written.
fn write_checked(
    guard: &lcc_engine::originals::OriginalGuard,
    files: &[(&str, &[u8])],
    write: &dyn Fn(&str, &[u8]) -> Result<(), String>,
) -> Result<(), String> {
    files.iter().try_for_each(|(path, _)| guard.check(std::path::Path::new(path)))?;
    files.iter().try_for_each(|(path, bytes)| write(path, bytes))
}

fn start(app: &mut LccApp, id: &str, p: &Value) -> Result<Value, CommandError> {
    if cfg!(target_arch = "wasm32") {
        return Err("printing is not available in the browser".into());
    }
    if app.print.busy {
        return Err("a print is already running".into());
    }
    let one = id == "printui.printOne";
    let mut settings = app.print.settings.clone();
    if let Some(d) = p.get("destination") {
        settings.destination = serde_json::from_value(d.clone()).map_err(|e| format!("destination: {e}"))?;
    }
    let named = named_ids(p)?;
    check_job_count(named.as_ref().map_or_else(|| job_count(app, one), Vec::len), "a print", MAX_JOB_PHOTOS)?;
    let basis = if one {
        SelectionBasis::One
    } else if named.is_some() || !app.session.selection.ids.is_empty() {
        SelectionBasis::Selection
    } else {
        SelectionBasis::AllVisible
    };
    let ids = match named {
        Some(ids) => ids,
        None => job_photos(app, one),
    };
    if ids.is_empty() {
        return Err("no photos to print".into());
    }
    if let Some(gone) = ids.iter().find(|id| app.session.catalog.photo(**id).is_none()) {
        return Err(format!("no photo {}", gone.0).into());
    }
    let printer = string_param(p, "printer")?.map(str::to_string).unwrap_or_else(|| app.print.printer_uri.clone());
    let given_path = string_param(p, "path")?.map(str::to_string).filter(|s| !s.trim().is_empty());
    let doc = settings.build(&ids_text(&ids)).map_err(|e| e.to_string())?;
    // what needs no file and no printer: the address's form, then whether this computer can hold the job, then
    // whether a large one is wanted; only then is a file name asked for
    if settings.destination == Destination::Printer {
        if printer.trim().is_empty() {
            return Err("choose a printer (Find Printers, or enter an ipp:// URI or, on Windows, the printer's name)".into());
        }
        lcc_print::send::check_printer(&printer).map_err(|e| e.to_string())?;
    }
    let dpi = if settings.job.draft { settings.job.dpi.min(150.0) } else { settings.job.dpi };
    let depth = if settings.job.color.bit16 && settings.destination != Destination::Jpeg {
        lcc_pipeline::OutputDepth::U16
    } else {
        lcc_pipeline::OutputDepth::U8
    };
    // (pages are drawn at the job's own resolution even in a draft, and a printer may want them as pictures)
    let output = if settings.destination == Destination::Pdf { JobOutput::Pdf } else { JobOutput::Paged { dpi: settings.job.dpi, bleed: false } };
    let budget = JobBudget::here(app.session.job_memory_override, None);
    let refused = |e: lcc_engine::creations::PrepareError| {
        CommandError::from(e.into_engine("this print", "print fewer photos, or use a smaller paper or a lower resolution"))
    };
    let root = app.session.scratch_dir.clone();
    let asked = lcc_engine::creations::spill_asked(p).map_err(|e| e.to_string())?;
    let shapes = lcc_engine::creations::photo_shapes(&app.session, &doc);
    let spill = lcc_engine::creations::precheck_print(&doc, &shapes, dpi, depth, output, &budget, root.as_deref(), asked).map_err(refused)?;
    let review = lcc_engine::creations::review_of(&app.session, &doc, dpi, settings.destination.clone(), settings.job.copies, basis);
    lcc_engine::creations::confirmed(p, review)?;
    let path = match settings.destination {
        Destination::Printer => String::new(),
        Destination::Pdf | Destination::Jpeg => match given_path {
            Some(path) => path,
            None => {
                let (ext, filter): (&'static [&'static str], &str) =
                    if settings.destination == Destination::Pdf { (&["pdf"], "PDF") } else { (&["jpg", "jpeg"], "JPEG") };
                let name = if settings.destination == Destination::Pdf { "Print.pdf" } else { "Print.jpg" };
                let req = crate::pick::PickRequest::save(crate::i18n::tr("Print to File"), filter, ext, name);
                let mut params = p.clone();
                if let Some(o) = params.as_object_mut() {
                    o.insert("destination".into(), serde_json::to_value(&settings.destination).unwrap_or(Value::Null));
                }
                match crate::pick::ask(app, id, &params, "path", req, |_| None) {
                    crate::pick::Picked::Now(paths) => paths.into_iter().next().ok_or("cancelled")?,
                    crate::pick::Picked::Later => return Ok(json!({"pending": "path"})),
                    crate::pick::Picked::Unavailable => return Err("no save dialog on this platform; supply path".into()),
                }
            }
        },
    };
    // every file this print writes, not only the one the user named: a JPEG print of several
    // pages writes `stem-1.jpg`, `stem-2.jpg`, …, any of which could be an original
    let targets = match settings.destination {
        Destination::Printer => Vec::new(),
        Destination::Pdf => vec![path.clone()],
        Destination::Jpeg => lcc_engine::creations::page_paths(&path, doc.pages.len(), 1, Some("jpg")),
    };
    for t in &targets {
        app.session.check_write_target(t)?;
    }
    let guard = app.session.original_guard();

    let color = lcc_print::color::ColorJob::load(&settings.job.color).map_err(|e| e.to_string())?;
    let mut prepared =
        lcc_engine::creations::prepare_jobs_spilling(&mut app.session, &doc, dpi, depth, output, &budget, "print", spill).map_err(refused)?;
    let finish = lcc_engine::creations::PrintFinish { sharpening: settings.job.sharpening, media: settings.job.media, color: color.clone() };
    prepared.set_finish(finish);
    let pages = doc.pages.len();
    let title = app.print.template.clone().unwrap_or_else(|| "Print".into());
    let write = app.services.write_shared.clone();
    app.print.busy = true;
    let dest = settings.destination.clone();
    // the row's ✕ and Quit stop it between renders and pages, before anything is written or sent;
    // from the last page on (the file written, the job sent) it can't stop, and the row says so
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop = cancel.clone();
    let work = move |handle: lcc_engine::activity::TaskHandle| -> Result<Value, String> {
        // memory running short: the row says so, and critical memory pauses it (✕ ends the pause)
        let say = |note: lcc_engine::pressure_watch::Note| handle.detail(note.text());
        let stopped = || stop.load(std::sync::atomic::Ordering::Relaxed);
        let watch = lcc_engine::pressure_watch::Watch::with_row(&say, &stopped);
        let src = match lcc_engine::creations::run_jobs_on_row(prepared, &watch) {
            Ok(src) => src,
            // stopped for memory with nothing written: a result like any other, not an error
            Err(lcc_engine::creations::RenderStop::Pressure(refusal)) => return Ok(json!({"stopped": "pressure", "held": refusal.needed})),
            Err(e) => return Err(e.to_string()),
        };
        let small = src.warning().map(str::to_string);
        let text = lcc_print::text::ShapedText::with_system_fonts();
        let progress = &mut |page: usize, pages: usize| {
            if page.saturating_add(1) >= pages {
                handle.set_cancellable(false);
            }
            // (read after turning it off: a stop accepted before is still honoured)
            !stop.load(std::sync::atomic::Ordering::Relaxed)
        };
        let write_file = |path: &str, bytes: &[u8]| -> Result<(), String> {
            match &write {
                Some(w) => w(path, bytes),
                None => lcc_engine::export::write_file(path, bytes),
            }
        };
        match dest {
            Destination::Pdf | Destination::Printer => {
                let opt = lcc_print::output::PdfOptions {
                    metadata: lcc_pdf::Metadata {
                        title: Some(title.clone()),
                        creator: Some(lcc_brand::DISPLAY_NAME.to_string()),
                        ..Default::default()
                    },
                    output_intent: color.profile.clone().map(|profile| lcc_pdf::OutputIntent {
                        subtype: "GTS_PDFX".into(),
                        identifier: color.profile_name.clone().unwrap_or_else(|| "Printer profile".into()),
                        info: color.profile_name.clone(),
                        components: lcc_print::color::profile_channels(&profile),
                        profile,
                    }),
                    photo_profile: color.profile.clone(),
                    page_counts: Vec::new(),
                };
                if dest == Destination::Printer {
                    let user = std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_else(|_| "user".into());
                    let send = lcc_print::send::SendOptions {
                        user,
                        title: title.clone(),
                        pdf: opt,
                        wait: std::time::Duration::from_secs(20),
                        poll: std::time::Duration::from_millis(500),
                    };
                    let sent =
                        lcc_print::send::send_to_printer(&printer, &doc, &settings, &src, &text, &send, progress).map_err(|e| e.to_string())?;
                    return Ok(json!({
                        "printer": printer,
                        "job": sent.jobs.last().copied().unwrap_or(0),
                        "jobs": sent.jobs,
                        "format": sent.format,
                        "copies": sent.copies,
                        "state": sent.state.as_ref().map(|s| s.label()),
                        "pages": sent.pages,
                        "warnings": with_warning(sent.warnings, &small),
                    }));
                }
                let out = lcc_print::output::to_pdf(&doc, &settings, &src, &text, &opt, progress).map_err(|e| e.to_string())?;
                let bytes = out.files.into_iter().next().ok_or("the PDF was not written")?;
                write_checked(&guard, &[(&path, &bytes)], &write_file)?;
                Ok(json!({"path": path, "pages": out.pages, "bytes": bytes.len(), "warnings": with_warning(out.warnings, &small)}))
            }
            Destination::Jpeg => {
                let out = lcc_print::output::to_jpeg_icc(&doc, &settings, &src, &text, color.profile.as_deref().map(Vec::as_slice), progress)
                    .map_err(|e| e.to_string())?;
                // all the names are checked again, now, before the first is written
                let paths = lcc_engine::creations::page_paths(&path, out.files.len(), 1, Some("jpg"));
                let files: Vec<(&str, &[u8])> = paths.iter().map(String::as_str).zip(out.files.iter().map(Vec::as_slice)).collect();
                write_checked(&guard, &files, &write_file)?;
                Ok(json!({"paths": paths, "pages": out.pages, "warnings": with_warning(out.warnings, &small)}))
            }
        }
    };
    crate::tasks::spawn_tracked_died(
        app,
        "Printing",
        "export",
        cancel,
        work,
        |app, ctx, r: Result<Value, String>| {
            app.print.busy = false;
            sync_trust(&mut app.print);
            match r {
                Ok(v) if v.get("stopped").and_then(Value::as_str) == Some("pressure") => {
                    let msg = crate::i18n::tr("Printing stopped: the computer ran short of memory. Nothing was written or sent.").to_string();
                    app.print.last = Some(v);
                    app.toast_error(ctx, msg);
                }
                Ok(v) => {
                    let mut msg = if let Some(j) = v.get("job") {
                        crate::i18n::tr_format!("Sent {n} page(s) to the printer (job {j})", n = v.field("pages"), j = j)
                    } else {
                        crate::i18n::tr_format!("Printed {n} page(s) to file", n = v.field("pages"))
                    };
                    msg += &crate::export_task::warnings_note(&lcc_engine::export_warnings::warnings_of(&v));
                    app.print.last = Some(v);
                    app.toast(ctx, msg);
                }
                Err(e) => {
                    app.print.last = Some(json!({"error": e}));
                    app.toast_error(ctx, e);
                }
            }
        },
        // a worker that died never reaches the step above, which is the one that frees the next print
        |app, ctx, why| {
            app.print.busy = false;
            app.print.last = Some(json!({"error": why}));
            app.toast_error(ctx, why);
        },
    )
    .inspect_err(|_| app.print.busy = false)?;
    Ok(json!({"background": true, "pages": pages, "photos": ids.len()}))
}

pub struct PrintModule;

const PRINT_KEYS: &[ModuleKey] =
    &[("Left", "printui.page", r#"{"delta": -1}"#), ("Right", "printui.page", r#"{"delta": 1}"#), crate::help_overlay::KEY];

impl Module for PrintModule {
    fn id(&self) -> ModuleId {
        ModuleId::Print
    }
    fn left_panels(&self) -> &'static [PanelId] {
        crate::module::PRINT_LEFT
    }
    fn right_panels(&self) -> &'static [PanelId] {
        crate::module::PRINT_RIGHT
    }
    // `center` places both columns itself
    fn own_sides(&self) -> bool {
        true
    }
    fn toolbar(&self, ui: &mut egui::Ui, app: &mut LccApp) {
        toolbar(ui, app);
    }
    fn center(&self, ui: &mut egui::Ui, app: &mut LccApp) {
        center(ui, app);
    }
    fn keymap(&self) -> &'static [ModuleKey] {
        PRINT_KEYS
    }
    fn command_prefixes(&self) -> &'static [&'static str] {
        &["print.", "printui."]
    }
}

fn cmd(app: &mut LccApp, ctx: &egui::Context, id: &str, p: Value) {
    let result = app.run(id, p);
    app.report(ctx, result);
}

fn toolbar(ui: &mut egui::Ui, app: &mut LccApp) {
    let t = Tokens::get(ui.ctx());
    let n = job_size(app).map(|s| s.0).unwrap_or(0);
    let photos = job_count(app, false);
    egui::Panel::bottom("print_toolbar")
        .exact_size(crate::look::dense(ui).map_or(t.bottom_bar_h, |s| s.grid.footer_h))
        .frame(egui::Frame::NONE.fill(crate::look::dense(ui).map_or(t.chrome, |s| s.panel)).inner_margin(egui::Margin {
            left: 12,
            right: 12,
            top: 0,
            bottom: 0,
        }))
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                let ctx = ui.ctx().clone();
                let r = ui.button("◀");
                register(&ctx, "print:prevPage", r.rect);
                if r.clicked() {
                    cmd(app, &ctx, "printui.page", json!({"delta": -1}));
                }
                ui.label(
                    egui::RichText::new(crate::i18n::tr_format!(
                        "Page {page} of {pages}",
                        page = (app.print.page + 1).min(n.max(1)),
                        pages = n.max(1)
                    ))
                    .color(t.text),
                );
                let r = ui.button("▶");
                register(&ctx, "print:nextPage", r.rect);
                if r.clicked() {
                    cmd(app, &ctx, "printui.page", json!({"delta": 1}));
                }
                ui.add_space(16.0);
                ui.label(egui::RichText::new(crate::i18n::tr_format!("{photos} photo(s) selected for print", photos = photos)).color(t.text_dim));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let s = app.print.settings.page.size;
                    ui.label(egui::RichText::new(size_text(s, app.print.units)).color(t.text_dim));
                });
            });
        });
}

fn center(ui: &mut egui::Ui, app: &mut LccApp) {
    let t = Tokens::get(ui.ctx());
    let ctx = ui.ctx().clone();
    ensure_loaded(app);
    if std::mem::take(&mut app.print.store.unshown)
        && let Some(problem) = app.print.store.problem.clone()
    {
        app.toast_error(&ctx, problem);
    }
    if !ctx.input(|i| i.pointer.any_down()) {
        persist_reported(app, Some(&ctx));
    }
    let mut area = ui.available_rect_before_wrap();
    if crate::module::edge_visible(app, Edge::Bottom) {
        let film = Rect::from_min_max(pos2(area.left(), area.bottom() - app.ui.film_height()), area.max);
        area.max.y = film.top();
        crate::panels::detail::filmstrip(app, ui, film);
    }
    ui.allocate_rect(area, Sense::hover());
    register(&ctx, "view:module:print", area);
    let p = ui.painter().clone();
    // both columns, when both are shown, have one maximum width
    let pair = (crate::module::edge_visible(app, Edge::Left) && crate::module::edge_visible(app, Edge::Right)).then(|| area.width());
    if crate::module::edge_visible(app, Edge::Left) {
        let (left, max) = crate::panels::side_rect(&mut area, true, app.ui.left_width, crate::state::LEFT_WIDTH, pair);
        p.rect_filled(left, 0.0, t.chrome);
        p.line_segment([left.right_top(), left.right_bottom()], Stroke::new(1.0, t.divider));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(left));
        template_browser(&mut child, app);
        if let Some(d) = crate::panels::side_handle(ui, left, true, "print:left", crate::state::LEFT_WIDTH, max, pair.is_some()) {
            app.ui.set_side_width(true, d);
        }
    }
    if crate::module::edge_visible(app, Edge::Right) {
        let (right, max) = crate::panels::side_rect(&mut area, false, app.ui.right_width, crate::state::RIGHT_WIDTH, pair);
        p.rect_filled(right, 0.0, t.chrome);
        p.line_segment([right.left_top(), right.left_bottom()], Stroke::new(1.0, t.divider));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(right));
        settings_panels(&mut child, app);
        if let Some(d) = crate::panels::side_handle(ui, right, false, "print:right", crate::state::RIGHT_WIDTH, max, pair.is_some()) {
            app.ui.set_side_width(false, d);
        }
    }
    app.canvas_rect = Some(area);
    canvas(ui, app, area);
}

const TEMPLATE_CMDS: crate::template_browser::Cmds = crate::template_browser::Cmds {
    apply: "printui.template",
    delete: "printui.deleteTemplate",
    move_to: "printui.moveTemplate",
    create_folder: "printui.createTemplateFolder",
    rename_folder: "printui.renameTemplateFolder",
    delete_folder: "printui.deleteTemplateFolder",
};

fn template_browser(ui: &mut egui::Ui, app: &mut LccApp) {
    let ctx = ui.ctx().clone();
    crate::panels::classic::stack(
        app,
        ui,
        crate::module::PRINT_LEFT,
        "print-templates",
        |_, _| true,
        |app, ui, p| match p {
            PanelId::PrintTemplates => {
                let current = app.print.template.clone();
                let mut rows: Vec<crate::template_browser::Row> = builtin_templates()
                    .into_iter()
                    .map(|t| crate::template_browser::Row { shown: crate::i18n::tr(&t.0).to_string(), name: t.0, builtin: true, folder: None })
                    .collect();
                rows.extend(app.print.user_templates.iter().map(|t| crate::template_browser::Row {
                    name: t.name.clone(),
                    shown: t.name.clone(),
                    builtin: false,
                    folder: t.folder.clone(),
                }));
                let ids =
                    crate::template_browser::Ids { template: "print:template:", folder: "print:templateFolder:", salt: "print-template-folder" };
                let actions = crate::template_browser::show(ui, &ids, &rows, &app.print.template_folders, current.as_deref());
                crate::template_browser::dispatch(app, &ctx, actions, &TEMPLATE_CMDS);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let id = egui::Id::new("print-new-template");
                    let mut name: String = ui.data_mut(|d| d.get_temp(id)).unwrap_or_default();
                    let r = crate::text_field::TextField::singleline("print:templateName", &mut name)
                        .hint(crate::i18n::tr("Template name"))
                        .width(120.0)
                        .show(ui);
                    app.text_focus |= r.response.has_focus();
                    ui.data_mut(|d| d.insert_temp(id, name.clone()));
                    let b = ui.button("+");
                    register(&ctx, "print:saveTemplate", b.rect);
                    if b.clicked() && !name.trim().is_empty() {
                        // only the applied template is saved over; any other name that is taken is refused
                        let at = |n: &str| user_template_at(&app.print.user_templates, n.trim());
                        let replace = at(&name).is_some() && app.print.template.as_deref().and_then(at) == at(&name);
                        let saved = app.run("printui.saveTemplate", json!({"name": name, "replace": replace}));
                        // a refused name stays in the box to be changed
                        if saved.is_ok() {
                            ui.data_mut(|d| d.insert_temp(id, String::new()));
                        }
                        app.report(&ctx, saved);
                    }
                });
            }
            PanelId::PrintSaved => {
                let open = app.print.creation;
                for c in lcc_engine::creations::creations_of(&app.session, Some(lcc_layout::CreationKind::Print)) {
                    let r = ui.pick_label(open == Some(c.id.0), format!("{} ({})", c.name, c.photos.len()));
                    register(&ctx, format!("print:creation:{}", c.id.0), r.rect);
                    if r.clicked() {
                        cmd(app, &ctx, "creation.open", json!({"id": c.id.0}));
                    }
                }
                ui.horizontal(|ui| {
                    let id = egui::Id::new("print-new-creation");
                    let mut name: String = ui.data_mut(|d| d.get_temp(id)).unwrap_or_default();
                    let r =
                        crate::text_field::TextField::singleline("print:savedName", &mut name).hint(crate::i18n::tr("Name")).width(120.0).show(ui);
                    app.text_focus |= r.response.has_focus();
                    ui.data_mut(|d| d.insert_temp(id, name.clone()));
                    let b = ui.button(crate::i18n::tr("Create Saved Print"));
                    register(&ctx, "print:saveCreation", b.rect);
                    if b.clicked() && !name.trim().is_empty() {
                        cmd(app, &ctx, "printui.saveCreation", json!({"name": name}));
                        ui.data_mut(|d| d.insert_temp(id, String::new()));
                    }
                });
            }
            PanelId::PrintGuides => {
                let g = &mut app.print;
                for (k, label, v) in guide_flags(g) {
                    let r = ui.checkbox(v, crate::i18n::tr(label));
                    register(&ctx, format!("print:guide:{k}"), r.rect);
                }
                ui.horizontal(|ui| {
                    ui.label(crate::i18n::tr("Units"));
                    for u in [Unit::Inches, Unit::Centimeters, Unit::Millimeters] {
                        let r = ui.pick_label(g.units == u, u.label());
                        register(&ctx, format!("print:units:{}", u.label()), r.rect);
                        if r.clicked() {
                            g.units = u;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(crate::i18n::tr("Snap"));
                    for (s, label) in [(Snap::Off, "Off"), (Snap::Cells, "Cells"), (Snap::Grid, "Grid")] {
                        let r = ui.pick_label(g.snap == s, crate::i18n::tr(label));
                        register(&ctx, format!("print:snap:{label}"), r.rect);
                        if r.clicked() {
                            g.snap = s;
                        }
                    }
                });
                if g.snap == Snap::Grid {
                    ui.horizontal(|ui| {
                        ui.label(crate::i18n::tr("Grid Size"));
                        if let Some(v) = len_field_in(ui, "print:gridSize", g.grid_size, g.units, (MIN_GRID_PT, MAX_GRID_PT)) {
                            g.grid_size = v;
                        }
                        ui.label(g.units.label());
                    });
                }
            }
            _ => {}
        },
    );
}

/// The layout styles the Layout Style panel offers, each as choosing it starts it on `page`.
fn default_layouts(page: &lcc_layout::Page) -> [LayoutStyle; 3] {
    let c = page.content();
    let cell = lcc_layout::Cell::photo(lcc_layout::Rect::new(c.x, c.y, c.w / 2.0, c.h / 2.0));
    [
        LayoutStyle::SingleImage { grid: lcc_layout::grid::Grid::new(1, 1) },
        LayoutStyle::PicturePackage(lcc_print::PackageSpec { cells: vec![lcc_layout::Size::inches(5.0, 7.0)], gap: 9.0 }),
        LayoutStyle::CustomPackage { pages: vec![lcc_layout::PageLayout { cells: vec![cell], guides: Vec::new() }] },
    ]
}

/// A settings slider. A value from a command, a template or an import that is outside the slider's
/// range is kept until the slider is moved.
fn slider<'a, N: egui::emath::Numeric>(value: &'a mut N, range: std::ops::RangeInclusive<N>) -> egui::Slider<'a> {
    egui::Slider::new(value, range).clamping(egui::SliderClamping::Edits)
}

fn settings_panels(ui: &mut egui::Ui, app: &mut LccApp) {
    let ctx = ui.ctx().clone();
    let before = app.print.settings.clone();
    let unit = app.print.units;
    let mut selected = app.print.selected;
    let mut new_cell = app.print.new_cell;
    let shown = shown_page(app);
    // (Layout or Cells: the one that doesn't apply to the layout style isn't drawn)
    crate::panels::classic::stack(app, ui, crate::module::PRINT_RIGHT, "print-settings", crate::module::panel_applies, |app, ui, p| match p {
        PanelId::PrintStyle => {
            let s = &mut app.print.settings;
            for (i, layout) in default_layouts(&s.page).into_iter().enumerate() {
                let on = std::mem::discriminant(&layout) == std::mem::discriminant(&s.layout);
                let r = ui.radio(on, crate::i18n::tr(layout.label()));
                register(&ctx, format!("print:style:{i}"), r.rect);
                if r.clicked() && !on {
                    s.layout = layout;
                }
            }
        }
        PanelId::PrintImage => {
            let s = &mut app.print.settings;
            let im = &mut s.image;
            ui.checkbox(&mut im.zoom_to_fill, crate::i18n::tr("Zoom to Fill"));
            ui.checkbox(&mut im.rotate_to_fit, crate::i18n::tr("Rotate to Fit"));
            ui.checkbox(&mut im.repeat_one, crate::i18n::tr("Repeat One Photo per Page"));
            let mut stroke = im.stroke.is_some();
            if ui.checkbox(&mut stroke, crate::i18n::tr("Stroke Border")).changed() {
                im.stroke = stroke.then_some(lcc_layout::Stroke { width: 1.0, color: lcc_layout::BLACK });
            }
            if let Some(st) = &mut im.stroke {
                ui.add(slider(&mut st.width, 0.25..=20.0).text(crate::i18n::tr("Width (pt)")));
            }
        }
        PanelId::PrintLayout => {
            let s = &mut app.print.settings;
            if let LayoutStyle::SingleImage { grid } = &mut s.layout {
                {
                    ui.add(slider(&mut grid.rows, 1..=15).text(crate::i18n::tr("Rows")));
                    ui.add(slider(&mut grid.cols, 1..=15).text(crate::i18n::tr("Columns")));
                    ui.add(slider(&mut grid.gutter_y, 0.0..=72.0).text(crate::i18n::tr("Vertical Gutter (pt)")));
                    ui.add(slider(&mut grid.gutter_x, 0.0..=72.0).text(crate::i18n::tr("Horizontal Gutter (pt)")));
                    ui.checkbox(&mut grid.keep_square, crate::i18n::tr("Keep Square"));
                }
            }
        }
        PanelId::PrintCells => {
            let s = &mut app.print.settings;
            match &mut s.layout {
                LayoutStyle::SingleImage { .. } => {}
                LayoutStyle::PicturePackage(spec) => {
                    ui.horizontal_wrapped(|ui| {
                        for (w, h) in [(2.0, 2.5), (2.5, 3.5), (3.0, 7.0), (4.0, 6.0), (5.0, 7.0), (8.0, 10.0)] {
                            let r = ui.button(format!("{w}×{h}"));
                            register(&ctx, format!("print:addCell:{w}x{h}"), r.rect);
                            if r.clicked() && spec.cells.len() < MAX_CELLS {
                                spec.cells.push(lcc_layout::Size::inches(w, h));
                            }
                        }
                    });
                    let mut remove = None;
                    for (i, c) in spec.cells.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            if let Some(v) = len_field(ui, &format!("print:cellW:{i}"), c.w, unit) {
                                c.w = v;
                            }
                            ui.label("×");
                            if let Some(v) = len_field(ui, &format!("print:cellH:{i}"), c.h, unit) {
                                c.h = v;
                            }
                            ui.label(unit.label());
                            let r = ui.small_button("✕").on_hover_text(crate::i18n::tr("Remove Cell"));
                            register(&ctx, format!("print:removeCell:{i}"), r.rect);
                            if r.clicked() {
                                remove = Some(i);
                            }
                        });
                    }
                    if let Some(i) = remove.filter(|i| *i < spec.cells.len()) {
                        spec.cells.remove(i);
                    }
                    if new_cell_row(ui, &ctx, &mut new_cell, unit) && spec.cells.len() < MAX_CELLS {
                        spec.cells.push(lcc_layout::Size::new(new_cell.0, new_cell.1));
                    }
                    if ui.button(crate::i18n::tr("Clear Layout")).clicked() {
                        spec.cells.clear();
                    }
                    ui.add(slider(&mut spec.gap, 0.0..=36.0).text(crate::i18n::tr("Gap (pt)")));
                }
                LayoutStyle::CustomPackage { pages } => {
                    let at = package_page(pages.len(), shown);
                    ui.label(crate::i18n::tr("Drag cells on the page to move them."));
                    ui.label(crate::i18n::tr("Click a cell, then drag its corner to resize it."));
                    ui.horizontal_wrapped(|ui| {
                        for (w, h) in [(2.5, 3.5), (4.0, 6.0), (5.0, 7.0), (8.0, 10.0)] {
                            if ui.button(format!("{w}×{h}")).clicked()
                                && let Some(pg) = pages.get_mut(at)
                                && pg.cells.len() < MAX_CELLS
                            {
                                let c = s.page.content();
                                let sz = lcc_layout::Size::inches(w, h);
                                pg.cells.push(lcc_layout::Cell::photo(lcc_layout::Rect::new(c.x, c.y, sz.w.min(c.w), sz.h.min(c.h))));
                            }
                        }
                    });
                    if new_cell_row(ui, &ctx, &mut new_cell, unit)
                        && let Some(pg) = pages.get_mut(at)
                        && pg.cells.len() < MAX_CELLS
                    {
                        let c = s.page.content();
                        pg.cells.push(lcc_layout::Cell::photo(lcc_layout::Rect::new(c.x, c.y, new_cell.0.min(c.w), new_cell.1.min(c.h))));
                        selected = Some(pg.cells.len() - 1);
                    }
                    let size = s.page.size;
                    if let Some(pg) = pages.get_mut(at)
                        && let Some(i) = selected.filter(|i| *i < pg.cells.len())
                    {
                        ui.label(crate::i18n::tr_format!("Selected cell {n}", n = i + 1));
                        let mut remove = false;
                        if let Some(c) = pg.cells.get_mut(i) {
                            let r = &mut c.rect;
                            egui::Grid::new("print-selected-cell").num_columns(4).show(ui, |ui| {
                                ui.label(crate::i18n::tr("W"));
                                if let Some(v) = len_field(ui, "print:selW", r.w, unit) {
                                    r.w = v.min(size.w);
                                }
                                ui.label(crate::i18n::tr("H"));
                                if let Some(v) = len_field(ui, "print:selH", r.h, unit) {
                                    r.h = v.min(size.h);
                                }
                                ui.end_row();

                                ui.label(crate::i18n::tr("X"));
                                if let Some(v) = pos_field(ui, "print:selX", r.x, unit) {
                                    r.x = v.clamp(0.0, (size.w - r.w).max(0.0));
                                }
                                ui.label(crate::i18n::tr("Y"));
                                if let Some(v) = pos_field(ui, "print:selY", r.y, unit) {
                                    r.y = v.clamp(0.0, (size.h - r.h).max(0.0));
                                }
                                ui.end_row();
                            });
                            let b = ui.button(crate::i18n::tr("Remove Cell"));
                            register(&ctx, "print:removeSelected", b.rect);
                            remove = b.clicked();
                        }
                        if remove {
                            pg.cells.remove(i);
                            selected = None;
                        }
                    }
                    let b = ui.button(crate::i18n::tr("Clear Layout"));
                    register(&ctx, "print:clearLayout", b.rect);
                    if b.clicked()
                        && let Some(pg) = pages.get_mut(at)
                    {
                        pg.cells.clear();
                        selected = None;
                    }
                }
            }
        }
        PanelId::PrintMargins => {
            let s = &mut app.print.settings;
            let m = &mut s.page.margins;
            for (label, v) in [("Left", &mut m.left), ("Right", &mut m.right), ("Top", &mut m.top), ("Bottom", &mut m.bottom)] {
                ui.add(slider(v, 0.0..=216.0).text(crate::i18n::tr(label)));
            }
        }
        PanelId::PrintPage => {
            let s = &mut app.print.settings;
            let o = &mut s.options;
            let mut bg = Color32::from_rgba_unmultiplied(o.background[0], o.background[1], o.background[2], 255);
            ui.horizontal(|ui| {
                ui.label(crate::i18n::tr("Page Background Color"));
                let r = crate::color_readout::on_picker(ui.color_edit_button_srgba(&mut bg), [bg.r(), bg.g(), bg.b()]);
                crate::access::label(&r, "Page Background Color");
                if r.changed() {
                    o.background = [bg.r(), bg.g(), bg.b(), 255];
                }
            });
            let mut plate = o.identity_plate.is_some();
            let r = ui.checkbox(&mut plate, crate::i18n::tr("Identity Plate"));
            register(&ctx, "print:identityPlate", r.rect);
            if r.changed() {
                o.identity_plate = plate.then(|| lcc_print::job::IdentityPlate { text: lcc_brand::DISPLAY_NAME.to_string(), ..Default::default() });
            }
            if let Some(pl) = &mut o.identity_plate {
                let r =
                    crate::text_field::TextField::singleline("print:identityText", &mut pl.text).label(crate::i18n::tr("Identity Plate")).show(ui);
                app.text_focus |= r.response.has_focus();
                ui.add(slider(&mut pl.opacity, 0.0..=1.0).text(crate::i18n::tr("Opacity")));
                ui.add(slider(&mut pl.size, 6.0..=96.0).text(crate::i18n::tr("Size")));
                ui.checkbox(&mut pl.every_image, crate::i18n::tr("Render on every image"));
            }
            let r = ui.checkbox(&mut o.page_numbers, crate::i18n::tr("Page Numbers"));
            register(&ctx, "print:pageNumbers", r.rect);
            ui.checkbox(&mut o.page_info, crate::i18n::tr("Page Info"));
            if page_has_crop_marks(&s.layout) {
                let r = ui.checkbox(&mut o.crop_marks, crate::i18n::tr("Crop Marks"));
                register(&ctx, "print:cropMarks", r.rect);
            } else {
                // a package's photos are cut apart along its Cut Guides
                ui.horizontal(|ui| {
                    use lcc_print::CutGuides;
                    ui.label(crate::i18n::tr("Cut Guides"));
                    for (v, label) in [(CutGuides::Off, "Off"), (CutGuides::Lines, "Lines"), (CutGuides::CropMarks, "Crop Marks")] {
                        let r = ui.pick_label(o.cut_guides == v, crate::i18n::tr(label));
                        register(&ctx, format!("print:cutGuides:{label}"), r.rect);
                        if r.clicked() {
                            o.cut_guides = v;
                        }
                    }
                });
            }
            let mut info = o.photo_info.is_some();
            let r = ui.checkbox(&mut info, crate::i18n::tr("Photo Info"));
            register(&ctx, "print:photoInfo", r.rect);
            if r.changed() {
                o.photo_info = info.then(|| "{Filename}".to_string());
            }
            if let Some(tpl) = &mut o.photo_info {
                egui::ComboBox::from_id_salt("print-photo-info").selected_text(tpl.as_str()).show_ui(ui, |ui| {
                    for tok in ["{Filename}", "{Title}", "{Caption}", "{Date}", "{Exposure}", "{Camera}", "{Filename} · {Exposure}"] {
                        ui.pick_value(tpl, tok.to_string(), tok);
                    }
                });
            }
            ui.add(slider(&mut o.font_size, 4.0..=24.0).text(crate::i18n::tr("Font Size")));
            crate::widgets::text_codes_checkbox(ui, "printTextCodes", &mut s.text_codes);
        }
        PanelId::PrintJob => {
            let s = &mut app.print.settings;
            ui.horizontal(|ui| {
                ui.label(crate::i18n::tr("Print to:"));
                for (d, label) in [(Destination::Printer, "Printer"), (Destination::Pdf, "PDF File"), (Destination::Jpeg, "JPEG File")] {
                    let r = ui.pick_label(s.destination == d, crate::i18n::tr(label));
                    register(&ctx, format!("print:dest:{label}"), r.rect);
                    if r.clicked() {
                        s.destination = d;
                    }
                }
            });
            ui.checkbox(&mut s.job.draft, crate::i18n::tr("Draft Mode Printing"));
            ui.add(slider(&mut s.job.dpi, 72.0..=720.0).step_by(1.0).text(crate::i18n::tr("Print Resolution (ppi)")));
            ui.horizontal(|ui| {
                use lcc_print::PrintSharpening;
                let mut on = s.job.sharpening != PrintSharpening::Off;
                let r = ui.checkbox(&mut on, crate::i18n::tr("Print Sharpening"));
                register(&ctx, "print:sharpening", r.rect);
                if r.changed() {
                    s.job.sharpening = if on { PrintSharpening::Standard } else { PrintSharpening::Off };
                }
                if on {
                    let levels = [(PrintSharpening::Low, "Low"), (PrintSharpening::Standard, "Standard"), (PrintSharpening::High, "High")];
                    let cur = levels.iter().find(|l| l.0 == s.job.sharpening).map_or("Standard", |l| l.1);
                    egui::ComboBox::from_id_salt("print-sharpen-amount").selected_text(crate::i18n::tr(cur)).show_ui(ui, |ui| {
                        for (v, label) in levels {
                            ui.pick_value(&mut s.job.sharpening, v, crate::i18n::tr(label));
                        }
                    });
                }
            });
            if s.job.sharpening != lcc_print::PrintSharpening::Off {
                ui.horizontal(|ui| {
                    use lcc_print::PrintMedia;
                    ui.label(crate::i18n::tr("Media Type"));
                    for (v, label) in [(PrintMedia::Glossy, "Glossy"), (PrintMedia::Matte, "Matte")] {
                        let r = ui.pick_label(s.job.media == v, crate::i18n::tr(label));
                        if r.clicked() {
                            s.job.media = v;
                        }
                    }
                });
            }
            color_management(ui, app, &ctx);
            let s = &mut app.print.settings;
            if s.destination == Destination::Jpeg {
                ui.add(slider(&mut s.job.jpeg_quality, 10..=100).text(crate::i18n::tr("JPEG Quality")));
            }
            if s.destination == Destination::Printer {
                ui.add(slider(&mut s.job.copies, 1..=lcc_print::job::MAX_COPIES).logarithmic(true).text(crate::i18n::tr("Copies")));
                ui.horizontal(|ui| {
                    let r = crate::text_field::TextField::singleline("print:printerUri", &mut app.print.printer_uri)
                        .hint("ipp://host/printers/name")
                        .label(crate::i18n::tr("Printer address"))
                        .width(190.0)
                        .show(ui);
                    app.text_focus |= r.response.has_focus();
                    if r.response.changed() {
                        // the paper sizes on show are the other address's
                        forget_printer(&mut app.print);
                    }
                    let b = ui.button(crate::i18n::tr("Find"));
                    register(&ctx, "print:findPrinters", b.rect);
                    if b.clicked() {
                        cmd(app, &ctx, "printui.printers", json!({}));
                    }
                });
                let printers = app.print.printers.clone();
                for pr in printers {
                    if ui.pick_label(app.print.printer_uri == pr.uri, format!("{} {}", pr.name, pr.info)).clicked() {
                        app.print.printer_uri = pr.uri.clone();

                        cmd(app, &ctx, "printui.media", json!({"uri": pr.uri}));
                    }
                }
                printer_trust(ui, app, &ctx);
                printer_options(ui, app, &ctx);
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let busy = app.print.busy;
                let label = if app.print.settings.destination == Destination::Printer { "Print…" } else { "Print to File…" };
                let r = ui.add_enabled(!busy, egui::Button::new(crate::i18n::tr(label)));
                register(&ctx, "print:print", r.rect);
                if r.clicked() {
                    cmd(app, &ctx, "printui.print", json!({}));
                }
                let r = ui.add_enabled(!busy, egui::Button::new(crate::i18n::tr("Print One")));
                register(&ctx, "print:printOne", r.rect);
                if r.clicked() {
                    cmd(app, &ctx, "printui.printOne", json!({}));
                }
            });
        }
        _ => {}
    });
    app.print.selected = selected;
    app.print.new_cell = new_cell;

    if app.print.settings != before && app.print.settings.validate().is_err() {
        app.print.settings = before;
    }
}

fn printer_trust(ui: &mut egui::Ui, app: &mut LccApp, ctx: &egui::Context) {
    let t = Tokens::get(ctx);
    if let Some((printer, fp)) = app.print.untrusted.clone() {
        ui.label(
            egui::RichText::new(format!(
                "{printer}: {}",
                crate::i18n::tr("this printer's certificate isn't trusted. Compare its fingerprint with the printer's status page:")
            ))
            .color(t.text_dim)
            .size(11.0),
        );
        ui.label(egui::RichText::new(&fp).monospace().size(10.0).color(t.text));
        let r = ui.button(crate::i18n::tr("Trust Certificate"));
        register(ctx, "print:trustCertificate", r.rect);
        if r.clicked() {
            cmd(app, ctx, "printui.trustCertificate", json!({}));
            cmd(app, ctx, "printui.media", json!({}));
        }
    }
    if app.print.printer_uri.trim_start().starts_with("ipps://") || app.print.trust_on_first_use {
        let mut on = app.print.trust_on_first_use;
        let r = ui.checkbox(&mut on, crate::i18n::tr("Trust a printer's certificate the first time"));
        register(ctx, "print:trustOnFirstUse", r.rect);
        if r.changed() {
            cmd(app, ctx, "printui.trustOnFirstUse", json!({"on": on}));
        }
    }
}

fn printer_options(ui: &mut egui::Ui, app: &mut LccApp, ctx: &egui::Context) {
    let o = app.print.options.clone();
    let d = app.print.settings.job.driver.clone();
    let pretty = |k: &str| -> String {
        let s = k.replace(['-', '_'], " ");
        let mut c = s.chars();
        c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
    };
    let default_label = |def: Option<String>| match def {
        Some(v) => format!("{} ({v})", crate::i18n::tr("Printer default")),
        None => crate::i18n::tr("Printer default").to_string(),
    };
    let mut choose = |ui: &mut egui::Ui, key: &str, label: &str, list: &[String], def: Option<&String>, cur: Option<&String>| {
        if list.is_empty() {
            return;
        }
        ui.horizontal(|ui| {
            ui.label(crate::i18n::tr(label));
            let shown = cur.map(|c| pretty(c)).unwrap_or_else(|| default_label(def.map(|v| pretty(v))));
            let r = egui::ComboBox::from_id_salt(("print-driver", key)).selected_text(shown).show_ui(ui, |ui| {
                if ui.pick_label(cur.is_none(), default_label(def.map(|v| pretty(v)))).clicked() {
                    cmd(app, ctx, "printui.driver", json!({key: null}));
                }
                for v in list {
                    if ui.pick_label(cur == Some(v), pretty(v)).clicked() {
                        cmd(app, ctx, "printui.driver", json!({key: v}));
                    }
                }
            });
            crate::access::label(&r.response, label);
            register(ctx, format!("print:driver:{key}"), r.response.rect);
        });
    };
    choose(ui, "mediaType", "Paper Type", &o.media_types, o.media_type_default.as_ref(), d.media_type.as_ref());
    choose(ui, "mediaSource", "Paper Tray", &o.media_sources, o.media_source_default.as_ref(), d.media_source.as_ref());
    choose(ui, "sides", "Two-Sided", &o.sides, o.sides_default.as_ref(), d.sides.as_ref());
    if !o.qualities.is_empty() {
        ui.horizontal(|ui| {
            ui.label(crate::i18n::tr("Print Quality"));
            let name = |q: i32| crate::i18n::tr(lcc_print::ipp::quality_label(q)).to_string();
            let def = default_label(o.quality_default.map(name));
            let shown = d.print_quality.map(name).unwrap_or_else(|| def.clone());
            let r = egui::ComboBox::from_id_salt(("print-driver", "printQuality")).selected_text(shown).show_ui(ui, |ui| {
                if ui.pick_label(d.print_quality.is_none(), def.clone()).clicked() {
                    cmd(app, ctx, "printui.driver", json!({"printQuality": null}));
                }
                for q in &o.qualities {
                    if ui.pick_label(d.print_quality == Some(*q), name(*q)).clicked() {
                        cmd(app, ctx, "printui.driver", json!({"printQuality": q}));
                    }
                }
            });
            crate::access::label(&r.response, "Print Quality");
            register(ctx, "print:driver:printQuality", r.response.rect);
        });
    }
}

fn color_management(ui: &mut egui::Ui, app: &mut LccApp, ctx: &egui::Context) {
    use lcc_print::PrintIntent;
    if app.print.settings.destination != Destination::Jpeg {
        let r = ui.checkbox(&mut app.print.settings.job.color.bit16, crate::i18n::tr("16 Bit Output"));
        register(ctx, "print:bit16", r.rect);
    }
    ui.label(egui::RichText::new(crate::i18n::tr("Color Management")).strong());
    let managed = app.print.settings.job.color.profile.is_none();
    let current = if managed {
        crate::i18n::tr("Managed by Printer").to_string()
    } else {
        app.print
            .profile_name
            .clone()
            .or_else(|| {
                app.print
                    .settings
                    .job
                    .color
                    .profile
                    .as_deref()
                    .and_then(|p| std::path::Path::new(p).file_name())
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_default()
    };
    let mut choose: Option<Value> = None;
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Profile:"));
        let r = egui::ComboBox::from_id_salt("print-profile").selected_text(current).show_ui(ui, |ui| {
            if ui.pick_label(managed, crate::i18n::tr("Managed by Printer")).clicked() {
                choose = Some(json!({"path": null}));
            }
            if let Some((path, name)) = app.ui.proof_profile.clone()
                && ui.pick_label(app.print.settings.job.color.profile.as_deref() == Some(path.as_str()), name).clicked()
            {
                choose = Some(json!({"path": path}));
            }
            if ui.pick_label(false, crate::i18n::tr("Other…")).clicked() {
                choose = Some(json!({}));
            }
        });
        register(ctx, "print:profile", r.response.rect);
    });
    if let Some(p) = choose {
        cmd(app, ctx, "printui.profile", p);
    }
    let c = &mut app.print.settings.job.color;
    if c.profile.is_some() {
        ui.horizontal(|ui| {
            ui.label(crate::i18n::tr("Intent:"));
            for (v, label) in [(PrintIntent::Perceptual, "Perceptual"), (PrintIntent::Relative, "Relative")] {
                let r = ui.pick_label(c.intent == v, crate::i18n::tr(label));
                register(ctx, format!("print:intent:{label}"), r.rect);
                if r.clicked() {
                    c.intent = v;
                }
            }
        });
        if c.intent == PrintIntent::Relative {
            let r = ui.checkbox(&mut c.black_point_compensation, crate::i18n::tr("Black Point Compensation"));
            register(ctx, "print:bpc", r.rect);
        }
    }
    let r = ui.checkbox(&mut c.adjust, crate::i18n::tr("Print Adjustment"));
    register(ctx, "print:adjust", r.rect);
    if c.adjust {
        ui.add(slider(&mut c.brightness, -100.0..=100.0).step_by(1.0).text(crate::i18n::tr("Brightness")));
        ui.add(slider(&mut c.contrast, -100.0..=100.0).step_by(1.0).text(crate::i18n::tr("Contrast")));
    }
}

fn page_setup_bar(ui: &mut egui::Ui, app: &mut LccApp, r: Rect) {
    let ctx = ui.ctx().clone();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::left_to_right(egui::Align::Center)));
    let s = app.print.settings.page.size;
    let landscape = s.w > s.h;
    let units = app.print.units;
    let cur = paper_text(s, units);
    child.label(crate::i18n::tr("Page Setup:"));
    let resp = egui::ComboBox::from_id_salt("print-paper").selected_text(cur).width(200.0).show_ui(&mut child, |ui| {
        for p in PAPERS {
            if ui.pick_label(false, crate::i18n::tr(p.label)).clicked() {
                cmd(app, &ctx, "printui.pageSetup", json!({"paper": p.key, "landscape": landscape}));
            }
        }
        if !app.print.media.is_empty() {
            ui.separator();
            ui.label(egui::RichText::new(crate::i18n::tr("Printer paper")).small().weak());
            for m in app.print.media.clone() {
                let label = format!("{}  ({})", m.name, size_text(m.size, units));
                if ui.pick_label(false, label).clicked() {
                    cmd(app, &ctx, "printui.pageSetup", json!({"media": m.name, "landscape": landscape}));
                }
            }
        }
    });
    register(&ctx, "print:paper", resp.response.rect);

    if std::mem::take(&mut app.print.open_paper) {
        egui::Popup::open_id(&ctx, resp.response.id.with("popup"));
        ctx.request_repaint();
    }
    for (label, land) in [("Portrait", false), ("Landscape", true)] {
        let r = child.pick_label(landscape == land, crate::i18n::tr(label));
        register(&ctx, format!("print:{}", label.to_lowercase()), r.rect);
        if r.clicked() && landscape != land {
            cmd(app, &ctx, "printui.pageSetup", json!({"landscape": land}));
        }
    }
}

fn canvas(ui: &mut egui::Ui, app: &mut LccApp, area: Rect) {
    let t = Tokens::get(ui.ctx());
    let p = ui.painter_at(area);
    p.rect_filled(area, 0.0, t.canvas);
    let bar = Rect::from_min_size(area.min + vec2(12.0, 6.0), vec2(area.width() - 24.0, 28.0));
    page_setup_bar(ui, app, bar);
    let (doc, shown, n) = match page_document(app, app.print.page) {
        Ok(d) => d,
        Err(e) => {
            p.text(area.center(), Align2::CENTER_CENTER, e, t.font(14.0), t.caution);
            return;
        }
    };
    app.print.page = shown;
    let (output, doc) = as_output(&app.print.settings, doc, &mut |id| {
        id.parse::<u64>().ok().and_then(|n| app.renderer.thumb(PhotoId(n))).map(|t| (t.size[0], t.size[1]))
    });
    let Some(layout) = doc.pages.first() else { return };
    let page = &doc.page;
    let rulers = app.print.rulers;
    let warning = app.print.settings.captions_crowded(layout, page.size).then(|| {
        let text = crate::i18n::tr("Photo Info has no room under some photos on this page").to_string();
        p.layout(text, t.font(12.0), t.caution, area.width() - 24.0)
    });
    // the warning has its own lines under the page number
    let below = 24.0 + warning.as_ref().map_or(0.0, |g| g.size().y + 4.0);
    let inner = Rect::from_min_max(
        pos2(area.left() + 24.0 + if rulers { RULER } else { 0.0 }, bar.bottom() + 12.0 + if rulers { RULER } else { 0.0 }),
        area.max - vec2(24.0, below),
    );
    if inner.width() < 20.0 || inner.height() < 20.0 {
        return;
    }
    // the crop marks a PDF adds around the page are kept in view
    let reach = crop_mark_reach(&output);
    let k = (inner.width() / (page.size.w + 2.0 * reach)).min(inner.height() / (page.size.h + 2.0 * reach));
    let sheet = Rect::from_center_size(inner.center(), vec2(page.size.w * k, page.size.h * k));
    let to = |x: f32, y: f32| pos2(sheet.left() + x * k, sheet.top() + y * k);
    let rect = |r: &lcc_layout::Rect| Rect::from_min_size(to(r.x, r.y), vec2(r.w * k, r.h * k));
    register(ui.ctx(), "print:page", sheet);

    p.rect_filled(sheet.translate(vec2(3.0, 4.0)), 0.0, Color32::from_black_alpha(90));
    let bg = page.background;
    p.rect_filled(sheet, 0.0, Color32::from_rgb(bg[0], bg[1], bg[2]));
    let guide = Color32::from_rgb(70, 140, 220);
    if app.print.show && app.print.margins {
        let c = rect(&page.content());
        p.rect_stroke(c, 0.0, Stroke::new(1.0, guide.gamma_multiply(0.8)), StrokeKind::Inside);
    }
    // (a photo's number in the job is known only to the job: looked up when a text cell asks for it)
    let numbers: Option<std::collections::HashMap<u64, usize>> = layout
        .cells
        .iter()
        .any(|c| matches!(&c.kind, CellKind::Text(t) if lcc_layout::tokens::uses_token(&t.text, "seq")))
        .then(|| lcc_engine::creations::first_appearance(job_photos(app, false).iter().map(|id| id.0)));
    let infos = lcc_layout::tokens::page_infos(
        layout,
        &|id| {
            let mut info = info_of(app, id, doc.text_codes);
            if let Some(numbers) = &numbers {
                info.seq = id.parse::<u64>().ok().and_then(|n| numbers.get(&n).copied()).unwrap_or(0);
            }
            info
        },
        app.print.page + 1,
        n,
    );
    let dimensions = app.print.show && app.print.dimensions;
    let units = app.print.units;
    let show_cells = app.print.show && app.print.cells;
    let pi = app.print.page;
    for cell in &layout.cells {
        let r = rect(&cell.rect);
        match &cell.kind {
            CellKind::Photo(ph) => {
                let Some(id) = ph.photo.as_deref().and_then(|s| s.parse::<u64>().ok()).map(PhotoId) else {
                    p.rect_filled(r, 0.0, Color32::from_gray(205));
                    continue;
                };
                crate::panels::grid::request_thumb(app, id, 512, 6);
                draw_photo(&p, app, id, r, ph, k);
                if show_cells {
                    p.rect_stroke(r, 0.0, Stroke::new(1.0, Color32::from_gray(150)), StrokeKind::Inside);
                }
                if dimensions {
                    let txt = format!("{} × {}", fmt_num(cell.rect.w, units), fmt_len(cell.rect.h, units));
                    let g = p.layout_no_wrap(txt, t.font(10.0), Color32::WHITE);
                    let br = Rect::from_min_size(r.min + vec2(3.0, 3.0), g.size() + vec2(6.0, 2.0));
                    p.rect_filled(br, 2.0, Color32::from_black_alpha(160));
                    p.galley(br.min + vec2(3.0, 1.0), g, Color32::WHITE);
                }
            }
            CellKind::Graphic(g) => draw_graphic(&p, r, g, k),
            CellKind::Text(tc) => {
                let s = lcc_layout::tokens::text_of(tc, &infos, pi + 1, n, doc.text_codes);
                let c = tc.style.color;
                let size = (tc.style.size * k).max(1.0);
                if size < 3.0 {
                    p.rect_filled(
                        Rect::from_center_size(r.center(), vec2((s.chars().count() as f32 * size * 0.5).min(r.width()), size)),
                        0.0,
                        Color32::from_gray(150),
                    );
                    continue;
                }
                let (x, halign) = match tc.style.align {
                    Align::Left => (r.left(), egui::Align::LEFT),
                    Align::Center => (r.center().x, egui::Align::Center),
                    Align::Right => (r.right(), egui::Align::RIGHT),
                };
                // wrapped to the cell's width, as the export wraps it
                let mut job = egui::text::LayoutJob::simple(s, t.font(size), rgba(c), r.width());
                job.halign = halign;
                let galley = p.layout_job(job);
                p.with_clip_rect(r.expand(1.0).intersect(area)).galley(pos2(x, r.top()), galley, rgba(c));
            }
        }
    }
    for seg in crop_mark_segments(&output, sheet, k) {
        p.line_segment(seg, Stroke::new(1.0, Color32::from_gray(200).gamma_multiply(0.8)));
    }
    // the snap grid, while cells can be dragged onto it
    if app.print.show && app.print.snap == Snap::Grid && matches!(app.print.settings.layout, LayoutStyle::CustomPackage { .. }) {
        let g = lcc_layout::snap::SnapTargets::grid(page, app.print.grid_size);
        // no denser than one line every 4 pixels
        if app.print.grid_size * k >= 4.0 {
            let c = page.content();
            let col = Stroke::new(1.0, guide.gamma_multiply(0.25));
            for x in &g.xs {
                p.line_segment([to(*x, c.y), to(*x, c.bottom())], col);
            }
            for y in &g.ys {
                p.line_segment([to(c.x, *y), to(c.right(), *y)], col);
            }
        }
    }
    if app.print.show && app.print.bleed && page.bleed > 0.0 {
        p.rect_stroke(rect(&page.bleed_box()), 0.0, Stroke::new(1.0, Color32::from_rgb(220, 60, 60)), StrokeKind::Outside);
    }
    for g in &layout.guides {
        match *g {
            lcc_layout::Guide::Vertical(x) => p.line_segment([to(x, 0.0), to(x, page.size.h)], Stroke::new(1.0, Color32::from_rgb(255, 0, 170))),
            lcc_layout::Guide::Horizontal(y) => p.line_segment([to(0.0, y), to(page.size.w, y)], Stroke::new(1.0, Color32::from_rgb(255, 0, 170))),
        };
    }
    if rulers {
        draw_rulers(&p, &t, sheet, 6.0 + reach * k, k, page.size, app.print.units);
    }
    if matches!(app.print.settings.layout, LayoutStyle::CustomPackage { .. }) {
        custom_drag(ui, app, sheet, k, shown);
    }

    p.text(
        pos2(sheet.center().x, sheet.bottom() + 12.0 + reach * k),
        Align2::CENTER_CENTER,
        crate::i18n::tr_format!("Page {page} of {pages}", page = pi + 1, pages = n),
        t.font(11.0),
        t.text_dim,
    );
    if let Some(g) = warning {
        p.galley(pos2(area.center().x - g.size().x / 2.0, sheet.bottom() + 22.0 + reach * k), g, t.caution);
    }
    if app.print.info_overlay {
        let rows = info_rows(&app.print, page.size, pi, n);
        if let Some(r) = crate::overlay::paint(&ui.painter_at(area), &t, area, crate::overlay::Corner::BottomLeft, vec2(0.0, 0.0), &rows) {
            register(ui.ctx(), "print:info", r);
        }
    }
}

fn paper_text(size: lcc_layout::Size, unit: Unit) -> String {
    if let Some(p) = lcc_print::job::paper_for(size) {
        return crate::i18n::tr(p.label).to_string();
    }
    size_text(size, unit)
}

/// A page's width and height in `unit`.
fn size_text(size: lcc_layout::Size, unit: Unit) -> String {
    let per = unit.per_inch() as f32 / 72.0;
    format!("{:.2} × {:.2} {}", size.w * per, size.h * per, unit.label())
}

pub fn info_rows(pu: &PrintUi, size: lcc_layout::Size, page: usize, pages: usize) -> Vec<crate::overlay::Row> {
    use crate::overlay::Row;
    let printer = if pu.printer_uri.trim().is_empty() {
        crate::i18n::tr("Print to PDF").to_string()
    } else {
        pu.printers.iter().find(|p| p.uri == pu.printer_uri).map_or_else(|| pu.printer_uri.clone(), |p| p.name.clone())
    };
    vec![
        Row::text(format!("{}: {}", crate::i18n::tr("Paper"), paper_text(size, pu.units))),
        Row::text(format!("{}: {printer}", crate::i18n::tr("Printer"))),
        Row::text(crate::i18n::tr_format!("Page {page} of {pages}", page = page + 1, pages = pages)),
        Row::text(format!("{:.0} ppi", pu.settings.job.dpi)),
    ]
}

fn rgba(c: lcc_layout::Color) -> Color32 {
    Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3])
}

/// A rectangle or ellipse cell, `k` egui points a page point; its stroke lies inside its edge.
fn draw_graphic(p: &egui::Painter, r: Rect, g: &lcc_layout::GraphicCell, k: f32) {
    // cut guides are hairlines: at least a pixel wide on screen
    let r = r.expand2(vec2((1.0 - r.width()).max(0.0) / 2.0, (1.0 - r.height()).max(0.0) / 2.0));
    let stroke = g.stroke.filter(|s| s.width.is_finite() && s.width > 0.0).map(|s| Stroke::new((s.width * k).max(1.0), rgba(s.color)));
    match g.shape {
        lcc_layout::Shape::Rect => {
            if let Some(f) = g.fill {
                p.rect_filled(r, 0.0, rgba(f));
            }
            if let Some(s) = stroke {
                p.rect_stroke(r, 0.0, s, StrokeKind::Inside);
            }
        }
        lcc_layout::Shape::Ellipse => {
            let radius = r.size() / 2.0;
            if let Some(f) = g.fill {
                p.add(egui::epaint::EllipseShape::filled(r.center(), radius, rgba(f)));
            }
            if let Some(s) = stroke {
                let mid = (radius - vec2(s.width, s.width) / 2.0).max(vec2(0.0, 0.0));
                p.add(egui::epaint::EllipseShape::stroke(r.center(), mid, s));
            }
        }
    }
}

fn draw_photo(p: &egui::Painter, app: &LccApp, id: PhotoId, r: Rect, ph: &lcc_layout::PhotoCell, k: f32) {
    let Some(tex) = app.renderer.thumb(id) else {
        p.rect_filled(r, 0.0, Color32::from_gray(120));
        return;
    };
    let [tw, th] = tex.size;
    let (mut iw, mut ih) = (tw as f32, th as f32);
    let turns = lcc_layout::render::quarter_turns(ph, tw, th, f64::from(r.width()), f64::from(r.height()));
    if turns % 2 == 1 {
        std::mem::swap(&mut iw, &mut ih);
    }
    let cell = lcc_layout::Rect::new(r.left(), r.top(), r.width(), r.height());
    let (s, ox, oy) = lcc_layout::render::photo_placement(cell, iw, ih, ph);
    if !(s.is_finite() && s > 0.0) {
        return;
    }
    let shown = Rect::from_min_size(pos2(ox, oy), vec2(iw * s, ih * s));
    let vis = shown.intersect(r);
    if vis.width() <= 0.0 || vis.height() <= 0.0 {
        return;
    }

    let uv = |q: Pos2| -> Pos2 {
        let (u, v) = ((q.x - shown.left()) / shown.width(), (q.y - shown.top()) / shown.height());
        let (u, v) = lcc_layout::render::turn_uv(turns, u, v);
        pos2(u, v)
    };
    let mut mesh = egui::Mesh::with_texture(tex.id());
    for q in [vis.left_top(), vis.right_top(), vis.right_bottom(), vis.left_bottom()] {
        mesh.vertices.push(egui::epaint::Vertex { pos: q, uv: uv(q), color: Color32::WHITE });
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(egui::Shape::mesh(mesh));
    if let Some(st) = ph.stroke.filter(|s| s.width.is_finite() && s.width > 0.0) {
        p.rect_stroke(vis, 0.0, Stroke::new((st.width * k).max(1.0), rgba(st.color)), StrokeKind::Inside);
    }
}

/// The page and settings as they come out: a printer is sent a page the size of the paper, with any crop marks on
/// it at each picture's corners ([`PrintSettings::for_paper`]), so none are drawn around the sheet.
fn as_output(settings: &PrintSettings, doc: Document, size_of: &mut dyn FnMut(&str) -> Option<(usize, usize)>) -> (PrintSettings, Document) {
    if settings.destination != Destination::Printer {
        return (settings.clone(), doc);
    }
    let (settings, doc, _) = settings.for_paper(&doc, size_of);
    (settings, doc)
}

/// Whether the page has crop (trim) marks at all, so whether the Page panel offers the Crop Marks
/// box: Single Image / Contact Sheet only; a package has Cut Guides. The same answer as
/// [`PrintSettings::page_crop_marks`] (which also asks whether the box is ticked).
fn page_has_crop_marks(layout: &LayoutStyle) -> bool {
    matches!(layout, LayoutStyle::SingleImage { .. })
}

/// How far out from the page a saved PDF's crop marks start (points); `None` when the output has none
/// around its page (a JPEG draws none, and a printer job carries them on the page itself).
fn crop_mark_offset(settings: &PrintSettings) -> Option<f32> {
    let drawn = settings.destination == Destination::Pdf && settings.page_crop_marks();
    drawn.then(|| (lcc_print::output::MARK_OFFSET as f32).max(settings.page.bleed.max(0.0)))
}

/// The paper (points) a saved PDF adds on each side of the page for its crop marks.
fn crop_mark_reach(settings: &PrintSettings) -> f32 {
    crop_mark_offset(settings).map_or(0.0, |offset| offset + lcc_print::output::MARK_LENGTH as f32)
}

/// The preview's crop mark segments around `sheet`, `k` egui points a page point: where the PDF draws them.
fn crop_mark_segments(settings: &PrintSettings, sheet: Rect, k: f32) -> Vec<[Pos2; 2]> {
    let mut out = Vec::new();
    let Some(offset) = crop_mark_offset(settings) else { return out };
    let (near, far) = (offset * k, crop_mark_reach(settings) * k);
    for (x, dx) in [(sheet.left(), -1.0), (sheet.right(), 1.0)] {
        for (y, dy) in [(sheet.top(), -1.0), (sheet.bottom(), 1.0)] {
            out.push([pos2(x + dx * near, y), pos2(x + dx * far, y)]);
            out.push([pos2(x, y + dy * near), pos2(x, y + dy * far)]);
        }
    }
    out
}

/// Rulers above and left of `sheet`, `gap` egui points out (clear of any crop marks).
fn draw_rulers(p: &egui::Painter, t: &Tokens, sheet: Rect, gap: f32, k: f32, size: lcc_layout::Size, unit: Unit) {
    let top = Rect::from_min_max(pos2(sheet.left(), sheet.top() - RULER - gap), pos2(sheet.right(), sheet.top() - gap));
    let left = Rect::from_min_max(pos2(sheet.left() - RULER - gap, sheet.top()), pos2(sheet.left() - gap, sheet.bottom()));
    for r in [top, left] {
        p.rect_filled(r, 0.0, t.chrome);
    }
    let col = t.text_dim;

    let (major, subs, per) = match unit {
        Unit::Inches => (72.0, 4u32, 1u32),
        Unit::Points => (72.0, 4, 72),
        Unit::Centimeters => (pt_per(Unit::Centimeters), 2, 1),
        Unit::Millimeters => (pt_per(Unit::Centimeters), 2, 10),
    };
    let tick = major / subs as f32;
    if tick * k < 2.0 {
        return;
    }
    let len = |i: u32| {
        if i.is_multiple_of(subs) {
            RULER * 0.7
        } else if subs == 4 && i.is_multiple_of(2) {
            RULER * 0.4
        } else {
            RULER * 0.25
        }
    };
    let mut i = 0u32;
    while (i as f32) * tick <= size.w + 0.01 && i < 4000 {
        let x = sheet.left() + i as f32 * tick * k;
        p.line_segment([pos2(x, top.bottom()), pos2(x, top.bottom() - len(i))], Stroke::new(1.0, col));
        if i.is_multiple_of(subs) && i > 0 {
            p.text(pos2(x + 2.0, top.top() + 1.0), Align2::LEFT_TOP, format!("{}", i / subs * per), t.font(9.0), col);
        }
        i += 1;
    }
    let mut j = 0u32;
    while (j as f32) * tick <= size.h + 0.01 && j < 4000 {
        let y = sheet.top() + j as f32 * tick * k;
        p.line_segment([pos2(left.right(), y), pos2(left.right() - len(j), y)], Stroke::new(1.0, col));
        if j.is_multiple_of(subs) && j > 0 {
            p.text(pos2(left.left() + 1.0, y + 2.0), Align2::LEFT_TOP, format!("{}", j / subs * per), t.font(9.0), col);
        }
        j += 1;
    }
}

/// How near (page points) a dragged cell's edge must be to a snap target to land on it: 6 egui
/// points on the screen (not physical pixels: a high-DPI display scales both) at `k` egui points a
/// page point.
fn snap_tolerance(k: f32) -> f32 {
    6.0 / k.max(0.01)
}

/// What cell `moving` of `layout` snaps to under the Guides panel's snap mode.
pub fn snap_targets(snap: Snap, grid: f32, page: &lcc_layout::Page, layout: &lcc_layout::PageLayout, moving: usize) -> lcc_layout::snap::SnapTargets {
    match snap {
        Snap::Off => lcc_layout::snap::SnapTargets::default(),
        Snap::Cells => lcc_layout::snap::SnapTargets::for_page(page, layout, Some(moving)),
        Snap::Grid => lcc_layout::snap::SnapTargets::grid(page, grid),
    }
}

fn custom_drag(ui: &mut egui::Ui, app: &mut LccApp, sheet: Rect, k: f32, shown: usize) {
    let page = app.print.settings.page.clone();
    let (snap, grid) = (app.print.snap, app.print.grid_size);
    let mut selected = app.print.selected;
    let LayoutStyle::CustomPackage { pages } = &mut app.print.settings.layout else { return };
    let at = package_page(pages.len(), shown);
    let Some(pg) = pages.get_mut(at) else { return };
    let n = pg.cells.len();
    if selected.is_some_and(|i| i >= n) {
        selected = None;
    }
    let screen = |r: &lcc_layout::Rect| Rect::from_min_size(pos2(sheet.left() + r.x * k, sheet.top() + r.y * k), vec2(r.w * k, r.h * k));
    let tol = snap_tolerance(k);
    for i in 0..n {
        let Some(c) = pg.cells.get(i) else { continue };
        let r = screen(&c.rect);
        let resp = ui.interact(r, egui::Id::new(("print-cell", i)), Sense::click_and_drag());
        register(ui.ctx(), format!("print:cell:{i}"), r);
        let raw_id = egui::Id::new(("print-cell-raw", i));
        if resp.clicked() || resp.drag_started() {
            selected = Some(i);
        }
        if resp.drag_started() {
            ui.data_mut(|d| d.insert_temp(raw_id, [c.rect.x, c.rect.y]));
        }
        if resp.dragged() {
            let d = resp.drag_delta() / k;
            let mut raw: [f32; 2] = ui.data_mut(|m| m.get_temp(raw_id)).unwrap_or([c.rect.x, c.rect.y]);
            raw[0] += d.x;
            raw[1] += d.y;
            ui.data_mut(|m| m.insert_temp(raw_id, raw));
            let targets = snap_targets(snap, grid, &page, pg, i);
            if let Some(c) = pg.cells.get_mut(i) {
                let moved = lcc_layout::Rect::new(raw[0], raw[1], c.rect.w, c.rect.h);
                c.rect = lcc_layout::snap::snap_move(moved, &targets, tol).0;
                place_on_page(&mut c.rect, page.size);
            }
        }
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
    }

    if let Some(i) = selected
        && let Some(c) = pg.cells.get(i)
    {
        let r = screen(&c.rect);
        let p = ui.painter();
        p.rect_stroke(r, 0.0, Stroke::new(2.0, Color32::from_rgb(70, 140, 220)), StrokeKind::Outside);
        let handle = Rect::from_center_size(r.right_bottom(), vec2(RESIZE_HANDLE, RESIZE_HANDLE));
        p.rect_filled(handle, 1.0, Color32::from_rgb(70, 140, 220));
        let resp = ui.interact(handle, egui::Id::new(("print-cell-resize", i)), Sense::drag());
        register(ui.ctx(), format!("print:resize:{i}"), handle);
        let raw_id = egui::Id::new(("print-cell-raw-size", i));
        if resp.drag_started() {
            ui.data_mut(|d| d.insert_temp(raw_id, [c.rect.w, c.rect.h]));
        }
        if resp.dragged() {
            let d = resp.drag_delta() / k;
            let mut raw: [f32; 2] = ui.data_mut(|m| m.get_temp(raw_id)).unwrap_or([c.rect.w, c.rect.h]);
            raw[0] += d.x;
            raw[1] += d.y;
            ui.data_mut(|m| m.insert_temp(raw_id, raw));
            let targets = snap_targets(snap, grid, &page, pg, i);
            if let Some(c) = pg.cells.get_mut(i) {
                let w = raw[0].clamp(MIN_CELL_PT, (page.size.w - c.rect.x).max(MIN_CELL_PT));
                let h = raw[1].clamp(MIN_CELL_PT, (page.size.h - c.rect.y).max(MIN_CELL_PT));
                let sized = lcc_layout::snap::snap_resize(lcc_layout::Rect::new(c.rect.x, c.rect.y, w, h), &targets, tol);
                c.rect.w = sized.w.max(MIN_CELL_PT);
                c.rect.h = sized.h.max(MIN_CELL_PT);
            }
        }
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe);
        }
    }
    app.print.selected = selected;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_lengths_follow_the_unit_or_their_own() {
        let near = |a: Option<f32>, b: f32| a.is_some_and(|a| (a - b).abs() < 0.01);
        assert!(near(parse_len("2.54", Unit::Centimeters), 72.0));
        assert!(near(parse_len("2,54", Unit::Centimeters), 72.0));
        assert!(near(parse_len("1 in", Unit::Centimeters), 72.0));
        assert!(near(parse_len("25.4mm", Unit::Inches), 72.0));
        for bad in ["", "abc", "-1", "0", "1 furlong", "NaN", "inf", "1e40"] {
            assert_eq!(parse_len(bad, Unit::Inches), None, "{bad}");
        }
        assert_eq!(fmt_len(72.0 * 5.0 / 2.54, Unit::Centimeters), "5 cm");
    }

    #[test]
    fn template_folders_group_user_templates_and_persist() {
        let dir = lcc_testkit::TempDir::new("lcc-print-folders");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let open = || {
            let mut s = lcc_engine::Session::with_demo();
            s.remote.connections_path = Some(dir.join("connections.json"));
            LccApp::new(s, crate::Services::default())
        };
        let mut app = open();

        app.run(
            "ui.prompt",
            json!({"title": "New Template Folder", "hint": "Folder name", "command": "printui.createTemplateFolder", "key": "name"}),
        )
        .unwrap();
        let Some(crate::state::Dialog::TextPrompt { command, key, .. }) = &app.ui.dialog else { panic!("{:?}", app.ui.dialog) };
        assert_eq!((command.as_str(), key.as_str()), ("printui.createTemplateFolder", "name"));
        let r = app.run("printui.createTemplateFolder", json!({"name": " Weddings "})).unwrap();
        assert_eq!(r["folders"][1], json!({"name": "Weddings", "default": false, "templates": 0}));
        app.run("printui.createTemplateFolder", json!({"name": "Proofs"})).unwrap();
        app.run("printui.saveTemplate", json!({"name": "Sheet", "folder": "weddings"})).unwrap();
        app.run("printui.saveTemplate", json!({"name": "Plain"})).unwrap();

        app.run("printui.saveTemplate", json!({"name": "Sheet", "replace": true})).unwrap();
        assert_eq!(app.print.user_templates.iter().find(|t| t.name == "Sheet").and_then(|t| t.folder.clone()).as_deref(), Some("Weddings"));
        let r = app.run("printui.moveTemplate", json!({"name": "Plain", "folder": "Proofs"})).unwrap();
        assert_eq!(r["moved"], true);
        for (id, p) in [
            ("printui.moveTemplate", json!({"name": "Plain", "folder": "Nope"})),
            ("printui.moveTemplate", json!({"name": "Nope", "folder": "Proofs"})),
            ("printui.createTemplateFolder", json!({"name": "PROOFS"})),
            ("printui.renameTemplateFolder", json!({"name": "User Templates", "to": "X"})),
            ("printui.deleteTemplateFolder", json!({"name": "Nope"})),
            ("printui.saveTemplate", json!({"name": "New", "folder": "Nope"})),
        ] {
            assert!(app.run(id, p.clone()).is_err(), "{id} {p}");
        }

        let mut again = open();
        let st = again.run("printui.state", json!({})).unwrap();
        assert_eq!(st["templateFolders"]["folders"].as_array().unwrap().len(), 3, "{st}");
        let places: Vec<(String, String)> = st["templateFolders"]["templates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| (t["name"].as_str().unwrap().into(), t["folder"].as_str().unwrap().into()))
            .collect();
        assert!(places.contains(&("Sheet".into(), "Weddings".into())) && places.contains(&("Plain".into(), "Proofs".into())), "{places:?}");

        let r = again.run("printui.renameTemplateFolder", json!({"name": "proofs", "to": "Contact Sheets"})).unwrap();
        assert!(r["templates"].as_array().unwrap().iter().any(|t| t["name"] == "Plain" && t["folder"] == "Contact Sheets"));
        let r = again.run("printui.deleteTemplateFolder", json!({"name": "Contact Sheets"})).unwrap();
        assert!(r["templates"].as_array().unwrap().iter().any(|t| t["name"] == "Plain" && t["folder"] == "User Templates"));
        assert_eq!(r["moved"], 1);

        let hostile = json!({"userTemplates": [
            {"name": "Odd", "folder": "a\nb", "settings": serde_json::to_value(PrintSettings::default()).unwrap()},
            {"name": "Kept", "folder": " family ", "settings": serde_json::to_value(PrintSettings::default()).unwrap()},
        ], "templateFolders": ["Family", "", "family", "User Templates"]});
        let mut pu = open().print;
        apply_stored(&mut pu, &hostile);
        assert_eq!(pu.template_folders, ["Family"]);
        assert_eq!(pu.user_templates.iter().map(|t| t.folder.clone()).collect::<Vec<_>>(), [None, Some("Family".to_string())]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The grid size's limits (1 to 720 pt) at, just under and just over each edge, by the command
    /// (here `unit: "pt"`; the next test does the same in in, cm and mm) and by a stored `print.json`;
    /// the panel's box commits down to the grid's own minimum, not the cells' (7.2 pt).
    #[test]
    fn grid_size_limits_are_pinned_at_their_edges() {
        let dir = lcc_testkit::TempDir::new("lcc-print-grid-limits");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let open = || {
            let mut s = lcc_engine::Session::with_demo();
            s.remote.connections_path = Some(dir.join("connections.json"));
            LccApp::new(s, crate::Services::default())
        };
        let mut app = open();
        let set = |app: &mut LccApp, pt: f64| app.run("printui.guides", json!({"gridSize": pt, "unit": "pt"})).map(|_| app.print.grid_size);
        for (pt, ok) in [(0.99, false), (1.0, true), (1.01, true), (719.99, true), (720.0, true), (720.01, false), (721.0, false)] {
            app.print.grid_size = 18.0;
            let r = set(&mut app, pt);
            assert_eq!(r.is_ok(), ok, "{pt} pt: {r:?}");
            let want = if ok { pt as f32 } else { 18.0 };
            assert!((app.print.grid_size - want).abs() < 1e-3, "{pt} pt → {}", app.print.grid_size);
            if !ok {
                assert!(r.unwrap_err().contains("gridSize"), "{pt}");
            }
        }
        // the same edges written in the other units, whatever the panel shows: the limit is the limit
        // (720 pt is 10 in, 25.4 cm, 254 mm; 1 pt is 0.0139 in, 0.0353 cm, 0.3528 mm), a hundredth of a point
        // either side of it is not, and the exact edge is not lost to rounding (1 pt in cm comes out of
        // f32 arithmetic as 0.99999994)
        for (unit, name) in [(Unit::Inches, "in"), (Unit::Centimeters, "cm"), (Unit::Millimeters, "mm"), (Unit::Points, "pt")] {
            for panel in [Unit::Inches, Unit::Millimeters] {
                let in_unit = |pt: f64| pt * unit.per_inch() / 72.0;
                for (pt, ok) in [(0.99, false), (1.0, true), (1.01, true), (719.99, true), (720.0, true), (720.01, false), (721.0, false)] {
                    app.print.units = panel;
                    app.print.grid_size = 18.0;
                    let r = app.run("printui.guides", json!({"gridSize": in_unit(pt), "unit": name}));
                    assert_eq!(r.is_ok(), ok, "{pt} pt as {} {name}: {r:?}", in_unit(pt));
                    let want = if ok { pt as f32 } else { 18.0 };
                    assert!((app.print.grid_size - want).abs() < 1e-3, "{pt} pt as {name} → {}", app.print.grid_size);
                    assert_eq!(app.print.units, panel, "the call's unit is not the panel's");
                    if !ok {
                        let e = r.unwrap_err();
                        assert!(e.contains("gridSize") && e.contains("1 to 720 pt"), "{e}");
                    }
                }
            }
        }
        // a stored size is held to the same limits
        for (pt, want) in [(0.99, 18.0), (1.0, 1.0), (720.0, 720.0), (721.0, 18.0), (0.0, 18.0)] {
            std::fs::write(dir.join("print.json"), format!(r#"{{"gridSize": {pt}}}"#)).unwrap();
            let mut stored = open();
            stored.run("printui.state", json!({})).unwrap();
            assert_eq!(stored.print.grid_size, want, "stored {pt}");
        }
        // the panel's box takes what the grid takes, not the cells' 7.2 pt minimum
        let (lo, hi) = (MIN_GRID_PT, MAX_GRID_PT);
        assert_eq!(commit_len("1 pt", Unit::Inches, (lo, hi)), Some(1.0));
        assert_eq!(commit_len("0.5 pt", Unit::Inches, (lo, hi)), Some(1.0), "held to the minimum");
        assert_eq!(commit_len("5000", Unit::Points, (lo, hi)), Some(720.0), "held to the maximum");
        assert_eq!(commit_len("100", Unit::Points, (lo, hi)), Some(100.0), "an in-range value is kept");
        assert_eq!(commit_len("2", Unit::Points, (MIN_CELL_PT, MAX_CELL_PT)), Some(MIN_CELL_PT), "a cell side keeps its own limits");
        assert_eq!(commit_len("wide", Unit::Points, (lo, hi)), None);
    }

    /// `printui.state` reports the grid size in points and says so, so feeding it back with that
    /// unit gives the same grid whatever units the panel shows; and a call with a bad part
    /// changes none of its other parts.
    #[test]
    fn guides_state_round_trips_and_a_refused_call_changes_nothing() {
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        for unit in ["cm", "in", "mm", "pt"] {
            app.run("printui.guides", json!({"units": unit, "snap": "grid", "gridSize": 36, "unit": "pt"})).unwrap();
            let g = app.run("printui.state", json!({})).unwrap()["guides"].clone();
            assert_eq!(g["gridSizeUnit"], "pt");
            let reported = g["gridSize"].as_f64().unwrap();
            assert_eq!(reported, 36.0, "{unit}");
            app.print.grid_size = 18.0;
            app.run("printui.guides", json!({"gridSize": reported, "unit": g["gridSizeUnit"]})).unwrap();
            assert_eq!(app.print.grid_size, 36.0, "round trip with the panel in {unit}");
        }
        // a bad gridSize or unit refuses the whole call, including its other keys
        app.print.units = Unit::Inches;
        app.print.snap = Snap::Cells;
        app.print.grid_size = 18.0;
        app.print.rulers = true;
        for bad in [
            json!({"snap": "grid", "units": "mm", "rulers": false, "gridSize": 0}),
            json!({"snap": "grid", "units": "mm", "rulers": false, "gridSize": 1, "unit": "ft"}),
            json!({"snap": "grid", "units": "mm", "rulers": false, "gridSize": "big"}),
            json!({"snap": "grid", "units": "ft", "rulers": false}),
            json!({"snap": "magnet", "units": "mm", "rulers": false}),
            // a flag that is not true or false is refused, not skipped while the other keys apply
            json!({"snap": "grid", "units": "mm", "rulers": "yes"}),
            json!({"snap": "grid", "units": "mm", "rulers": false, "margins": 1}),
            json!({"snap": "grid", "units": "mm", "rulers": false, "dimensions": null}),
            json!({"snap": "grid", "units": "mm", "rulers": false, "bleed": "true"}),
            json!({"snap": "grid", "units": "mm", "rulers": false, "show": [true]}),
            json!({"snap": "grid", "units": "mm", "rulers": false, "cells": {}}),
            // a unit is the unit of a gridSize: alone it means nothing, so it is refused (a misspelt key)
            json!({"snap": "grid", "units": "mm", "rulers": false, "unit": "in"}),
            json!({"snap": "grid", "units": "mm", "rulers": false, "unit": "ft"}),
        ] {
            assert!(app.run("printui.guides", bad.clone()).is_err(), "{bad}");
            assert_eq!((app.print.units, app.print.snap, app.print.grid_size, app.print.rulers), (Unit::Inches, Snap::Cells, 18.0, true), "{bad}");
        }
        // a good call applies every key, and a size without a unit follows the call's own `units`
        app.run("printui.guides", json!({"snap": "grid", "units": "mm", "rulers": false, "gridSize": 10})).unwrap();
        assert_eq!((app.print.units, app.print.snap, app.print.rulers), (Unit::Millimeters, Snap::Grid, false));
        assert!((app.print.grid_size - 10.0 * 72.0 / 25.4).abs() < 1e-3);
        // each flag key sets its own flag, true and false
        let flags = |a: &LccApp| [a.print.show, a.print.rulers, a.print.margins, a.print.cells, a.print.bleed, a.print.dimensions];
        for (i, key) in ["show", "rulers", "margins", "cells", "bleed", "dimensions"].into_iter().enumerate() {
            for v in [false, true] {
                let before = flags(&app);
                app.run("printui.guides", json!({ key: v })).unwrap();
                let mut want = before;
                want[i] = v;
                assert_eq!(flags(&app), want, "{key}: {v}");
            }
        }
    }

    /// A grid size with no `unit` in the call is in the panel's own units (as the panel stands before
    /// the call), or in the call's `units` when it gives them; `unit` beats both.
    #[test]
    fn a_grid_size_without_a_unit_is_in_the_panels_units() {
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        let size = |app: &LccApp| app.print.grid_size;
        // the panel shows mm: 10 means 10 mm (not 10 in, 10 cm or 10 pt)
        app.run("printui.guides", json!({"units": "mm"})).unwrap();
        app.run("printui.guides", json!({"gridSize": 10})).unwrap();
        assert!((size(&app) - 10.0 * 72.0 / 25.4).abs() < 1e-3, "{}", size(&app));
        // the panel shows inches: 0.5 means half an inch
        app.run("printui.guides", json!({"units": "in"})).unwrap();
        app.run("printui.guides", json!({"gridSize": 0.5})).unwrap();
        assert_eq!(size(&app), 36.0);
        // and in cm
        app.run("printui.guides", json!({"units": "cm"})).unwrap();
        app.run("printui.guides", json!({"gridSize": 1})).unwrap();
        assert!((size(&app) - 72.0 / 2.54).abs() < 1e-3);
        // the call's own `units` come first, and `unit` beats both
        app.run("printui.guides", json!({"units": "mm", "gridSize": 10})).unwrap();
        assert!((size(&app) - 10.0 * 72.0 / 25.4).abs() < 1e-3);
        assert_eq!(app.print.units, Unit::Millimeters);
        app.run("printui.guides", json!({"gridSize": 1, "unit": "in"})).unwrap();
        assert_eq!(size(&app), 72.0);
        assert_eq!(app.print.units, Unit::Millimeters, "`unit` is for the size, the panel keeps its own");
    }

    /// A dragged cell lands on a grid line within 6 egui points on screen (at, not past) and the
    /// tolerance grows (in page points) as the page is drawn smaller.
    #[test]
    fn snap_tolerance_is_six_pixels_and_lands_at_the_edge_of_it() {
        assert_eq!((snap_tolerance(1.0), snap_tolerance(2.0), snap_tolerance(0.5)), (6.0, 3.0, 12.0));
        assert_eq!(snap_tolerance(0.0), 600.0, "no division by zero");
        let page = lcc_layout::Page::new(lcc_layout::Size::new(612.0, 792.0)).with_margins(lcc_layout::Insets::all(36.0));
        let layout = lcc_layout::PageLayout { cells: Vec::new(), guides: Vec::new() };
        let targets = snap_targets(Snap::Grid, 18.0, &page, &layout, 0);
        // a 4 pt wide cell at x: its left edge is x - 54 from the grid line at 54 (lines 18 pt apart), its centre
        // (x + 2) and right edge (x + 4) are 8 and 8 from the lines at 54 and 72: only the left edge is in reach of 6
        let at = |x: f32| lcc_layout::snap::snap_move(lcc_layout::Rect::new(x, 300.5, 4.0, 4.0), &targets, snap_tolerance(1.0)).0.x;
        assert_eq!(at(60.0), 54.0, "exactly the tolerance away snaps");
        assert_eq!(at(59.99), 54.0, "just inside");
        assert_eq!(at(60.01), 60.01, "just outside stays where it is");
    }

    #[test]
    fn snap_mode_and_grid_size_are_set_checked_and_persist() {
        let dir = lcc_testkit::TempDir::new("lcc-print-snap");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let open = || {
            let mut s = lcc_engine::Session::with_demo();
            s.remote.connections_path = Some(dir.join("connections.json"));
            LccApp::new(s, crate::Services::default())
        };
        let mut app = open();
        assert_eq!(app.run("printui.state", json!({})).unwrap()["guides"]["snap"], "cells");
        let st = app.run("printui.guides", json!({"snap": "grid", "gridSize": 0.5, "unit": "in"})).unwrap();
        assert_eq!((st["guides"]["snap"].as_str(), st["guides"]["gridSize"].as_f64()), (Some("grid"), Some(36.0)));
        // the grid size follows the call's `units` (the panel's own: a_grid_size_without_a_unit_is_in_the_panels_units)
        app.run("printui.guides", json!({"units": "cm", "gridSize": 1})).unwrap();
        assert!((app.print.grid_size - 72.0 / 2.54).abs() < 1e-3);
        for bad in [
            json!({"snap": "magnet"}),
            json!({"gridSize": 0}),
            json!({"gridSize": -1}),
            json!({"gridSize": 1e30}),
            json!({"gridSize": "big"}),
            json!({"gridSize": 1, "unit": "ft"}),
        ] {
            assert!(app.run("printui.guides", bad.clone()).is_err(), "{bad}");
        }
        assert!((app.print.grid_size - 72.0 / 2.54).abs() < 1e-3, "a refused call changes nothing");
        // the snap targets follow the mode
        let page = lcc_layout::Page::new(lcc_layout::Size::new(612.0, 792.0)).with_margins(lcc_layout::Insets::all(36.0));
        let layout =
            lcc_layout::PageLayout { cells: vec![lcc_layout::Cell::photo(lcc_layout::Rect::new(100.0, 100.0, 50.0, 50.0))], guides: Vec::new() };
        assert_eq!(snap_targets(Snap::Off, 18.0, &page, &layout, 0), lcc_layout::snap::SnapTargets::default());
        assert!(snap_targets(Snap::Grid, 18.0, &page, &layout, 0).xs.contains(&54.0));
        assert!(snap_targets(Snap::Cells, 18.0, &page, &layout, 0).xs.contains(&36.0));

        let mut again = open();
        let st = again.run("printui.state", json!({})).unwrap();
        assert_eq!(st["guides"]["snap"], "grid");
        assert!((again.print.grid_size - 72.0 / 2.54).abs() < 1e-3);
        // a damaged value in print.json is ignored
        std::fs::write(dir.join("print.json"), r#"{"snap": "sideways", "gridSize": -4}"#).unwrap();
        let mut damaged = open();
        damaged.run("printui.state", json!({})).unwrap();
        assert_eq!((damaged.print.snap, damaged.print.grid_size), (Snap::Cells, 18.0));
    }

    /// The preview draws the page's crop marks exactly when the PDF does: on Single Image /
    /// Contact Sheet with Crop Marks on, never on a package (whatever `cropMarks` it was saved
    /// with), and the Page panel offers the box on the same layouts.
    #[test]
    fn preview_crop_marks_follow_what_the_pdf_draws() {
        let sheet = Rect::from_min_max(pos2(100.0, 50.0), pos2(400.0, 450.0));
        let mut offered = Vec::new();
        for (name, mut s) in builtin_templates() {
            for crop in [false, true] {
                s.options.crop_marks = crop;
                s.destination = Destination::Pdf;
                let drawn = !crop_mark_segments(&s, sheet, 1.0).is_empty();
                assert_eq!(drawn, s.page_crop_marks(), "{name} with Crop Marks {crop}");
                // the box is offered where the setting means something
                assert_eq!(
                    page_has_crop_marks(&s.layout),
                    {
                        let mut on = s.clone();
                        on.options.crop_marks = true;
                        on.page_crop_marks()
                    },
                    "{name}"
                );
            }
            offered.push(page_has_crop_marks(&s.layout));
        }
        assert!(offered.contains(&true) && offered.contains(&false), "single and package layouts both covered");
        let mut single = PrintSettings { destination: Destination::Pdf, ..PrintSettings::default() };
        single.options.crop_marks = true;
        // where the PDF draws them: 9 pt out (or the bleed, when that is wider) and 18 pt long, zoomed
        for (bleed, k, near) in [(0.0, 1.0, 9.0), (0.0, 0.5, 4.5), (8.9, 1.0, 9.0), (9.0, 1.0, 9.0), (9.1, 1.0, 9.1), (30.0, 2.0, 60.0)] {
            single.page.bleed = bleed;
            let segs = crop_mark_segments(&single, sheet, k);
            assert_eq!(segs.len(), 8, "two marks at each corner");
            let [a, b] = segs[0];
            assert!((sheet.left() - a.x - near).abs() < 1e-3 && (a.x - b.x - 18.0 * k).abs() < 1e-3, "bleed {bleed} zoom {k}: {a} {b}");
            assert_eq!(a.y, sheet.top());
        }
        // a JPEG file has none
        single.destination = Destination::Jpeg;
        assert!(crop_mark_segments(&single, sheet, 1.0).is_empty());
        // a package saved with Crop Marks on draws none
        let mut package = builtin_templates().into_iter().map(|(_, s)| s).find(|s| matches!(s.layout, LayoutStyle::PicturePackage(_))).unwrap();
        package.options.crop_marks = true;
        package.destination = Destination::Pdf;
        assert!(crop_mark_segments(&package, sheet, 1.0).is_empty());
        let mut custom = package.clone();
        custom.layout = LayoutStyle::CustomPackage { pages: vec![lcc_layout::PageLayout { cells: Vec::new(), guides: Vec::new() }] };
        assert!(crop_mark_segments(&custom, sheet, 1.0).is_empty());
    }

    #[test]
    fn the_preview_of_a_printer_job_has_its_crop_marks_on_the_page() {
        let sheet = Rect::from_min_max(pos2(0.0, 0.0), pos2(612.0, 792.0));
        let mut s = PrintSettings::default();
        s.options.crop_marks = true;
        let drawn = |destination: Destination| {
            let mut s = s.clone();
            s.destination = destination;
            let doc = s.build(&["1".to_string()]).unwrap();
            let (output, doc) = as_output(&s, doc, &mut |_| Some((3, 2)));
            let on_page = doc.pages[0].cells.iter().filter(|c| matches!(c.kind, CellKind::Graphic(_))).count();
            (crop_mark_segments(&output, sheet, 1.0).len(), on_page)
        };
        assert_eq!(drawn(Destination::Printer), (0, 8));
        assert_eq!(drawn(Destination::Pdf), (8, 0));
        // a JPEG file draws none
        assert_eq!(drawn(Destination::Jpeg), (0, 0));
    }

    #[test]
    fn user_templates_settings_and_printer_paper_persist() {
        let dir = lcc_testkit::TempDir::new("lcc-print-persist");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let open = || {
            let mut s = lcc_engine::Session::with_demo();
            s.remote.connections_path = Some(dir.join("connections.json"));
            LccApp::new(s, crate::Services::default())
        };
        let mut app = open();
        app.run("printui.template", json!({"name": "2×2 Cells"})).unwrap();
        app.run("printui.set", json!({"settings": {"job": {"dpi": 200}}})).unwrap();
        app.run("printui.saveTemplate", json!({"name": "Gone"})).unwrap();
        app.run("printui.deleteTemplate", json!({"name": "Gone"})).unwrap();
        assert_eq!(app.print.template, None);
        app.run("printui.saveTemplate", json!({"name": "Mine"})).unwrap();
        assert!(app.run("printui.deleteTemplate", json!({"name": "Gone"})).is_err());

        app.run("printui.pageSetup", json!({"media": "iso_a5_148x210mm", "landscape": false})).unwrap();
        assert!((app.print.settings.page.size.w - 148.0 * 72.0 / 25.4).abs() < 0.1);
        assert!(app.run("printui.pageSetup", json!({"media": "bogus"})).is_err());
        assert!(app.run("printui.media", json!({"uri": ""})).is_err(), "no printer");
        assert!(dir.join("print.json").is_file());

        let mut again = open();
        let st = again.run("printui.state", json!({})).unwrap();
        assert_eq!(st["userTemplates"], json!(["Mine"]));
        assert_eq!(st["template"], "Mine");
        assert_eq!(st["settings"]["job"]["dpi"].as_f64(), Some(200.0));
        assert!((again.print.settings.page.size.w - 148.0 * 72.0 / 25.4).abs() < 0.1);

        std::fs::write(dir.join("print.json"), b"{not json").unwrap();
        let mut broken = open();
        assert!(broken.run("printui.state", json!({})).unwrap()["userTemplates"].as_array().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn store_dir(name: &str) -> lcc_testkit::TempDir {
        let dir = lcc_testkit::TempDir::new(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// An app whose `print.json` is in `dir`.
    fn app_in(dir: &std::path::Path) -> LccApp {
        let mut s = lcc_engine::Session::with_demo();
        s.remote.connections_path = Some(dir.join("connections.json"));
        LccApp::new(s, crate::Services::default())
    }

    fn template_entry(name: &str) -> Value {
        json!({"name": name, "settings": serde_json::to_value(PrintSettings::default()).unwrap()})
    }

    fn read_json(path: &std::path::Path) -> Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    /// Entries, keys and values this version can't read are not lost when the file is rewritten, and
    /// the file as it was is copied beside it first. Opening alone writes nothing.
    #[test]
    fn what_print_json_holds_that_cannot_be_read_is_kept() {
        let dir = store_dir("lcc-print-unread");
        let newer = json!({"name": "Newer", "settings": {"destination": "hologram"}});
        let file = json!({
            "userTemplates": [
                {"name": "Good", "settings": serde_json::to_value(PrintSettings::default()).unwrap(), "note": "mine"},
                newer,
                17,
                {"name": "  ", "settings": {}},
                {"name": "No settings"},
                {"name": "Odd folder", "folder": 3, "settings": {}},
            ],
            "trustedCertificates": [{"printer": "p:631", "fingerprint": "zz"}, "text"],
            "units": "furlong",
            "fromALaterVersion": {"a": [1, 2]},
        });
        let bytes = serde_json::to_vec(&file).unwrap();
        std::fs::write(dir.join("print.json"), &bytes).unwrap();

        let mut app = app_in(&dir);
        let st = app.run("printui.state", json!({})).unwrap();
        assert_eq!(st["userTemplates"], json!(["Good"]));
        assert!(st["storeWarning"].as_str().is_some_and(|w| w.contains("print.json")), "{st}");
        assert_eq!(std::fs::read(dir.join("print.json")).unwrap(), bytes, "opening writes nothing");
        assert!(!dir.join("print-unread.json").exists());

        app.run("printui.set", json!({"settings": {"job": {"dpi": 200}}})).unwrap();
        assert_eq!(std::fs::read(dir.join("print-unread.json")).unwrap(), bytes, "the file as it was");
        let now = read_json(&dir.join("print.json"));
        assert_eq!(now["fromALaterVersion"], json!({"a": [1, 2]}));
        assert_eq!(now["userTemplates"][0]["note"], "mine", "a key of an entry this version doesn't know");
        for kept in file["userTemplates"].as_array().unwrap().iter().skip(1) {
            assert!(now["userTemplates"].as_array().unwrap().contains(kept), "{kept} is kept: {now}");
        }
        assert_eq!(now["trustedCertificates"], file["trustedCertificates"]);
        app.run("printui.set", json!({"settings": {"job": {"dpi": 201}}})).unwrap();
        assert!(!dir.join("print-unread-2.json").exists(), "one copy a damaged file");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Entries that stay in the file are no reason to copy it: a copy made for them would be made again every
    /// session, until no more could be and nothing was saved. A setting that would be dropped is.
    #[test]
    fn print_json_is_copied_only_when_writing_it_would_lose_something() {
        let dir = store_dir("lcc-print-kept-only");
        let newer = json!({"name": "Newer", "settings": {"destination": "hologram"}});
        let refused = json!({"printer": "ipp://[", "fingerprint": "0".repeat(64)});
        std::fs::write(dir.join("print.json"), json!({"userTemplates": [newer], "trustedCertificates": [refused]}).to_string()).unwrap();
        for dpi in [200, 201] {
            let mut app = app_in(&dir);
            let st = app.run("printui.state", json!({})).unwrap();
            assert!(st["storeWarning"].as_str().is_some_and(|w| w.contains("print.json")), "{st}");
            app.run("printui.set", json!({"settings": {"job": {"dpi": dpi}}})).unwrap();
            let now = read_json(&dir.join("print.json"));
            assert_eq!(now["userTemplates"], json!([newer]));
            assert_eq!(now["trustedCertificates"], json!([refused]));
        }
        assert!(!dir.join("print-unread.json").exists());

        let mut later = serde_json::to_value(PrintSettings::default()).unwrap();
        later["job"]["foil"] = json!("gold");
        for file in [json!({"settings": later}), json!({"userTemplates": [{"name": "Foil", "settings": later}]})] {
            let _ = std::fs::remove_file(dir.join("print-unread.json"));
            let bytes = serde_json::to_vec(&file).unwrap();
            std::fs::write(dir.join("print.json"), &bytes).unwrap();
            app_in(&dir).run("printui.set", json!({"settings": {"job": {"dpi": 200}}})).unwrap();
            assert_eq!(std::fs::read(dir.join("print-unread.json")).unwrap(), bytes, "{file}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A print template saved before text codes were numbered prints the codes it showed as typed as before, until the
    /// switch is on.
    #[test]
    fn a_print_template_saved_before_prints_its_codes_as_typed() {
        let dir = store_dir("lcc-print-old-codes");
        let template = |name: &str, info: &str, codes: Option<u32>| {
            let mut t = template_entry(name);
            t["settings"]["options"]["photoInfo"] = json!(info);
            t["settings"].as_object_mut().unwrap().remove("textCodes");
            if let Some(n) = codes {
                t["settings"]["textCodes"] = json!(n);
            }
            t
        };
        const WRITTEN: &str = "{city}|{serial}|{date:%B}|{ title }|{Title}";
        let templates = [
            template("Old", WRITTEN, None),
            template("Typed", "{{city}}|{{serial}}|%B|{{ title }}|{Title}", Some(2)),
            template("Switched", WRITTEN, Some(2)),
        ];
        std::fs::write(dir.join("print.json"), serde_json::to_vec(&json!({"userTemplates": templates})).unwrap()).unwrap();
        let mut app = app_in(&dir);
        let id = app.session.visible().first().copied().unwrap();
        app.session.execute("photo.setMeta", &json!({"ids": [id.0], "city": "Paris", "title": "Dawn"})).unwrap();
        app.session.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        // the template applied, kept as a saved print, and that print drawn
        let mut draw = |name: &str| {
            app.run("printui.template", json!({"name": name})).unwrap();
            app.print.creation = None;
            app.run("printui.saveCreation", json!({"name": format!("{name} print")})).unwrap();
            let held = app.session.execute("creation.get", &json!({"id": app.print.creation.unwrap()})).unwrap();
            let path = dir.join(format!("{name}.png"));
            let params = json!({"document": held["document"], "ids": held["photos"], "path": path.to_string_lossy(), "dpi": 100});
            app.session.execute("print.render", &params).unwrap();
            std::fs::read(path).unwrap()
        };
        let typed = draw("Typed");
        assert!(draw("Old") == typed, "a template saved before");
        assert!(draw("Switched") != typed, "switched on");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_print_json_is_copied_before_it_is_replaced() {
        let dir = store_dir("lcc-print-damaged");
        let damaged: [&[u8]; 8] = [
            b"{not json",
            b"",
            b"[]",
            b"null",
            br#"{"settings": {"job": {"dpi": -5}}}"#,
            br#"{"userTemplates": {"Mine": 1}}"#,
            br#"{"templateFolders": [1]}"#,
            br#"{"version": 2}"#,
        ];
        let copy = |i: usize| dir.join(if i == 0 { "print-unread.json".to_string() } else { format!("print-unread-{}.json", i + 1) });
        for (i, bytes) in damaged.iter().enumerate() {
            std::fs::write(dir.join("print.json"), bytes).unwrap();
            let mut app = app_in(&dir);
            app.run("printui.set", json!({"settings": {"job": {"dpi": 200}}})).unwrap();
            assert_eq!(std::fs::read(copy(i)).unwrap(), *bytes, "{}", String::from_utf8_lossy(bytes));
            assert_eq!(read_json(&dir.join("print.json"))["settings"]["job"]["dpi"].as_f64(), Some(200.0));
        }
        // the same damage again is already copied
        std::fs::write(dir.join("print.json"), damaged[0]).unwrap();
        app_in(&dir).run("printui.set", json!({"settings": {"job": {"dpi": 200}}})).unwrap();
        assert!(!copy(damaged.len()).exists());
        // no copy can be made: the file stays as it is
        let dir2 = store_dir("lcc-print-no-copy");
        std::fs::write(dir2.join("print.json"), b"{not json").unwrap();
        for i in 1..=MAX_STORE_COPIES {
            let name = if i == 1 { "print-unread.json".to_string() } else { format!("print-unread-{i}.json") };
            std::fs::create_dir(dir2.join(name)).unwrap();
        }
        let mut app = app_in(&dir2);
        app.run("printui.set", json!({"settings": {"job": {"dpi": 200}}})).unwrap();
        assert_eq!(std::fs::read(dir2.join("print.json")).unwrap(), b"{not json");
        assert!(app.run("printui.state", json!({})).unwrap()["saveError"].is_string());
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(dir2);
    }

    /// A file that can't be read (not a plain file, or past the cap) is never written over.
    #[test]
    fn a_print_json_that_cannot_be_read_is_not_written() {
        let dir = store_dir("lcc-print-too-large");
        let path = dir.join("print.json");
        let size = |n: u64| std::fs::File::create(&path).unwrap().set_len(n).unwrap();
        size(MAX_STORE_BYTES);
        let mut at = app_in(&dir);
        ensure_loaded(&mut at);
        assert!(matches!(at.print.store.hold, Hold::CopyFirst(_)), "at the cap the file is read");
        size(MAX_STORE_BYTES + 1);
        let mut over = app_in(&dir);
        over.run("printui.set", json!({"settings": {"job": {"dpi": 200}}})).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), MAX_STORE_BYTES + 1);
        let st = over.run("printui.state", json!({})).unwrap();
        assert!(st["saveError"].is_string() && st["storeWarning"].is_string(), "{st}");

        // once it is out of the way there is nothing to lose, and saving resumes
        std::fs::remove_file(&path).unwrap();
        over.run("printui.set", json!({"settings": {"job": {"dpi": 201}}})).unwrap();
        assert_eq!(read_json(&path)["settings"]["job"]["dpi"].as_f64(), Some(201.0));
        assert!(over.run("printui.state", json!({})).unwrap()["saveError"].is_null());

        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let mut folder = app_in(&dir);
        folder.run("printui.set", json!({"settings": {"job": {"dpi": 200}}})).unwrap();
        assert!(matches!(folder.print.store.hold, Hold::Unreadable(_)));
        assert!(path.is_dir());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Every saved template is loaded and written back, however many; trusted certificates past the
    /// most used stay in the file.
    #[test]
    fn a_long_print_json_is_not_truncated() {
        for n in [MAX_CERTIFICATES - 1, MAX_CERTIFICATES, MAX_CERTIFICATES + 1] {
            let dir = store_dir("lcc-print-long");
            let fingerprint = vec!["AB"; 32].join(":");
            let certificates: Vec<Value> = (0..n).map(|i| json!({"printer": format!("long{i}:631"), "fingerprint": fingerprint})).collect();
            let templates: Vec<Value> = (0..n).map(|i| template_entry(&format!("T{i}"))).collect();
            let file = json!({"userTemplates": templates, "trustedCertificates": certificates});
            std::fs::write(dir.join("print.json"), file.to_string()).unwrap();
            let mut app = app_in(&dir);
            ensure_loaded(&mut app);
            assert_eq!(app.print.user_templates.len(), n);
            assert_eq!(app.print.trusted_certs.len(), n.min(MAX_CERTIFICATES));
            assert_eq!(app.print.store.problem.is_some(), n > MAX_CERTIFICATES, "{n}");
            app.run("printui.set", json!({"settings": {"job": {"dpi": 200}}})).unwrap();
            let now = read_json(&dir.join("print.json"));
            assert_eq!(now["userTemplates"].as_array().unwrap().len(), n);
            assert_eq!(now["trustedCertificates"].as_array().unwrap().len(), n);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn templates_that_share_a_name_are_told_apart_and_guides_persist() {
        let dir = store_dir("lcc-print-names");
        let names = ["Mine", "mine", "2×2 Cells", "Mine 2"];
        let file = json!({"userTemplates": names.map(template_entry)}).to_string();
        std::fs::write(dir.join("print.json"), &file).unwrap();
        let mut app = app_in(&dir);
        let st = app.run("printui.state", json!({})).unwrap();
        assert_eq!(st["userTemplates"], json!(["Mine", "mine 2", "2×2 Cells 2", "Mine 2 2"]));
        assert!(st["storeWarning"].as_str().is_some_and(|w| w.contains("renamed")), "{st}");
        assert!(!dir.join("print-unread.json").exists(), "opening writes nothing");

        for key in ["show", "rulers", "margins", "cells", "bleed"] {
            app.run("printui.guides", json!({ key: false })).unwrap();
        }
        app.run("printui.guides", json!({"dimensions": true})).unwrap();
        assert_eq!(std::fs::read(dir.join("print-unread.json")).unwrap(), file.as_bytes(), "the names as they were");
        let mut again = app_in(&dir);
        let g = again.run("printui.state", json!({})).unwrap()["guides"].clone();
        for (key, want) in [("show", false), ("rulers", false), ("margins", false), ("cells", false), ("bleed", false), ("dimensions", true)] {
            assert_eq!(g[key], want, "{key}: {g}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// However many templates share a name, the file is read: looking for a free name doesn't try every number again
    /// for each of them.
    #[test]
    fn a_file_of_templates_with_one_name_is_read() {
        let mut names = Names::default();
        for (given, got) in [("A", "A"), ("A 2", "A 2"), ("a", "a 3"), ("A", "A 4"), ("A 2", "A 2 2")] {
            assert_eq!(names.take(given), got);
        }
        let entry = json!({"name": "Same", "settings": {}});
        let mut pu = PrintUi::default();
        let unread = apply_stored(&mut pu, &json!({"userTemplates": vec![entry; 50_000]}));
        assert_eq!((pu.user_templates.len(), unread.renamed), (50_000, 49_999));
        assert_eq!(pu.user_templates.last().map(|t| t.name.as_str()), Some("Same 50000"));
    }

    /// A template that can't be read is still told of when another one is renamed.
    #[test]
    fn a_rename_does_not_hide_an_unread_template() {
        let dir = store_dir("lcc-print-rename-unread");
        let unreadable = json!({"name": "Broken"});
        let file = json!({"userTemplates": [template_entry("Mine"), template_entry("mine"), unreadable]}).to_string();
        std::fs::write(dir.join("print.json"), file).unwrap();
        let mut app = app_in(&dir);
        let st = app.run("printui.state", json!({})).unwrap();
        let warning = st["storeWarning"].as_str().unwrap_or_default();
        assert!(warning.contains("renamed") && warning.contains("left in print.json"), "{st}");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn demo_app() -> LccApp {
        LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default())
    }

    /// The Print module counts and previews the pages the job will have: a placed photo isn't dealt again.
    #[test]
    fn the_preview_does_not_deal_a_placed_photo_again() {
        let mut app = demo_app();
        // nothing selected: the job is everything shown
        app.session.selection.ids.clear();
        let shown = app.session.visible().to_vec();
        let cell = |x: f32, photo: Option<String>| {
            let mut c = lcc_layout::Cell::photo(lcc_layout::Rect::new(x, 36.0, 100.0, 100.0));
            c.as_photo_mut().unwrap().photo = photo;
            c
        };
        let placed = shown[0].0.to_string();
        let cells = vec![cell(36.0, Some(placed.clone())), cell(236.0, None)];
        app.print.settings.layout = LayoutStyle::CustomPackage { pages: vec![lcc_layout::PageLayout { cells, guides: Vec::new() }] };

        let dealt = shown.len() - 1;
        assert_eq!(job_size(&mut app).unwrap(), (dealt, shown.len()));
        let (doc, at, pages) = page_document(&mut app, dealt - 1).unwrap();
        assert_eq!((at, pages), (dealt - 1, dealt));
        let held: Vec<_> = doc.pages[0].photo_cells().filter_map(|c| c.photo.clone()).collect();
        assert_eq!(held, [placed, shown[dealt].0.to_string()]);
    }

    /// An argument of the wrong type is refused: none is replaced by the current value or the printer,
    /// the certificate or the file the caller didn't name.
    #[test]
    fn commands_refuse_wrong_arguments_and_change_nothing() {
        let mut app = demo_app();
        app.run("printui.template", json!({"name": "(2) 5×7"})).unwrap();
        app.print.printer_uri = "ipp://127.0.0.1:9/ipp/print".into();
        app.print.untrusted = Some(("127.0.0.1:9".into(), ["AB"; 32].join(":")));
        let before = (app.print.settings.clone(), app.print.printer_uri.clone(), app.print.cups_server.clone(), app.print.info_overlay);
        for (id, p, says) in [
            ("printui.page", json!({"page": "2"}), "page"),
            ("printui.page", json!({"delta": 1.5}), "delta"),
            ("printui.page", json!({"page": 1, "delta": true}), "delta"),
            ("printui.pageSetup", json!({"landscape": "yes"}), "landscape"),
            ("printui.pageSetup", json!({"paper": 4}), "paper"),
            ("printui.pageSetup", json!({"media": []}), "media"),
            ("printui.pageSetup", json!({"paper": "a4", "media": "iso_a5_148x210mm"}), "not both"),
            ("printui.pageSetup", json!({"paper": "napkin"}), "unknown paper"),
            ("printui.pageSetup", json!({"media": "bogus"}), "unknown printer paper"),
            ("printui.infoOverlay", json!({"on": "yes"}), "on"),
            ("printui.media", json!({"uri": 3}), "uri"),
            ("printui.trustCertificate", json!({"uri": 1}), "uri"),
            ("printui.trustCertificate", json!({"fingerprint": 5}), "fingerprint"),
            ("printui.printers", json!({"server": 3}), "server"),
            ("printui.printers", json!({"server": "  "}), "server"),
            ("printui.print", json!({"destination": "printer", "printer": 3}), "printer must be"),
            ("printui.print", json!({"destination": "pdf", "path": 3}), "path must be"),
            ("printui.cell", json!({"index": 0, "remove": "true"}), "remove"),
            ("printui.cell", json!({"index": 0, "remove": 1}), "remove"),
            ("printui.cell", json!({"remove": true}), "index"),
            ("printui.cell", json!({"remove": true, "w": 2, "h": 2}), "index"),
        ] {
            let e = app.run(id, p.clone()).map(|v| v.to_string()).expect_err(&format!("{id} {p}"));
            assert!(e.contains(says), "{id} {p}: {e}");
            let now = (app.print.settings.clone(), app.print.printer_uri.clone(), app.print.cups_server.clone(), app.print.info_overlay);
            assert_eq!(now, before, "{id} {p}");
        }
        assert!(app.print.trusted_certs.is_empty() && !app.print.busy);
    }

    #[test]
    fn a_refused_paper_leaves_the_page_as_it_was() {
        let mut app = demo_app();
        app.run("printui.set", json!({"settings": {"page": {"margins": {"top": 150, "right": 150, "bottom": 150, "left": 150}}}})).unwrap();
        let before = app.print.settings.clone();
        assert!(app.run("printui.pageSetup", json!({"paper": "business-card"})).is_err(), "the margins are wider than the paper");
        assert_eq!(app.print.settings, before);
        // the orientation is kept when none is named
        app.run("printui.pageSetup", json!({"paper": "tabloid", "landscape": true})).unwrap();
        app.run("printui.pageSetup", json!({"paper": "super-b"})).unwrap();
        let size = app.print.settings.page.size;
        assert_eq!((size.w, size.h), (19.0 * 72.0, 13.0 * 72.0));
    }

    #[test]
    fn preview_pages_stop_at_the_first_and_last() {
        let mut app = demo_app();
        let ids: Vec<u64> = app.session.catalog.photos().take(5).map(|p| p.id.0).collect();
        app.run("library.select", json!({"ids": ids, "active": ids[0]})).unwrap();
        app.run("printui.template", json!({"name": "2×2 Cells"})).unwrap();
        let go = |app: &mut LccApp, p: Value| app.run("printui.page", p.clone()).unwrap_or_else(|e| panic!("{p}: {e}"))["page"].as_u64();
        for (p, page) in [
            (json!({"page": 0}), 1),
            (json!({"page": 1}), 1),
            (json!({"page": 2}), 2),
            (json!({"page": 3}), 2),
            (json!({"page": i64::MAX}), 2),
            (json!({"page": -4}), 1),
            (json!({"delta": -1}), 1),
            (json!({"delta": 1}), 2),
            (json!({"delta": 1}), 2),
            (json!({"delta": i64::MAX}), 2),
            (json!({"delta": i64::MIN}), 1),
            (json!({}), 1),
        ] {
            assert_eq!(go(&mut app, p.clone()), Some(page), "{p}");
        }
        app.print.page = usize::MAX;
        assert_eq!(go(&mut app, json!({"delta": i64::MAX})), Some(2), "no overflow from a page past the end");
    }

    #[test]
    fn template_names_are_checked_and_matched_ignoring_case() {
        let mut app = demo_app();
        let save = |app: &mut LccApp, name: &str| app.run("printui.saveTemplate", json!({ "name": name })).map(|_| ());
        for bad in ["", "   ", "a\nb", "tab\there", "2×2 Cells", "fine art mat", &"x".repeat(MAX_TEMPLATE_NAME + 1)] {
            assert!(save(&mut app, bad).is_err(), "{bad:?}");
        }
        assert!(app.print.user_templates.is_empty());
        save(&mut app, &"é".repeat(MAX_TEMPLATE_NAME)).unwrap();
        save(&mut app, "Mine").unwrap();
        app.run("printui.set", json!({"settings": {"job": {"dpi": 200}}})).unwrap();
        // a taken name, in any case, is saved over only when asked to
        let replace = |app: &mut LccApp, name: &str| app.run("printui.saveTemplate", json!({"name": name, "replace": true})).map(|_| ());
        let refused = save(&mut app, " mine ").unwrap_err();
        assert!(refused.contains("already exists") && refused.contains("replace"), "{refused}");
        assert_ne!(app.print.user_templates[1].settings.job.dpi, 200.0);
        assert!(app.run("printui.saveTemplate", json!({"name": "Mine", "replace": "yes"})).is_err());
        replace(&mut app, " mine ").unwrap();
        let names: Vec<&str> = app.print.user_templates.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names.len(), 2, "{names:?}");
        assert_eq!((names[1], app.print.user_templates[1].settings.job.dpi), ("Mine", 200.0));
        assert_eq!(app.print.template.as_deref(), Some("Mine"));
        app.run("printui.template", json!({"name": "2×2 cells"})).unwrap();
        app.run("printui.template", json!({"name": "MINE"})).unwrap();
        assert_eq!((app.print.template.as_deref(), app.print.settings.job.dpi), (Some("Mine"), 200.0));
        app.run("printui.deleteTemplate", json!({"name": "mINE"})).unwrap();
        assert_eq!((app.print.user_templates.len(), app.print.template.as_deref()), (1, None));

        // the most kept, one under it, and replacing when full
        let one = app.print.user_templates[0].clone();
        app.print.user_templates = (0..MAX_USER_TEMPLATES - 1).map(|i| UserTemplate { name: format!("T{i}"), ..one.clone() }).collect();
        save(&mut app, "Last").unwrap();
        assert_eq!(app.print.user_templates.len(), MAX_USER_TEMPLATES);
        assert!(save(&mut app, "Too many").is_err());
        replace(&mut app, "t0").unwrap();
        assert_eq!(app.print.user_templates.len(), MAX_USER_TEMPLATES);
    }

    #[test]
    fn cell_counts_sizes_and_driver_values_are_held_at_their_limits() {
        let mut app = demo_app();
        let cell = |app: &mut LccApp, p: Value| app.run("printui.cell", p).map(|_| ());
        for name in ["Custom Centered", "(2) 5×7"] {
            app.run("printui.template", json!({ "name": name })).unwrap();
            let count = |app: &LccApp| match &app.print.settings.layout {
                LayoutStyle::CustomPackage { pages } => pages[0].cells.len(),
                LayoutStyle::PicturePackage(spec) => spec.cells.len(),
                LayoutStyle::SingleImage { .. } => 0,
            };
            while count(&app) < MAX_CELLS {
                cell(&mut app, json!({"w": 72, "h": 72, "unit": "pt"})).unwrap();
            }
            assert!(cell(&mut app, json!({"w": 72, "h": 72, "unit": "pt"})).is_err(), "{name}");
            assert_eq!(count(&app), MAX_CELLS);
            for (side, ok) in [(7.19, false), (7.2, true), (7.21, true), (2159.9, true), (2160.0, true), (2160.1, false)] {
                for key in ["w", "h"] {
                    let r = cell(&mut app, json!({"index": 0, key: side, "unit": "pt"}));
                    assert_eq!(r.is_ok(), ok, "{name} {key} {side}: {r:?}");
                }
            }
        }
        let driver = |app: &mut LccApp, p: Value| app.run("printui.driver", p).is_ok();
        assert!(driver(&mut app, json!({"mediaType": "m".repeat(255)})));
        assert!(!driver(&mut app, json!({"mediaType": "m".repeat(256)})));
        for (q, ok) in [(2, false), (3, true), (5, true), (6, false)] {
            assert_eq!(driver(&mut app, json!({ "printQuality": q })), ok, "{q}");
        }
    }

    #[test]
    fn commands_are_enabled_and_the_view_switches_toggle() {
        let mut app = demo_app();
        assert_eq!(enabled(&app, "printui.print"), Some(true));
        assert_eq!(enabled(&app, "printui.printOne"), Some(true));
        app.print.busy = true;
        assert_eq!((enabled(&app, "printui.print"), enabled(&app, "printui.printOne")), (Some(false), Some(false)));
        assert_eq!(enabled(&app, "printui.set"), Some(true));
        assert_eq!(enabled(&app, "library.select"), None);
        let empty = LccApp::new(lcc_engine::Session::new(), crate::Services::default());
        assert_eq!(enabled(&empty, "printui.print"), Some(false));

        let rulers = app.print.rulers;
        app.run("printui.toggleRulers", json!({})).unwrap();
        assert_eq!(app.print.rulers, !rulers);
        assert!(app.run("printui.trustOnFirstUse", json!({})).is_err());
        assert_eq!(app.run("printui.trustOnFirstUse", json!({"on": true})).unwrap()["trustOnFirstUse"], true);
        assert_eq!(app.run("printui.trustOnFirstUse", json!({"on": false})).unwrap()["trustOnFirstUse"], false);
    }

    /// Choosing another printer drops the paper sizes of the one before, also when it can't be read
    /// or when the earlier answer arrives late.
    #[test]
    fn a_printers_paper_is_never_shown_for_another() {
        use lcc_print::testprinter::{TestPrinter, TestPrinterConfig};
        assert!(!asks_over_ipp("Office Laser", true));
        assert!(asks_over_ipp("Office Laser", false) && asks_over_ipp("ipp://host/printers/a", true));
        let printer = TestPrinter::start(TestPrinterConfig::default()).unwrap();
        let gone = "ipp://127.0.0.1:1/ipp/print";
        let mut h = crate::headless::Headless::new(demo_app(), [1200.0, 800.0], 1.0);
        let wait = |h: &mut crate::headless::Headless, done: &dyn Fn(&LccApp) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !done(&h.app) && std::time::Instant::now() < deadline {
                h.step();
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(done(&h.app));
        };
        h.app.run("printui.media", json!({"uri": printer.uri()})).unwrap();
        wait(&mut h, &|a| !a.print.media.is_empty());
        h.app.run("printui.media", json!({"uri": gone})).unwrap();
        assert!(h.app.print.media.is_empty() && h.app.print.options.media_types.is_empty());

        // asked for one printer, then another before the first answer is taken
        h.app.run("printui.media", json!({"uri": printer.uri()})).unwrap();
        h.app.run("printui.media", json!({"uri": gone})).unwrap();
        for _ in 0..50 {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(h.app.print.printer_uri, gone);
        assert!(h.app.print.media.is_empty(), "{:?}", h.app.print.media.len());

        // Find Printers asks the server it is given, and keeps it
        let server = printer.uri().trim_start_matches("ipp://").split('/').next().unwrap().to_string();
        h.app.run("printui.printers", json!({ "server": server })).unwrap();
        wait(&mut h, &|a| !a.print.printers.is_empty());
        assert_eq!(h.app.print.cups_server, server);
    }

    #[test]
    fn length_text_is_read_and_written_strictly() {
        let cm = pt_per(Unit::Centimeters);
        for (text, pt) in [
            ("5\"", 360.0),
            (".5", 36.0),
            ("5.", 360.0),
            ("1,5", 108.0),
            // a comma is a decimal point, never a thousands separator
            ("1,000", 72.0),
            ("1cm", cm),
            ("1 cm", cm),
            ("  2 mm  ", cm / 5.0),
            ("0.0001", 0.0072),
        ] {
            let read = parse_len(text, Unit::Inches).unwrap_or_else(|| panic!("{text:?}"));
            assert!((read - pt).abs() < 1e-3, "{text:?} → {read}");
        }
        for bad in ["", "cm", "1e3", "1,000,5", "1.000,5", "１", "٥", "1 c m", "5''", "5 px", "-0.5", "0", "NaN", "inf"] {
            assert_eq!(parse_len(bad, Unit::Inches), None, "{bad:?}");
        }
        let mm = cm / 10.0;
        for (pt, unit, shown) in [
            (10.04, Unit::Points, "10"),
            (10.06, Unit::Points, "10.1"),
            (12.34 * mm, Unit::Millimeters, "12.3"),
            (1.234 * cm, Unit::Centimeters, "1.23"),
            (1.236 * 72.0, Unit::Inches, "1.24"),
            (720.0, Unit::Inches, "10"),
        ] {
            assert_eq!(fmt_num(pt, unit), shown);
        }
        for unit in [Unit::Inches, Unit::Centimeters, Unit::Millimeters, Unit::Points] {
            for pt in [MIN_CELL_PT, 72.0, 100.123, MAX_CELL_PT] {
                let back = parse_len(&fmt_num(pt, unit), unit).unwrap();
                assert!((back - pt).abs() <= 0.4, "{pt} in {unit:?} → {back}");
            }
        }
    }

    #[test]
    fn a_saved_print_opens_with_the_settings_it_was_saved_with() {
        let mut app = demo_app();
        app.run("printui.template", json!({"name": "(2) 5×7"})).unwrap();
        app.run("printui.set", json!({"settings": {"job": {"dpi": 200}, "options": {"pageNumbers": true}}})).unwrap();
        let saved = app.print.settings.clone();
        app.run("printui.saveCreation", json!({"name": "Round trip"})).unwrap();
        let id = app.print.creation.expect("the new Saved Print is the open one");
        app.run("printui.template", json!({"name": "2×2 Cells"})).unwrap();
        app.run("printui.openCreation", json!({ "id": id })).unwrap();
        assert_eq!(app.print.settings, saved);
    }

    #[test]
    fn info_overlay_toggles_persists_and_describes_the_page() {
        let dir = lcc_testkit::TempDir::new("lcc-print-info");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let open = || {
            let mut s = lcc_engine::Session::with_demo();
            s.remote.connections_path = Some(dir.join("connections.json"));
            LccApp::new(s, crate::Services::default())
        };
        let mut app = open();
        assert_eq!(crate::menubar::checked(&app, "printui.infoOverlay"), Some(false));
        app.run("printui.infoOverlay", json!({})).unwrap();
        assert_eq!(crate::menubar::checked(&app, "printui.infoOverlay"), Some(true));
        assert_eq!(app.run("printui.state", json!({})).unwrap()["infoOverlay"], true);
        app.run("printui.set", json!({"settings": {"job": {"dpi": 200}}})).unwrap();
        let mut again = open();
        assert_eq!(again.run("printui.state", json!({})).unwrap()["infoOverlay"], true, "kept in print.json for the next session");
        let rows: Vec<String> = info_rows(&app.print, lcc_layout::Size::new(612.0, 792.0), 1, 3).into_iter().map(|r| r.text).collect();
        assert!(rows.iter().any(|t| t.contains('2') && t.contains('3')), "page 2 of 3: {rows:?}");
        assert!(rows.iter().any(|t| t.contains("US Letter")), "{rows:?}");
        assert!(rows.iter().any(|t| t.ends_with("ppi")), "{rows:?}");
        app.run("printui.infoOverlay", json!({"on": false})).unwrap();
        assert!(!app.print.info_overlay);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_print_json_write_is_reported_and_retried() {
        let dir = lcc_testkit::TempDir::new("lcc-print-retry");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cfg = dir.join("cfg");
        std::fs::write(&cfg, b"").unwrap();
        let mut s = lcc_engine::Session::with_demo();
        s.remote.connections_path = Some(cfg.join("connections.json"));
        let mut app = LccApp::new(s, crate::Services::default());
        ensure_loaded(&mut app);
        app.print.settings.job.dpi = 200.0;
        for n in 1..=SAVE_ATTEMPTS {
            assert!(persist(&mut app).is_err());
            assert_eq!(app.print.save_failed.as_ref().map(|f| f.1), Some(n));
        }

        assert!(persist(&mut app).is_ok());
        assert_eq!(app.print.save_failed.as_ref().map(|f| f.1), Some(SAVE_ATTEMPTS));

        std::fs::remove_file(&cfg).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        app.print.settings.job.dpi = 300.0;
        assert!(persist(&mut app).is_ok());
        assert!(app.print.save_failed.is_none());
        assert!(cfg.join("print.json").is_file());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The Print module's JPEG page files (`creations::page_paths`, the one numbering every
    /// command shares): one page keeps the path; several number it before the extension, with a
    /// dot in a folder name or a missing extension not confusing it; and `write_checked` refuses
    /// the whole write when any of them is an original.
    #[test]
    fn jpeg_pages_are_numbered_before_the_extension_and_each_is_checked() {
        let names = |p: &str, n: usize| lcc_engine::creations::page_paths(p, n, 1, Some("jpg"));
        assert_eq!(names("out/Print.jpg", 1), ["out/Print.jpg"]);
        assert_eq!(names("out/Print.jpg", 2), ["out/Print-1.jpg", "out/Print-2.jpg"]);
        assert_eq!(names("Print.JPEG", 2), ["Print-1.JPEG", "Print-2.JPEG"]);
        assert_eq!(names("Print", 2), ["Print-1.jpg", "Print-2.jpg"], "no extension");
        assert_eq!(names("Print.", 2), ["Print-1.jpg", "Print-2.jpg"], "an empty extension");
        assert_eq!(names("/a.b/Print", 2), ["/a.b/Print-1.jpg", "/a.b/Print-2.jpg"], "a dot in a folder is not an extension");
        assert_eq!(names("C:\\a.b\\Print", 2), ["C:\\a.b\\Print-1.jpg", "C:\\a.b\\Print-2.jpg"]);
        assert_eq!(names("/x/.jpg", 2), ["/x/.jpg-1.jpg", "/x/.jpg-2.jpg"], "a leading dot is part of the name");
        assert!(names("Print.jpg", 0).is_empty());
        assert_eq!(names("a.b.c.jpg", 3).len(), 3);

        let dir = lcc_testkit::TempDir::new("lcc-print-jpeg-targets");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let orig = dir.join("Proof-2.jpg");
        std::fs::write(&orig, b"original").unwrap();
        let mut s = lcc_engine::Session::new();
        let photo = lcc_catalog::Photo::new(
            PhotoId(1),
            lcc_catalog::Source::File { path: orig.to_string_lossy().to_string() },
            "Proof-2.jpg",
            "JPEG",
            10,
            10,
            "2026-01-01",
        );
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let guard = s.original_guard();
        let named = |n: usize| names(&dir.join("Proof.jpg").to_string_lossy(), n);
        let written = std::sync::Mutex::new(Vec::<String>::new());
        let write = |p: &str, _: &[u8]| {
            written.lock().unwrap().push(p.to_string());
            Ok(())
        };
        let put = |paths: &[String]| {
            let files: Vec<(&str, &[u8])> = paths.iter().map(|p| (p.as_str(), b"page".as_slice())).collect();
            write_checked(&guard, &files, &write)
        };
        assert!(put(&named(1)).is_ok(), "one page is Proof.jpg");
        assert_eq!(written.lock().unwrap().len(), 1);
        written.lock().unwrap().clear();
        let e = put(&named(2)).unwrap_err();
        assert!(e.contains("Proof-2.jpg") && e.contains("original"), "{e}");
        assert!(written.lock().unwrap().is_empty(), "Proof-1.jpg is not written when Proof-2.jpg is refused");
        assert!(put(&[dir.join("Proof.xmp").to_string_lossy().to_string()]).is_ok(), "a name no original has");
        assert!(put(&[orig.to_string_lossy().to_string()]).is_err());
        assert!(put(&[]).is_ok());
        // a write that fails is the print's error
        assert_eq!(write_checked(&guard, &[("free.jpg", b"x")], &|_, _| Err("disk full".into())), Err("disk full".to_string()));
    }

    /// The check right before the files are written is a second gate, not a copy of the first: a
    /// name that was free when the print started (so `Session::check_write_target` let it through)
    /// can be a link to an original by the time the pages are rendered, and then nothing is
    /// written. Both outputs end in `write_checked`, which a PDF and a JPEG print share.
    #[cfg(unix)]
    #[test]
    fn a_name_that_becomes_a_link_to_an_original_during_the_print_is_refused_at_the_write() {
        let dir = lcc_testkit::TempDir::new("lcc-print-late-link");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let orig = dir.join("IMG_1.jpg");
        std::fs::write(&orig, b"original").unwrap();
        let mut s = lcc_engine::Session::new();
        let photo = lcc_catalog::Photo::new(
            PhotoId(1),
            lcc_catalog::Source::File { path: orig.to_string_lossy().to_string() },
            "IMG_1.jpg",
            "JPEG",
            10,
            10,
            "2026-01-01",
        );
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let (pdf, page_1, page_2) = (dir.join("Late.pdf"), dir.join("Late-1.jpg"), dir.join("Late-2.jpg"));
        let text = |p: &std::path::Path| p.to_string_lossy().to_string();
        for p in [&pdf, &page_1, &page_2] {
            assert!(s.check_write_target(&text(p)).is_ok(), "{p:?} is free when the print starts");
        }
        let guard = s.original_guard();
        // ...the print runs...
        std::os::unix::fs::symlink(&orig, &pdf).unwrap();
        std::os::unix::fs::symlink(&orig, &page_2).unwrap();
        let wrote = std::sync::Mutex::new(Vec::<String>::new());
        let write = |p: &str, _: &[u8]| {
            wrote.lock().unwrap().push(p.to_string());
            Ok(())
        };
        let e = write_checked(&guard, &[(&text(&pdf), b"%PDF-")], &write).unwrap_err();
        assert!(e.contains("original"), "{e}");
        let pages = [(text(&page_1), b"1".as_slice()), (text(&page_2), b"2".as_slice())];
        let files: Vec<(&str, &[u8])> = pages.iter().map(|(p, b)| (p.as_str(), *b)).collect();
        assert!(write_checked(&guard, &files, &write).unwrap_err().contains("original"));
        assert!(wrote.lock().unwrap().is_empty(), "no page is written when one is refused");
        assert_eq!(std::fs::read(&orig).unwrap(), b"original");
    }

    /// A JPEG print whose page files include an original is refused before anything is rendered or
    /// written, and the original is untouched.
    #[test]
    fn a_jpeg_print_never_numbers_a_page_onto_an_original() {
        let dir = lcc_testkit::TempDir::new("lcc-print-jpeg-original");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let orig = dir.join("Proof-2.jpg");
        std::fs::write(&orig, b"original").unwrap();
        let wrote = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = wrote.clone();
        let services = crate::Services {
            write_shared: Some(std::sync::Arc::new(move |path: &str, _: &[u8]| {
                log.lock().unwrap().push(path.to_string());
                Ok(())
            })),
            ..Default::default()
        };
        let mut session = lcc_engine::Session::with_demo();
        let ids: Vec<u64> = session.catalog.photos().take(5).map(|p| p.id.0).collect();
        let photo = lcc_catalog::Photo::new(
            PhotoId(9_000_001),
            lcc_catalog::Source::File { path: orig.to_string_lossy().to_string() },
            "Proof-2.jpg",
            "JPEG",
            10,
            10,
            "2026-01-01",
        );
        session.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        session.execute("library.select", &json!({"ids": ids, "active": ids[0]})).unwrap();
        let mut app = LccApp::new(session, services);
        app.run("printui.template", json!({"name": "2×2 Cells"})).unwrap();
        assert!(app.run("printui.state", json!({})).unwrap()["pages"].as_u64().unwrap() >= 2, "five photos on 2×2 pages");
        let target = dir.join("Proof.jpg").to_string_lossy().to_string();
        let e = app.run("printui.print", json!({"destination": "jpeg", "path": target})).unwrap_err();
        assert!(e.contains("Proof-2.jpg") && e.contains("original"), "{e}");
        assert!(!app.print.busy, "nothing started");
        assert!(wrote.lock().unwrap().is_empty(), "nothing written");
        assert_eq!(std::fs::read(&orig).unwrap(), b"original");
    }

    #[test]
    fn prints_a_contact_sheet_pdf_in_the_background() {
        use std::sync::{Arc, Mutex};
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let written = bytes.clone();
        let services = crate::Services {
            write_shared: Some(Arc::new(move |path: &str, data: &[u8]| {
                assert_eq!(path, "Print.pdf");
                *written.lock().unwrap() = data.to_vec();
                Ok(())
            })),
            ..Default::default()
        };
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), services);
        app.run("module.print", json!({})).unwrap();
        app.run("printui.template", json!({"name": "2×2 Cells"})).unwrap();
        let st = app.run("printui.set", json!({"settings": {"options": {"pageNumbers": true}, "job": {"dpi": 72}}})).unwrap();
        assert!(st["pages"].as_u64().unwrap() >= 1);
        assert!(app.run("printui.set", json!({"settings": {"job": {"dpi": -5}}})).is_err());
        assert!(app.run("printui.template", json!({"name": "nope"})).is_err());
        app.run("printui.print", json!({"path": "Print.pdf"})).unwrap();
        let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while h.app.print.busy && std::time::Instant::now() < deadline {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!h.app.print.busy, "print did not finish");
        let last = h.app.print.last.clone().unwrap();
        assert!(last.get("error").is_none(), "{last}");
        assert!(bytes.lock().unwrap().starts_with(b"%PDF-"));

        assert!(h.app.run("printui.print", json!({"destination": "printer"})).is_err());
    }

    #[test]
    fn printer_profile_is_checked_and_a_colour_managed_16_bit_pdf_prints() {
        use std::sync::{Arc, Mutex};
        let dir = lcc_testkit::TempDir::new("print-profile");
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let written = bytes.clone();
        let services = crate::Services {
            write_shared: Some(Arc::new(move |_: &str, data: &[u8]| {
                *written.lock().unwrap() = data.to_vec();
                Ok(())
            })),
            ..Default::default()
        };
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), services);
        app.run("module.print", json!({})).unwrap();
        assert!(app.run("printui.profile", json!({"path": "/nonexistent/printer.icc"})).is_err());
        assert!(app.print.settings.job.color.profile.is_none());
        std::fs::create_dir_all(&dir).unwrap();
        let icc = dir.join("printer.icc");
        std::fs::write(&icc, lcc_codecs::icc::write_named(lcc_codecs::space::NamedSpace::AdobeRgb)).unwrap();
        app.run("printui.profile", json!({"path": icc.to_string_lossy()})).unwrap();
        assert!(app.print.settings.job.color.profile.is_some());
        app.run(
            "printui.set",
            json!({"settings": {"job": {"dpi": 72, "color": {"intent": "relative", "adjust": true, "brightness": 20, "bit16": true}}}}),
        )
        .unwrap();

        app.run("printui.printOne", json!({"path": "Print.pdf"})).unwrap();
        let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);

        while (h.app.print.busy || h.app.print.last.is_none()) && std::time::Instant::now() < deadline {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let last = h.app.print.last.clone().expect("the print job reported within 600 s");
        assert!(last.get("error").is_none(), "{last}");
        let pdf = bytes.lock().unwrap().clone();
        let has = |needle: &[u8]| pdf.windows(needle.len()).any(|w| w == needle);
        assert!(has(b"/ICCBased") && has(b"/OutputIntents") && has(b"/BitsPerComponent 16"));
        h.app.run("printui.profile", json!({"path": null})).unwrap();
        assert!(h.app.print.settings.job.color.profile.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prints_to_a_virtual_ipp_printer_with_its_paper_margins_and_copies() {
        use lcc_print::testprinter::{TestPrinter, TestPrinterConfig};
        let printer = TestPrinter::start(TestPrinterConfig::default()).unwrap();
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        app.run("module.print", json!({})).unwrap();
        app.run("printui.template", json!({"name": "2×2 Cells"})).unwrap();
        app.run(
            "printui.set",
            json!({"settings": {"page": {"margins": {"top": 0, "right": 0, "bottom": 0, "left": 0}}, "job": {"dpi": 72, "copies": 2}}}),
        )
        .unwrap();
        app.run("printui.media", json!({"uri": printer.uri()})).unwrap();
        let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
        let wait = |h: &mut crate::headless::Headless, done: &dyn Fn(&LccApp) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !done(&h.app) && std::time::Instant::now() < deadline {
                h.step();
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        wait(&mut h, &|a| !a.print.media.is_empty());
        h.app.run("printui.pageSetup", json!({"media": "iso_a4_210x297mm", "landscape": false})).unwrap();
        let m = h.app.print.settings.page.margins;
        assert!((m.top - 14.17).abs() < 0.1 && (m.left - 8.5).abs() < 0.1, "{m:?}");
        h.app.run("printui.print", json!({"destination": "printer", "printer": printer.uri()})).unwrap();
        wait(&mut h, &|a| !a.print.busy);
        let last = h.app.print.last.clone().unwrap();
        assert_eq!(last["state"], "completed", "{last}");
        assert_eq!(last["copies"], 2);
        let jobs = printer.jobs();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].copies, 2);
        assert!(jobs[0].document.starts_with(b"%PDF-"));
    }

    #[test]
    fn printer_options_are_offered_drawn_and_sent() {
        use lcc_print::testprinter::{TestPrinter, TestPrinterConfig};
        let printer = TestPrinter::start(TestPrinterConfig::default()).unwrap();
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        app.run("module.print", json!({})).unwrap();
        app.run("printui.template", json!({"name": "2×2 Cells"})).unwrap();
        app.run("printui.set", json!({"settings": {"destination": "printer", "job": {"dpi": 72}}})).unwrap();
        app.run("printui.media", json!({"uri": printer.uri()})).unwrap();
        let mut h = crate::headless::Headless::new(app, [1400.0, 1000.0], 1.0);
        let wait = |h: &mut crate::headless::Headless, done: &dyn Fn(&LccApp) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !done(&h.app) && std::time::Instant::now() < deadline {
                h.step();
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        wait(&mut h, &|a| !a.print.options.media_types.is_empty());
        let st = h.app.run("printui.state", json!({})).unwrap();
        assert_eq!(st["printerOptions"]["mediaTypeDefault"], "stationery", "{st}");
        assert_eq!(st["printerOptions"]["qualities"], json!([4, 3, 5]));
        h.step();
        h.step();
        for w in ["print:driver:mediaType", "print:driver:mediaSource", "print:driver:sides", "print:driver:printQuality"] {
            assert!(h.app.widgets.iter().any(|(id, _)| id == w), "{w} is drawn");
        }
        assert!(h.app.run("printui.driver", json!({"sides": "two sided"})).is_err());
        assert!(h.app.run("printui.driver", json!({"printQuality": 9})).is_err());
        h.app
            .run("printui.driver", json!({"mediaType": "photographic-matte", "mediaSource": "photo", "printQuality": "high", "sides": null}))
            .unwrap();
        assert_eq!(h.app.print.settings.job.driver.print_quality, Some(5));
        h.app.run("printui.print", json!({"printer": printer.uri()})).unwrap();
        wait(&mut h, &|a| !a.print.busy);
        let j = &printer.jobs()[0];
        assert_eq!(
            (j.media_type.as_deref(), j.media_source.as_deref(), j.print_quality, j.sides.as_deref()),
            (Some("photographic-matte"), Some("photo"), Some(5), None)
        );

        assert!(h.app.run("printui.trustCertificate", json!({"uri": "ipps://printer.local/ipp/print", "fingerprint": "zz"})).is_err());
        h.app.run("printui.trustCertificate", json!({"uri": "ipps://printer.local/ipp/print", "fingerprint": "AB".repeat(32)})).unwrap();
        let stored = stored_json(&h.app.print);
        let trusted = stored["trustedCertificates"].as_array().unwrap();
        assert!(trusted.iter().any(|c| c["printer"] == "printer.local:631"), "{trusted:?}");
    }
}
