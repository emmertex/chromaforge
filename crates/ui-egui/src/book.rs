use crate::json_ext::JsonExt as _;
use crate::widgets::FollowFocus as _;
#[cfg(not(target_arch = "wasm32"))]
use lcc_engine::creations::JobOutput;
#[cfg(not(target_arch = "wasm32"))]
use lcc_engine::job_memory::JobBudget;

use crate::CommandError;
use crate::popup_typeahead::PopupItems;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Mutex;

use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, UiBuilder, pos2, vec2};
use lcc_book::{Book, CellContent, PageRef};
use lcc_catalog::PhotoId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::LccApp;
use crate::module::{Edge, Module, ModuleId, ModuleKey, PanelId};
use crate::theme::Tokens;
use crate::widgets::register;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BookView {
    #[default]
    Multi,

    Spread,

    Single,

    Zoomed,
}

impl BookView {
    pub const ALL: [BookView; 4] = [BookView::Multi, BookView::Spread, BookView::Single, BookView::Zoomed];
    fn key(self) -> &'static str {
        match self {
            BookView::Multi => "multi",
            BookView::Spread => "spread",
            BookView::Single => "single",
            BookView::Zoomed => "zoomed",
        }
    }
    fn label(self) -> &'static str {
        match self {
            BookView::Multi => "Multi-Page",
            BookView::Spread => "Spread",
            BookView::Single => "Single Page",
            BookView::Zoomed => "Zoomed Page",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TypeTarget {
    #[default]
    Cell,
    PhotoText,
    PageText,
    Numbers,
}

impl TypeTarget {
    fn key(self) -> &'static str {
        match self {
            TypeTarget::Cell => "cell",
            TypeTarget::PhotoText => "photoText",
            TypeTarget::PageText => "pageText",
            TypeTarget::Numbers => "numbers",
        }
    }
    fn label(self) -> &'static str {
        match self {
            TypeTarget::Cell => "Text Cell",
            TypeTarget::PhotoText => "Photo Text",
            TypeTarget::PageText => "Page Text",
            TypeTarget::Numbers => "Page Numbers",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BookUi {
    pub book: Book,
    pub view: BookView,
    pub current: PageRef,

    pub cell: Option<usize>,

    pub preset: String,

    pub thumb: f32,
    pub type_target: TypeTarget,

    pub save_name: String,

    pub header_bar: bool,

    pub info_overlay: bool,

    pub creation: Option<u64>,

    #[serde(skip)]
    pub kern_caret: Option<(TypeTarget, u32)>,

    #[serde(skip)]
    pub undo: Vec<Book>,
    #[serde(skip)]
    pub redo: Vec<Book>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BookPrefs {
    pub zoom_to_fill: bool,

    pub autofill: bool,

    pub filler_text: bool,

    pub caption_safe_area: bool,
}

impl Default for BookPrefs {
    fn default() -> Self {
        BookPrefs { zoom_to_fill: true, autofill: false, filler_text: true, caption_safe_area: true }
    }
}

impl BookPrefs {
    fn apply(self, book: &mut Book) {
        book.guides.filler_text = self.filler_text;
        book.guides.text_safe = self.caption_safe_area;
        let pages = [&mut book.front, &mut book.back].into_iter().chain(book.pages.iter_mut());
        for cell in pages.flat_map(|p| p.cells.iter_mut()) {
            if let CellContent::Photo { fill, .. } = &mut cell.content {
                *fill = self.zoom_to_fill;
            }
        }
    }
}

const UNDO_LIMIT: usize = 100;

impl Default for BookUi {
    fn default() -> Self {
        BookUi {
            book: Book::default(),
            view: BookView::Multi,
            current: PageRef::Page(0),
            cell: None,
            preset: "One Photo Per Page".into(),
            thumb: 150.0,
            type_target: TypeTarget::Cell,
            save_name: String::new(),
            header_bar: false,
            info_overlay: false,
            creation: None,
            kern_caret: None,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }
}

pub struct BookModule;

pub static BOOK: BookModule = BookModule;

impl Module for BookModule {
    fn id(&self) -> ModuleId {
        ModuleId::Book
    }

    fn left_panels(&self) -> &'static [PanelId] {
        crate::module::BOOK_LEFT
    }
    fn right_panels(&self) -> &'static [PanelId] {
        crate::module::BOOK_RIGHT
    }
    // `center` places both columns itself
    fn own_sides(&self) -> bool {
        true
    }
    fn toolbar(&self, _ui: &mut egui::Ui, _app: &mut LccApp) {}
    fn center(&self, ui: &mut egui::Ui, app: &mut LccApp) {
        center(ui, app);
    }
    fn keymap(&self) -> &'static [ModuleKey] {
        BOOK_KEYS
    }
    fn command_prefixes(&self) -> &'static [&'static str] {
        &["book."]
    }
}

pub const BOOK_KEYS: &[ModuleKey] =
    &[("Cmd+Shift+B", "book.addPage", "{}"), ("Cmd+Z", "book.undo", "{}"), ("Cmd+Shift+Z", "book.redo", "{}"), crate::help_overlay::KEY];

pub fn is_book_command(id: &str) -> bool {
    id.starts_with("book.")
}

fn current_status() -> &'static Mutex<ExportStatus> {
    static S: std::sync::OnceLock<Mutex<ExportStatus>> = std::sync::OnceLock::new();
    S.get_or_init(|| Mutex::new(ExportStatus::default()))
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportStatus {
    pub running: bool,
    pub done: usize,
    pub total: usize,
    pub result: Option<Result<Vec<String>, String>>,
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn test_gate() -> &'static std::sync::Mutex<()> {
    static GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    &GATE
}

fn with_status<T>(f: impl FnOnce(&mut ExportStatus) -> T) -> T {
    let mut g = current_status().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut g)
}

const PAGE_OPS: &[&str] =
    &["book.cell", "book.text", "book.photoText", "book.pageText", "book.type", "book.place", "book.template", "book.removePage"];

/// The book commands the editor answers itself ([`run`] and `export_command`); every other `book.` command is an op of
/// the book crate (`lcc_book::ops::OPS`). Both are listed in `module::SHELL_COMMANDS` for the menus and the control
/// channel, and a test holds the three together.
#[cfg(test)]
const UI_COMMANDS: &[&str] = &[
    "book.preferences",
    "book.toggleGuides",
    "book.refreshCaptions",
    "book.view",
    "book.go",
    "book.headerBar",
    "book.infoOverlay",
    "book.select",
    "book.undo",
    "book.redo",
    "book.exportStatus",
    "book.export",
    "book.save",
    "book.open",
    "book.saved",
    "book.deleteSaved",
];

fn page_json(r: PageRef) -> Value {
    match r {
        PageRef::Front => json!("front"),
        PageRef::Back => json!("back"),
        PageRef::Page(i) => json!(i + 1),
    }
}

pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Result<Value, String> {
    let st = &mut app.ui.book;
    match id {
        "book.view" => {
            let m = p.get("mode").and_then(Value::as_str).ok_or("missing mode (multi|spread|single|zoomed)")?;
            st.view = BookView::ALL.into_iter().find(|v| v.key().eq_ignore_ascii_case(m)).ok_or_else(|| format!("unknown view: {m}"))?;
            Ok(json!({"view": st.view}))
        }
        "book.headerBar" | "book.infoOverlay" => {
            let flag = if id == "book.headerBar" { &mut st.header_bar } else { &mut st.info_overlay };
            *flag = p.get("on").and_then(Value::as_bool).unwrap_or(!*flag);
            Ok(json!({"headerBar": st.header_bar, "infoOverlay": st.info_overlay}))
        }
        "book.go" => {
            let r = match (p.get("page"), p.get("delta").and_then(Value::as_i64)) {
                (Some(v), _) => PageRef::parse(v).ok_or_else(|| format!("invalid page: {v}"))?,
                (None, Some(d)) => {
                    let all = st.book.all_pages();
                    let at = all.iter().position(|r| *r == st.current).unwrap_or(0);
                    let last = i64::try_from(all.len()).unwrap_or(1).saturating_sub(1);
                    let to = i64::try_from(at).unwrap_or(0).saturating_add(d).clamp(0, last.max(0));
                    usize::try_from(to).ok().and_then(|i| all.get(i).copied()).ok_or("the book has no pages")?
                }
                (None, None) => return Err("missing page (or delta)".into()),
            };
            st.book.page(r).ok_or_else(|| format!("no {}", r.label()))?;
            st.current = r;
            st.cell = None;
            Ok(json!({"page": page_json(r)}))
        }
        "book.toggleGuides" => {
            let show = !st.book.guides.show;
            run_op(app, "book.guides", &json!({"show": show}))
        }
        "book.refreshCaptions" => {
            let n = with_text(|c| std::mem::take(&mut c.tex).len());
            Ok(json!({"cleared": n}))
        }
        "book.select" => {
            if let Some(v) = p.get("page") {
                let r = PageRef::parse(v).ok_or_else(|| format!("invalid page: {v}"))?;
                st.book.page(r).ok_or_else(|| format!("no {}", r.label()))?;
                st.current = r;
            }
            let cell = p.get("cell").and_then(Value::as_u64).and_then(|c| usize::try_from(c).ok());
            if let Some(c) = cell
                && st.book.page(st.current).is_none_or(|pg| c >= pg.cells.len())
            {
                return Err(format!("no cell {c}"));
            }
            st.cell = cell;
            if let Some(c) = cell.and_then(|c| st.book.page(st.current).and_then(|pg| pg.cells.get(c))) {
                st.type_target = if c.is_photo() { TypeTarget::PhotoText } else { TypeTarget::Cell };
            }
            Ok(json!({"page": page_json(st.current), "cell": st.cell}))
        }
        "book.undo" | "book.redo" => {
            let (from, to) = if id == "book.undo" { (&mut st.undo, &mut st.redo) } else { (&mut st.redo, &mut st.undo) };
            let b = from.pop().ok_or(if id == "book.undo" { "nothing to undo in the book" } else { "nothing to redo in the book" })?;
            to.push(std::mem::replace(&mut st.book, b));
            if st.book.page(st.current).is_none() {
                st.current = st.book.all_pages().first().copied().unwrap_or(PageRef::Page(0));
            }
            st.cell = st.cell.filter(|c| st.book.page(st.current).is_some_and(|p| *c < p.cells.len()));
            Ok(json!({"undo": st.undo.len(), "redo": st.redo.len()}))
        }
        "book.exportStatus" => Ok(serde_json::to_value(with_status(|s| s.clone())).unwrap_or(Value::Null)),
        "book.save" | "book.open" | "book.saved" | "book.deleteSaved" => saved(app, id, p),

        "book.preferences" => {
            let prefs = &mut app.ui.book_prefs;
            let flag = |k: &str, cur: bool| p.get(k).and_then(Value::as_bool).unwrap_or(cur);
            prefs.zoom_to_fill = flag("zoomToFill", prefs.zoom_to_fill);
            prefs.autofill = flag("autofill", prefs.autofill);
            prefs.filler_text = flag("fillerText", prefs.filler_text);
            prefs.caption_safe_area = flag("captionSafeArea", prefs.caption_safe_area);
            Ok(serde_json::to_value(*prefs).unwrap_or(Value::Null))
        }

        "book.new" => {
            let prefs = app.ui.book_prefs;
            let r = run_op(app, id, p)?;

            if prefs.autofill && !app.session.visible_cloned().is_empty() {
                run(app, "book.autoLayout", &json!({}))?;
            }
            prefs.apply(&mut app.ui.book.book);
            Ok(r)
        }
        "book.autoLayout" if p.get("photos").is_none() => {
            let mut ids = app.session.selected();
            if ids.len() < 2 {
                ids = app.session.visible_cloned();
            }
            ids.truncate(2000);
            let mut q = p.clone();
            *q.field_mut("photos") = json!(ids.iter().map(|i| i.0.to_string()).collect::<Vec<_>>());
            if q.get("preset").is_none() {
                *q.field_mut("preset") = json!(app.ui.book.preset);
            }
            run_op(app, id, &q)
        }
        _ => {
            let q = complete_params(&app.ui.book, id, p);
            run_op(app, id, &q)
        }
    }
}

/// The params the crate's op receives: a command that names a page and is given none runs on the editor's current
/// page, and its selected cell goes along only to the ops that take a cell (`lcc_book::ops::OPS` names each op's
/// parameters, so a new op needs no list here); `book.addPage` adds after the current page. Anything the caller
/// gave is kept as it is, and a value that is not an object reaches the op to be refused there.
fn complete_params(st: &BookUi, id: &str, p: &Value) -> Value {
    let mut q = match p {
        Value::Null => json!({}),
        other => other.clone(),
    };
    if !q.is_object() {
        return q;
    }
    if PAGE_OPS.contains(&id) && q.get("page").is_none() && !(id == "book.type" && q.get("target").and_then(Value::as_str) == Some("numbers")) {
        *q.field_mut("page") = page_json(st.current);
        if q.get("cell").is_none()
            && takes_cell(id)
            && let Some(c) = st.cell
        {
            *q.field_mut("cell") = json!(c);
        }
    }
    if id == "book.addPage"
        && q.get("after").is_none()
        && let PageRef::Page(_) = st.current
    {
        *q.field_mut("after") = page_json(st.current);
    }
    q
}

/// Whether the op `id` has a `cell` parameter.
fn takes_cell(id: &str) -> bool {
    lcc_book::ops::OPS.iter().any(|o| o.0 == id && o.3.contains(&"cell"))
}

fn run_op(app: &mut LccApp, id: &str, p: &Value) -> Result<Value, String> {
    if !lcc_book::ops::OPS.iter().any(|o| o.0 == id) {
        return Err(format!("unknown command: {id}"));
    }
    let st = &mut app.ui.book;
    let before = st.book.clone();
    let r = lcc_book::ops::apply(&mut st.book, id, p).map_err(|e| e.to_string())?;
    if st.book != before {
        st.undo.push(before);
        if st.undo.len() > UNDO_LIMIT {
            st.undo.remove(0);
        }
        st.redo.clear();
    }
    match id {
        "book.addPage" => {
            if let Some(n) = r.get("page").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok()) {
                st.current = PageRef::Page(n.saturating_sub(1));
                st.cell = None;
            }
        }
        "book.autoLayout" | "book.new" | "book.clearLayout" | "book.removePage" | "book.template" | "book.settings" => {
            if st.book.page(st.current).is_none() {
                st.current = st.book.all_pages().first().copied().unwrap_or(PageRef::Page(0));
            }
            if st.cell.is_some_and(|c| st.book.page(st.current).is_none_or(|p| c >= p.cells.len())) {
                st.cell = None;
            }
        }
        _ => {}
    }
    Ok(r)
}

fn books_dir() -> Option<std::path::PathBuf> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        lcc_engine::config::config_dir().map(|d| d.join("books"))
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

/// The file name a saved book is kept under: the app's one rule for every name it makes
/// ([`lcc_engine::rename::portable_name`]: separators and the characters Windows forbids become `_`, a device name
/// is kept off, dots and spaces at the ends go), cut to leave room for what is added after it. `None` when nothing
/// is left. Two names that differ only in such characters can still become one (`a:b` and `a|b`): saving refuses a
/// second collection of a name that is already taken ([`saved_in`]).
fn safe_name(n: &str) -> Option<String> {
    let s = lcc_engine::rename::portable_name(n, '_');
    let (s, _cut) = lcc_engine::rename::cap_name_bytes(s, lcc_engine::rename::MAX_NAME_BYTES - lcc_engine::rename::NAME_SPARE_BYTES);
    (!s.is_empty()).then_some(s)
}

pub fn saved_books() -> Vec<String> {
    let Some(dir) = books_dir() else { return Vec::new() };
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok()).filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".json")).map(str::to_string)).collect()
        })
        .unwrap_or_default();
    v.sort_by_cached_key(|s| lcc_catalog::names::name_key(s));
    v
}

/// What opening a saved book lost or put aside, for the person to be told (and a script to read: the reply carries it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum OpenNotice {
    /// The book's own file could not be used (`why`); the collection's copy was opened and may lack text and settings.
    FileUnusable { why: String },
    /// The book's own file is another book, or an older one, than its collection; the collection's copy was opened
    /// (`lossy`: rebuilt from its cells, so captions, page text and some settings are missing).
    FileDiffers { lossy: bool },
    /// There is no book file; the collection's layout was read back as a book and lost what its cells cannot say.
    Rebuilt,
}

impl OpenNotice {
    /// The sentence for `name`.
    pub fn text(&self, name: &str) -> String {
        match self {
            OpenNotice::FileUnusable { why } => crate::i18n::tr_format!(
                "The book file for “{name}” could not be used ({why}), so it was opened from its collection. Some text and settings may be missing.",
                name = name,
                why = why
            )
            .to_string(),
            OpenNotice::FileDiffers { lossy: false } => crate::i18n::tr_format!(
                "The book file for “{name}” does not match its collection, so it was opened from the collection.",
                name = name
            )
            .to_string(),
            OpenNotice::FileDiffers { lossy: true } | OpenNotice::Rebuilt => crate::i18n::tr_format!(
                "“{name}” was rebuilt from its collection's layout. Captions, page text and some settings are missing.",
                name = name
            )
            .to_string(),
        }
    }
}

/// Opens the book of a collection (`doc` is its layout, `file` its own book file): the file when it reads and is this
/// collection's book, else the collection's layout, with the notice that says why. A file from a newer build is an
/// error (saving the layout copy over it would lose what that build knows), never a quiet fall back.
///
/// The file is this collection's book when the layout it makes is the collection's layout. A collection saved
/// without the book inside (an older build) cannot say, and keeps its file as before.
fn open_collection(file: lcc_book::layoutdoc::SidecarText<'_>, doc: &lcc_layout::Document, name: &str) -> Result<(Book, Option<OpenNotice>), String> {
    use lcc_book::layoutdoc::{Fidelity, Source};
    let opened = lcc_book::layoutdoc::open_saved(file, doc, name).map_err(|e| format!("{name}: {e}"))?;
    match opened.source {
        Source::File => {
            if let Ok(layout) = lcc_book::layoutdoc::restore(doc, name)
                && layout.fidelity != Fidelity::Guessed
            {
                let made = lcc_book::layoutdoc::to_layout(&opened.book);
                if made.page != doc.page || made.pages != doc.pages {
                    let lossy = layout.fidelity != Fidelity::Exact;
                    return Ok((layout.book, Some(OpenNotice::FileDiffers { lossy })));
                }
            }
            Ok((opened.book, None))
        }
        Source::Layout(fidelity) => {
            let notice = match (opened.file_problem, fidelity) {
                (Some(why), _) => Some(OpenNotice::FileUnusable { why }),
                (None, Fidelity::Exact) => None,
                (None, _) => Some(OpenNotice::Rebuilt),
            };
            Ok((opened.book, notice))
        }
    }
}

/// The book file `{name}.json` of `dir`, as [`open_collection`] takes it.
fn read_book_file(dir: &std::path::Path, name: &str) -> Result<String, std::io::Error> {
    let Some(f) = safe_name(name) else { return Err(std::io::Error::from(std::io::ErrorKind::NotFound)) };
    std::fs::read_to_string(dir.join(format!("{f}.json")))
}

/// The saved books (collections of kind book) as `(id, name)`.
fn book_collections(app: &LccApp) -> Vec<(u64, String)> {
    lcc_engine::creations::creations_of(&app.session, Some(lcc_layout::CreationKind::Book)).into_iter().map(|c| (c.id.0, c.name)).collect()
}

fn saved(app: &mut LccApp, id: &str, p: &Value) -> Result<Value, String> {
    let dir = books_dir().ok_or("saved books need a settings folder")?;
    saved_in(&dir, app, id, p)
}

/// The saved-book commands over the folder `dir` that holds the book files.
///
/// A saved book is two things: a collection in the catalog (its layout, which carries the whole book) and the file
/// `{name}.json` in `dir`, joined by the name. The collection is written first and the file after, so a file that
/// fails leaves a saved collection and says so; and a second collection is never made under a name that is taken
/// (what the first one's file would be replaced by).
fn saved_in(dir: &std::path::Path, app: &mut LccApp, id: &str, p: &Value) -> Result<Value, String> {
    let name = |app: &LccApp| -> Result<String, String> {
        let n = p.get("name").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| app.ui.book.book.name.clone());
        safe_name(&n).ok_or_else(|| "a saved book needs a name".to_string())
    };
    match id {
        "book.saved" => Ok(json!(saved_books())),
        "book.save" => {
            let n = name(app)?;
            let bound = app.ui.book.creation;
            // one collection to a name: this book is the one that holds it, or the name is free
            if let Some((_, taken)) =
                book_collections(app).into_iter().find(|(c, name)| Some(*c) != bound && safe_name(name).as_deref() == Some(n.as_str()))
            {
                return Err(format!(
                    "a saved book named “{taken}” already exists; open it to change it, or give this book another name (saving would replace its file)"
                ));
            }
            let doc = lcc_book::layoutdoc::to_layout(&app.ui.book.book);
            let document = serde_json::to_value(&doc).map_err(|e| e.to_string())?;
            let existing = bound.filter(|c| app.session.catalog.album(lcc_catalog::AlbumId(*c)).is_some_and(|a| a.creation.is_some() && a.name == n));
            let creation = match existing {
                Some(c) => app.run("creation.update", json!({"id": c, "document": document})).map(|_| c)?,
                None => app
                    .run("creation.save", json!({"kind": "book", "name": n, "document": document}))?
                    .get("id")
                    .and_then(Value::as_u64)
                    .ok_or("the collection was not saved")?,
            };
            app.ui.book.creation = Some(creation);
            let mut b = app.ui.book.book.clone();
            b.name = n.clone();
            let text = b.to_json().map_err(|e| e.to_string())?;
            let path = dir.join(format!("{n}.json"));
            // the file is written whole or not at all, and a failure says the collection is saved
            let wrote = std::fs::create_dir_all(dir)
                .map_err(|e| format!("{}: {e}", dir.display()))
                .and_then(|()| lcc_catalog::safe_file::write_atomic(&path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display())));
            if let Err(why) = wrote {
                return Err(format!("the book was saved as a collection, but its book file was not written ({why}); save again once that is fixed"));
            }
            app.ui.book.book.name = n.clone();
            Ok(json!({"saved": n, "path": path.to_string_lossy(), "creation": creation}))
        }
        "book.open" if p.get("id").is_some() => {
            let c = p.get("id").and_then(Value::as_u64).ok_or("id must be a collection id")?;
            let r = app.run("creation.get", json!({"id": c}))?;
            if r.get("kind").and_then(Value::as_str) != Some("book") {
                return Err("that collection is not a saved book".into());
            }
            let n = r.get("name").and_then(Value::as_str).unwrap_or("Book").to_string();
            let doc = lcc_layout::Document::from_json(&r.get("document").map(Value::to_string).unwrap_or_default()).map_err(|e| e.to_string())?;
            use lcc_book::layoutdoc::SidecarText;
            let file = read_book_file(dir, &n);
            let (b, notice) = match &file {
                Ok(text) => open_collection(SidecarText::Text(text), &doc, &n)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => open_collection(SidecarText::Missing, &doc, &n)?,
                Err(e) => open_collection(SidecarText::Unreadable(&e.to_string()), &doc, &n)?,
            };
            let st = &mut app.ui.book;
            st.undo.push(std::mem::replace(&mut st.book, b));
            st.creation = Some(c);
            st.current = st.book.all_pages().first().copied().unwrap_or(PageRef::Page(0));
            st.cell = None;
            Ok(json!({"opened": n, "pages": st.book.pages.len(), "creation": c, "notice": notice}))
        }
        "book.open" => {
            let n = name(app)?;
            // a book that has a collection is opened from it, whichever way it was named
            let held: Vec<u64> =
                book_collections(app).into_iter().filter(|(_, name)| safe_name(name).as_deref() == Some(n.as_str())).map(|(c, _)| c).collect();
            if let [only] = held.as_slice() {
                return saved_in(dir, app, id, &json!({"id": only}));
            }
            let path = dir.join(format!("{n}.json"));
            let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let b = Book::from_json(&text).map_err(|e| format!("{n}: {e}"))?;
            let st = &mut app.ui.book;
            st.undo.push(std::mem::replace(&mut st.book, b));
            st.creation = None;
            st.current = st.book.all_pages().first().copied().unwrap_or(PageRef::Page(0));
            st.cell = None;
            Ok(json!({"opened": n, "pages": st.book.pages.len()}))
        }
        _ => {
            let n = name(app)?;
            let path = dir.join(format!("{n}.json"));
            std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(json!({"deleted": n}))
        }
    }
}

pub fn photo_info(app: &LccApp, id: &str, codes: lcc_layout::tokens::TextCodes) -> lcc_layout::tokens::PhotoInfo {
    let catalog = &app.session.catalog;
    id.parse::<u64>().ok().and_then(|n| catalog.photo(PhotoId(n))).map(|p| lcc_engine::creations::photo_info(catalog, p, codes)).unwrap_or_default()
}

/// `book.export`. Not through [`run`], so that a book too large for this computer keeps its figures.
pub(crate) fn export_command(app: &mut LccApp, id: &str, p: &Value) -> Result<Value, CommandError> {
    if with_status(|s| s.running) {
        return Err("a book export is already running".into());
    }
    let book = app.ui.book.book.clone();
    book.validate().map_err(|e| e.to_string())?;
    if book.pages.is_empty() {
        return Err("the book has no pages: use Auto Layout or Add Page first".into());
    }
    let kind = match p.get("kind").and_then(Value::as_str) {
        Some(k) if k.eq_ignore_ascii_case("jpeg") || k.eq_ignore_ascii_case("jpg") => lcc_book::BookKind::Jpeg,
        Some(k) if k.eq_ignore_ascii_case("pdf") => lcc_book::BookKind::Pdf,
        Some(k) => return Err(format!("unknown kind: {k} (pdf|jpeg)").into()),
        None => book.settings.kind,
    };
    if let Some(gone) = missing_photo(&book, |id| id.parse::<u64>().is_ok_and(|n| app.session.catalog.photo(PhotoId(n)).is_some())) {
        return Err(gone.into());
    }
    let refused =
        |e: lcc_engine::creations::PrepareError| CommandError::from(e.into_engine("this book", "lower the book's resolution, or export fewer pages"));
    // whether this computer can hold it, before a file name is asked for
    #[cfg(not(target_arch = "wasm32"))]
    let (layout, output, dpi, budget) = {
        // the cells as the export draws them (a PDF's pages reach into the bleed), so each photo is rendered big enough
        let layout = lcc_book::layoutdoc::render_layout(&book, kind == lcc_book::BookKind::Pdf, false);
        // (a page that cannot be drawn is refused before any photo is looked at)
        let output = export_output(&book, kind).map_err(CommandError::from)?;
        let budget = JobBudget::here(app.session.job_memory_override, None);
        let dpi = book.settings.resolution as f32;
        let shapes = lcc_engine::creations::photo_shapes(&app.session, &layout);
        lcc_engine::creations::precheck_job(&layout, &shapes, dpi, lcc_pipeline::OutputDepth::U8, output, &budget).map_err(refused)?;
        (layout, output, dpi, budget)
    };
    let path = match p.get("path").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        Some(s) => s.to_string(),
        None => {
            let base = safe_name(&book.name).unwrap_or_else(|| "Book".into());
            let req = match kind {
                lcc_book::BookKind::Pdf => crate::pick::PickRequest::save("Export Book", "PDF", &["pdf"], format!("{base}.pdf")),
                lcc_book::BookKind::Jpeg => crate::pick::PickRequest::folder("Export Book Pages to Folder"),
            };
            match crate::pick::ask(app, id, p, "path", req, |_| None) {
                crate::pick::Picked::Now(paths) => paths.into_iter().next().ok_or("cancelled")?,
                crate::pick::Picked::Later => return Ok(json!({"waiting": "dialog"})),
                crate::pick::Picked::Unavailable => return Err("no save dialog here; pass path".into()),
            }
        }
    };
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (kind, path);
        Err("book export is not available in the browser yet".into())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        // every file is checked against the originals before a photo is rendered (a page file named like a
        // missing original or a sidecar is refused here, not after the last page is drawn)
        let targets = export_targets(&book, kind, &path);
        for target in &targets {
            app.session.check_write_target(target).map_err(CommandError::from)?;
        }
        let prepared = lcc_engine::creations::prepare_jobs(&mut app.session, &layout, dpi, output, &budget, "book export").map_err(refused)?;
        let mut warnings: Vec<String> = prepared.warning().map(str::to_string).into_iter().collect();
        warnings.extend(font_warning(&book));
        warnings.extend(undrawable_text_warning(&book));
        for warning in &warnings {
            log::warn!("book export: {warning}");
        }
        let total = book.all_pages().len();
        let guard = app.session.original_guard();
        let writer = app.services.write_shared.clone();
        let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
        with_status(|s| *s = ExportStatus { running: true, done: 0, total, result: None });

        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let row = app.session.activity.start("export", "Exporting book", lcc_engine::activity::Cancel::Flag(cancel.clone()));
        let task_id = row.id();
        let work = move || -> Result<Vec<String>, String> {
            #[cfg(test)]
            drop(test_gate().lock().unwrap_or_else(std::sync::PoisonError::into_inner));
            // memory running short: the row says so; critical memory pauses it, unless a caller waits for the result
            let say = |note: lcc_engine::pressure_watch::Note| row.detail(note.text());
            let stopped = || row.is_cancelled();
            let mut watch = lcc_engine::pressure_watch::Watch::with_row(&say, &stopped);
            if wait {
                watch.policy = lcc_engine::pressure_watch::PressurePolicy::here_sync();
            }
            let src = lcc_engine::creations::run_jobs_on_row(prepared, &watch).map_err(|e| e.to_string())?;
            let mut engine = lcc_text::TextEngine::with_system_fonts();
            let mut progress = |done: usize, total: usize| {
                with_status(|s| {
                    s.done = done;
                    s.total = total;
                });
                row.progress(done as u64, total as u64);
                !row.is_cancelled()
            };
            let write = |path: &str, bytes: &[u8]| match &writer {
                Some(w) => w(path, bytes),
                None => lcc_engine::export::write_file(path, bytes),
            };
            // (a cancel that comes after the last file is written changes nothing: the files are there)
            write_export(&book, kind, &path, &guard, &write, &src, &mut engine, &mut progress).map_err(|stop| stop.message())
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("book-export".into()).spawn(move || {
            let r =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|_| Err("the book export failed unexpectedly".into()));
            with_status(|s| {
                s.running = false;
                s.done = s.total;
                s.result = Some(r.clone());
            });
            let _ = tx.send(r);
        });
        if let Err(e) = spawned {
            with_status(|s| s.running = false);
            return Err(format!("can't start the book export: {e}").into());
        }
        if wait {
            let r = rx.recv().unwrap_or_else(|_| Err("the book export stopped unexpectedly".into()));
            return r.map(|files| json!({"files": files, "taskId": task_id, "warnings": warnings})).map_err(CommandError::from);
        }
        Ok(json!({"started": true, "pages": total, "taskId": task_id, "warnings": warnings}))
    }
}

/// What to say before an export when the book names fonts this computer does not have (its text is set in the default
/// font, in the preview and the export alike).
#[cfg(not(target_arch = "wasm32"))]
fn font_warning(book: &Book) -> Option<String> {
    let missing = with_text(|c| lcc_book::render::missing_fonts(book, &mut c.engine));
    (!missing.is_empty()).then(|| {
        crate::i18n::tr_format!(
            "These fonts are not installed on this computer, so text in them is set in the default font: {fonts}",
            fonts = missing.join(", ")
        )
        .to_string()
    })
}

/// A photo source that knows no photos: its metadata is empty, so a token such as `{Title}` expands to nothing.
#[cfg(not(target_arch = "wasm32"))]
struct NoPhotos;

#[cfg(not(target_arch = "wasm32"))]
impl lcc_layout::render::PhotoSource for NoPhotos {
    fn image(&self, _: &str, _: usize) -> Result<lcc_raster::Rgba8, String> {
        Err("no photos".into())
    }
}

/// What to say before an export when text in the book has characters no installed font can draw (they are drawn
/// as empty boxes, in the preview and the export alike): the pages, in one sentence. The check lays the text out
/// without the photos' metadata, so a character that only a photo token's value (a title, a caption) would bring
/// is not seen here; characters typed into the book are.
#[cfg(not(target_arch = "wasm32"))]
fn undrawable_text_warning(book: &Book) -> Option<String> {
    let pages = with_text(|c| lcc_book::render::pages_with_undrawable_text(book, &NoPhotos, &mut c.engine));
    (!pages.is_empty()).then(|| {
        let names: Vec<String> = pages.iter().map(|r| r.label()).collect();
        crate::i18n::tr_format!(
            "Some characters have no glyph in any installed font and are drawn as empty boxes on: {pages}",
            pages = names.join(", ")
        )
        .to_string()
    })
}

/// The first photo `book` places that `in_library` does not know, as the refusal to give: it names the page and the
/// cell (an export of a book is refused rather than drawn with an empty slot, as nobody reviews a file).
fn missing_photo(book: &Book, in_library: impl Fn(&str) -> bool) -> Option<String> {
    for r in book.all_pages() {
        let Some(page) = book.page(r) else { continue };
        for (i, cell) in page.cells.iter().enumerate() {
            if let CellContent::Photo { photo: Some(id), .. } = &cell.content
                && !in_library(id)
            {
                return Some(format!(
                    "{}, cell {}: photo {id} is no longer in the library; replace or remove it, then export again",
                    r.label(),
                    i + 1
                ));
            }
        }
        if let Some(id) = &book.background_of(r).photo
            && !in_library(id)
        {
            return Some(format!("{}: its background photo {id} is no longer in the library; replace or remove it, then export again", r.label()));
        }
    }
    None
}

/// Upper bound of the bytes a page's JPEG takes for each pixel at `quality` (4:4:4, photographic content): a bound
/// chosen to be safe, not a measurement (the figures are in `book_export_output_counts_the_page_pipeline`).
#[cfg(not(target_arch = "wasm32"))]
fn encoded_bytes_per_pixel(quality: u8) -> u64 {
    match quality {
        0..=80 => 1,
        81..=92 => 2,
        _ => 3,
    }
}

/// What a book export holds, for the memory check: one page at a time takes
/// [`lcc_book::render::EXPORT_BYTES_PER_PIXEL`] bytes a pixel plus the page's encoded JPEG (or, for a page where the
/// sharpening's band of working planes is more than that, the page buffer's 4 bytes a pixel plus those planes,
/// [`lcc_book::export::sharpen_working_bytes`]), and a PDF keeps every encoded page (twice over while the file is put
/// together). Refuses a page the renderer would refuse, before any
/// photo is prepared.
#[cfg(not(target_arch = "wasm32"))]
fn export_output(book: &Book, kind: lcc_book::BookKind) -> Result<JobOutput, String> {
    let pdf = kind == lcc_book::BookKind::Pdf;
    // (a PDF's pages carry the bleed)
    let (w, h) = lcc_book::render::export_dims(book, pdf).map_err(|e| e.to_string())?;
    let pixels = (w as u64).saturating_mul(h as u64);
    let encoded = pixels.saturating_mul(encoded_bytes_per_pixel(book.settings.jpeg_quality));
    let render = pixels.saturating_mul(lcc_book::render::EXPORT_BYTES_PER_PIXEL as u64);
    // the sharpening runs on the finished page, after the photo layer is gone, before the encoder
    let sharpen = lcc_book::export::sharpen_working_bytes(w, h, book.settings.sharpening, book.settings.resolution) as u64;
    let working = render.max(pixels.saturating_mul(4).saturating_add(sharpen)).saturating_add(encoded);
    Ok(JobOutput::Book { working, kept_per_page: if pdf { encoded.saturating_mul(2) } else { 0 } })
}

/// Why a book export stopped, and what it had already written (a JPEG run writes each page as it is made).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, PartialEq)]
struct ExportStop {
    why: String,
    /// The files written before it stopped.
    written: Vec<String>,
    /// How many files the export was to write.
    total: usize,
    /// The export was asked to stop (not a failure).
    cancelled: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl ExportStop {
    fn nothing(why: impl Into<String>) -> Self {
        ExportStop { why: why.into(), written: Vec::new(), total: 0, cancelled: false }
    }

    /// What to say: the reason, and where the files already written are when some were.
    fn message(&self) -> String {
        let head = if self.cancelled { "the book export was cancelled".to_string() } else { self.why.clone() };
        match self.written.as_slice() {
            [] => head,
            [first, ..] => format!(
                "{head}; {} of {} page files were already written (the first is {first}), and the pages not reached are as they were",
                self.written.len(),
                self.total.max(self.written.len())
            ),
        }
    }
}

/// Where a JPEG export writes: a folder when `path` is an existing folder or ends in a separator (the files are
/// named after the book), else the file name in `path` is the prefix of the page files, written beside it
/// (`/out/MyBook` → `/out/MyBook-001.jpg`, as `print.render` numbers its pages; a folder that is not there yet
/// is named with a trailing separator).
#[cfg(not(target_arch = "wasm32"))]
fn jpeg_destination(book: &Book, path: &str) -> (std::path::PathBuf, String) {
    let p = std::path::PathBuf::from(path);
    if p.is_dir() || path.ends_with(['/', '\\']) {
        (p, safe_name(&book.name).unwrap_or_else(|| "Book".into()))
    } else {
        (p.parent().map(std::path::Path::to_path_buf).unwrap_or_default(), p.file_stem().and_then(|s| s.to_str()).unwrap_or("Book").to_string())
    }
}

/// The files an export of `book` as `kind` to `path` writes: the PDF (`.pdf` added when `path` has another
/// extension), or one JPEG per page.
#[cfg(not(target_arch = "wasm32"))]
fn export_targets(book: &Book, kind: lcc_book::BookKind, path: &str) -> Vec<String> {
    match kind {
        lcc_book::BookKind::Pdf => {
            let mut p = std::path::PathBuf::from(path);
            if p.extension().is_none_or(|e| !e.eq_ignore_ascii_case("pdf")) {
                p.set_extension("pdf");
            }
            vec![p.to_string_lossy().into_owned()]
        }
        lcc_book::BookKind::Jpeg => {
            let (dir, stem) = jpeg_destination(book, path);
            book.all_pages()
                .into_iter()
                .map(|r| dir.join(format!("{stem}-{}.jpg", lcc_book::export::page_suffix(r))).to_string_lossy().into_owned())
                .collect()
        }
    }
}

/// Writes the export to `path`: every file is checked against the originals first (before a page is drawn),
/// then written whole through `write` (a file is never half there); a JPEG page is written as it is made. When
/// it stops part way the stop names the files already written.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn write_export(
    book: &Book,
    kind: lcc_book::BookKind,
    path: &str,
    guard: &lcc_engine::originals::OriginalGuard,
    write: &dyn Fn(&str, &[u8]) -> Result<(), String>,
    src: &dyn lcc_layout::render::PhotoSource,
    engine: &mut lcc_text::TextEngine,
    progress: lcc_book::export::Progress,
) -> Result<Vec<String>, ExportStop> {
    let targets = export_targets(book, kind, path);
    let mut stop = ExportStop { total: targets.len(), ..ExportStop::nothing("") };
    // whether the caller said stop (a stop for that reason is a cancel, not a failure)
    let mut asked_to_stop = false;
    let mut counted = |done: usize, total: usize| {
        let go = progress(done, total);
        asked_to_stop |= !go;
        go
    };
    for target in &targets {
        if let Err(why) = guard.check(std::path::Path::new(target)) {
            stop.why = why;
            return Err(stop);
        }
    }
    let put = |target: &str, bytes: &[u8]| -> Result<(), String> {
        // checked again: the pages took a while to draw
        guard.check(std::path::Path::new(target))?;
        write(target, bytes)
    };
    match kind {
        lcc_book::BookKind::Pdf => {
            let bytes = lcc_book::export::export_pdf(book, src, engine, &mut counted).map_err(|e| ExportStop {
                why: e.to_string(),
                cancelled: asked_to_stop,
                ..stop_of(&stop)
            })?;
            let target = targets.first().cloned().unwrap_or_default();
            put(&target, &bytes).map_err(|why| ExportStop { why, ..stop_of(&stop) })?;
            Ok(vec![target])
        }
        lcc_book::BookKind::Jpeg => {
            let (dir, stem) = jpeg_destination(book, path);
            let mut written: Vec<String> = Vec::new();
            let r = lcc_book::export::export_jpegs_to(book, src, engine, &mut counted, &mut |suffix, bytes| {
                let f = dir.join(format!("{stem}-{suffix}.jpg")).to_string_lossy().into_owned();
                put(&f, &bytes).map_err(lcc_book::BookError::Export)?;
                written.push(f);
                Ok(())
            });
            match r {
                Ok(()) => Ok(written),
                Err(e) => Err(ExportStop { why: e.to_string(), written, cancelled: asked_to_stop, ..stop_of(&stop) }),
            }
        }
    }
}

/// An empty stop that keeps the file count of `of`.
#[cfg(not(target_arch = "wasm32"))]
fn stop_of(of: &ExportStop) -> ExportStop {
    ExportStop { total: of.total, ..ExportStop::nothing("") }
}

struct TextCache {
    engine: lcc_text::TextEngine,
    tex: HashMap<u64, egui::TextureHandle>,
    families: Vec<String>,
    /// Texts that could not be drawn (not asked again), and whether a new one is still to be said.
    failed: std::collections::HashSet<u64>,
    unsaid: bool,
}

thread_local! {
    static TEXT: RefCell<Option<TextCache>> = const { RefCell::new(None) };
}

fn with_text<T>(f: impl FnOnce(&mut TextCache) -> T) -> T {
    TEXT.with(|c| {
        let mut c = c.borrow_mut();
        let cache = c.get_or_insert_with(|| {
            #[cfg(not(target_arch = "wasm32"))]
            let mut engine = lcc_text::TextEngine::with_system_fonts();
            #[cfg(target_arch = "wasm32")]
            let mut engine = lcc_text::TextEngine::new();
            let families = engine.fonts.families();
            TextCache { engine, tex: HashMap::new(), families, failed: std::collections::HashSet::new(), unsaid: false }
        });
        f(cache)
    })
}

fn font_families() -> Vec<String> {
    with_text(|c| c.families.clone())
}

fn text_texture(ctx: &egui::Context, item: &lcc_book::render::TextItem, scale: f32) -> Option<egui::TextureHandle> {
    use std::hash::{Hash, Hasher};
    let (w, h) = ((item.rect.w * scale).round() as usize, (item.rect.h * scale).round() as usize);
    if w == 0 || h == 0 || w > 8000 || h > 8000 {
        return None;
    }
    let mut hs = std::collections::hash_map::DefaultHasher::new();
    item.text.hash(&mut hs);
    serde_json::to_string(&item.style).unwrap_or_default().hash(&mut hs);
    (w, h).hash(&mut hs);
    let key = hs.finish();
    with_text(|c| {
        if let Some(t) = c.tex.get(&key) {
            return Some(t.clone());
        }
        if c.failed.contains(&key) {
            return None;
        }
        if c.tex.len() > 600 {
            c.tex.clear();
        }
        // Laying out and drawing text reads the fonts installed on the computer: a damaged one is a refused text, not a
        // crash on every repaint (the export is guarded alike).
        let drawn = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let placed = lcc_book::render::layout_item(&mut c.engine, item, 72.0 * scale);
            let mut img = lcc_raster::Rgba8::new(w, h);
            let refused = lcc_book::text::draw(&mut img, &placed, 0.0, 0.0, w as f32, h as f32);
            (img, refused)
        }));
        let img = match drawn {
            Ok((img, None)) => img,
            Ok((_, Some(_))) | Err(_) => {
                c.failed.insert(key);
                c.unsaid = true;
                return None;
            }
        };
        let bytes: Vec<u8> = img.data.iter().flatten().copied().collect();
        let ci = egui::ColorImage::from_rgba_premultiplied([w, h], &bytes);
        let t = ctx.load_texture(format!("book-text-{key}"), ci, egui::TextureOptions::LINEAR);
        c.tex.insert(key, t.clone());
        Some(t)
    })
}

/// Text on a page that could not be drawn since this was last asked, as the sentence to show (once for each text).
fn text_problem() -> Option<String> {
    with_text(|c| std::mem::take(&mut c.unsaid))
        .then(|| crate::i18n::tr("Some text on this page could not be drawn (it is too large, or its font could not be used).").to_string())
}

/// The book's text on screen: each photo's info from the catalog, and (when some text asks for `{Seq}`) its number in the
/// book, numbered as the export numbers it ([`lcc_engine::creations::photo_numbers`] over the book's layout), so that the
/// editor and the exported book say the same.
struct CatalogInfo<'a> {
    app: &'a LccApp,
    numbers: Option<std::collections::HashMap<String, usize>>,
    codes: lcc_layout::tokens::TextCodes,
}

impl<'a> CatalogInfo<'a> {
    fn new(app: &'a LccApp, book: &lcc_book::Book) -> Self {
        let wants_seq = book.all_pages().into_iter().filter_map(|r| book.page(r)).any(|p| {
            p.cells.iter().any(|c| matches!(&c.content, lcc_book::CellContent::Text { text, .. } if lcc_layout::tokens::uses_token(text, "seq")))
        });
        let numbers = wants_seq.then(|| {
            let doc = lcc_book::layoutdoc::to_layout(book);
            lcc_engine::creations::photo_numbers(&doc).into_iter().map(|(k, v)| (k.to_string(), v)).collect()
        });
        Self { app, numbers, codes: book.text_codes }
    }
}

impl lcc_layout::render::PhotoSource for CatalogInfo<'_> {
    fn image(&self, _: &str, _: usize) -> Result<lcc_raster::Rgba8, String> {
        Err("not used on screen".into())
    }
    fn info(&self, photo: &str) -> lcc_layout::tokens::PhotoInfo {
        let mut info = photo_info(self.app, photo, self.codes);
        if let Some(n) = self.numbers.as_ref().and_then(|n| n.get(photo)) {
            info.seq = *n;
        }
        info
    }
}

fn c32(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

fn photo_tex(app: &mut LccApp, id: &str) -> Option<(egui::TextureId, [usize; 2])> {
    let pid = PhotoId(id.parse().ok()?);
    app.session.catalog.photo(pid)?;
    crate::panels::grid::request_thumb(app, pid, 512, 6);
    app.renderer.thumb(pid).map(|t| (t.id(), t.size))
}

fn paint_photo(p: &egui::Painter, tex: egui::TextureId, size: [usize; 2], cell: Rect, fill: bool, zoom: f32, pan: [f32; 2], tint: Color32) {
    let lr = lcc_layout::Rect::new(cell.left(), cell.top(), cell.width(), cell.height());
    let pc = lcc_layout::PhotoCell { fit: if fill { lcc_layout::Fit::Fill } else { lcc_layout::Fit::Fit }, zoom, pan, ..Default::default() };
    let (iw, ih) = (size[0].max(1) as f32, size[1].max(1) as f32);
    let (s, ox, oy) = lcc_layout::render::photo_placement(lr, iw, ih, &pc);
    if !(s.is_finite() && s > 0.0) {
        return;
    }
    let shown = Rect::from_min_size(pos2(ox, oy), vec2(iw * s, ih * s));
    let vis = shown.intersect(cell);
    if vis.width() <= 0.0 || vis.height() <= 0.0 {
        return;
    }
    let uv = Rect::from_min_max(
        pos2((vis.left() - shown.left()) / shown.width(), (vis.top() - shown.top()) / shown.height()),
        pos2((vis.right() - shown.left()) / shown.width(), (vis.bottom() - shown.top()) / shown.height()),
    );
    p.image(tex, vis, uv, tint);
}

#[derive(Clone, Copy, Debug)]
struct PhotoDrag(u64);

#[derive(Clone, Copy, Debug)]
struct CellDrag(PageRef, usize);

fn draw_page(ui: &mut egui::Ui, app: &mut LccApp, r: PageRef, rect: Rect, interactive: bool) -> bool {
    let t = Tokens::get(ui.ctx());
    let Some(page) = app.ui.book.book.page(r).cloned() else { return false };
    let book = app.ui.book.book.clone();
    let trim = book.trim();
    let k = rect.width() / trim.w.max(1.0);
    let to_screen = |lr: lcc_layout::Rect| Rect::from_min_size(rect.min + vec2(lr.x * k, lr.y * k), vec2(lr.w * k, lr.h * k));
    let painter = ui.painter_at(rect.expand(2.0));
    let bg = book.background_of(r).clone();
    painter.rect_filled(rect, 0.0, c32(bg.color));
    if let Some(id) = &bg.photo
        && let Some((tex, size)) = photo_tex(app, id)
    {
        let a = (bg.photo_opacity.clamp(0.0, 1.0) * 255.0) as u8;
        paint_photo(&painter, tex, size, rect, true, 1.0, [0.0, 0.0], Color32::from_white_alpha(a));
    }
    let ga = (bg.graphic_opacity.clamp(0.0, 1.0) * 255.0) as u8;
    for g in lcc_book::render::graphic_rects(bg.graphic, trim.w, trim.h) {
        let gc = c32(bg.graphic_color);
        painter.rect_filled(to_screen(g), 0.0, Color32::from_rgba_unmultiplied(gc.r(), gc.g(), gc.b(), ga));
    }
    let current = app.ui.book.current == r;
    let mut clicked = false;
    for (i, c) in page.cells.iter().enumerate() {
        let cell_rect = to_screen(c.rect.to_points(trim));
        let inner = to_screen(c.rect.to_points(trim).inset(&c.padding.insets()));
        if let CellContent::Photo { photo, fill, zoom, pan, .. } = &c.content {
            match photo.as_deref().and_then(|id| photo_tex(app, id)) {
                Some((tex, size)) => paint_photo(&painter, tex, size, inner, *fill, *zoom, *pan, Color32::WHITE),
                None => {
                    painter.rect_filled(inner, 0.0, Color32::from_gray(205));
                    if photo.is_none() && rect.width() > 120.0 {
                        painter.text(
                            inner.center(),
                            Align2::CENTER_CENTER,
                            "+",
                            t.font((inner.height() * 0.25).clamp(8.0, 40.0)),
                            Color32::from_gray(150),
                        );
                    }
                }
            }
        }
        if interactive {
            let id = ui.id().with(("book-cell", format!("{r:?}"), i));
            let resp = ui.interact(cell_rect, id, Sense::click_and_drag());
            crate::access::named(&resp, egui::WidgetType::Button, &format!("{} {}, {}", crate::i18n::tr("Cell"), i + 1, ref_label(r)));
            register(ui.ctx(), format!("book:cell:{i}"), cell_rect);
            if resp.clicked() {
                app.ui.book.current = r;
                let _ = run(app, "book.select", &json!({"page": page_json(r), "cell": i}));
                clicked = true;
            }
            if c.is_photo() && c.photo_id().is_some() {
                if ui.input(|i| i.modifiers.alt) && resp.dragged() {
                    let d = resp.drag_delta();
                    if let CellContent::Photo { pan, .. } = &c.content {
                        let np = [
                            (pan[0] - d.x / cell_rect.width().max(1.0) * 2.0).clamp(-1.0, 1.0),
                            (pan[1] - d.y / cell_rect.height().max(1.0) * 2.0).clamp(-1.0, 1.0),
                        ];
                        let _ = run(app, "book.cell", &json!({"page": page_json(r), "cell": i, "pan": np}));
                    }
                } else {
                    resp.dnd_set_drag_payload(CellDrag(r, i));
                }
            }
            if c.is_photo() {
                if let Some(d) = resp.dnd_release_payload::<PhotoDrag>() {
                    let _ = run(app, "book.place", &json!({"page": page_json(r), "cell": i, "photo": d.0.to_string()}));
                } else if let Some(d) = resp.dnd_release_payload::<CellDrag>()
                    && (d.0 != r || d.1 != i)
                {
                    let _ = run(app, "book.swap", &json!({"from": {"page": page_json(d.0), "cell": d.1}, "to": {"page": page_json(r), "cell": i}}));
                }
                if resp.dnd_hover_payload::<PhotoDrag>().is_some() || resp.dnd_hover_payload::<CellDrag>().is_some() {
                    painter.rect_stroke(cell_rect, 0.0, Stroke::new(2.0, t.accent), StrokeKind::Inside);
                }
            }
        }
    }

    let editor = interactive || rect.width() > 200.0;
    let src = CatalogInfo::new(app, &book);
    let items = lcc_book::render::text_items(&book, r, &src, editor && book.guides.show);
    let ppp = ui.ctx().pixels_per_point();
    for item in items {
        let tr = to_screen(item.rect);
        if let Some(tex) = text_texture(ui.ctx(), &item, k * ppp) {
            painter.image(tex.id(), tr, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
    }

    let g = book.guides;
    if g.show && editor {
        if g.text_safe {
            let s = lcc_book::TEXT_SAFE * k;
            painter.rect_stroke(rect.shrink(s), 0.0, Stroke::new(1.0, Color32::from_rgba_unmultiplied(40, 140, 230, 150)), StrokeKind::Inside);
        }
        if g.bleed && book.settings.bleed > 0.0 {
            let b = book.settings.bleed * k;
            painter.rect_stroke(
                rect.expand(b.min(2.0)),
                0.0,
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(230, 40, 40, 160)),
                StrokeKind::Outside,
            );
        }
        if g.photo_cells {
            for c in &page.cells {
                painter.rect_stroke(to_screen(c.rect.to_points(trim)), 0.0, Stroke::new(1.0, Color32::from_gray(150)), StrokeKind::Inside);
            }
        }
    }
    if current && let Some(c) = app.ui.book.cell.and_then(|i| page.cells.get(i)) {
        painter.rect_stroke(to_screen(c.rect.to_points(trim)), 0.0, Stroke::new(2.0, Color32::from_rgb(250, 200, 40)), StrokeKind::Inside);
    }
    let border = if current { t.accent } else { Color32::from_gray(90) };
    painter.rect_stroke(rect, 0.0, Stroke::new(if current { 2.0 } else { 1.0 }, border), StrokeKind::Outside);
    if interactive {
        let resp = ui.interact(rect, ui.id().with(("book-page", format!("{r:?}"))), Sense::click());
        crate::access::choice(&resp, &ref_label(r), current);
        register(ui.ctx(), format!("book:page:{}", page_json(r).to_string().trim_matches('"')), rect);
        if resp.clicked() && !clicked {
            app.ui.book.current = r;
            app.ui.book.cell = None;
            clicked = true;
        }
        if resp.double_clicked() {
            app.ui.book.current = r;
            app.ui.book.view = BookView::Single;
        }
    }
    clicked
}

fn page_label(book: &Book, r: PageRef) -> String {
    match r {
        PageRef::Page(i) if book.pages.get(i).is_some_and(|p| p.template == "blank" && p.cells.is_empty()) => {
            crate::i18n::tr_format!("Page {n} (blank)", n = i + 1)
        }
        _ => ref_label(r),
    }
}

fn ref_label(r: PageRef) -> String {
    match r {
        PageRef::Front => crate::i18n::tr("Front Cover").to_string(),
        PageRef::Back => crate::i18n::tr("Back Cover").to_string(),
        PageRef::Page(i) => crate::i18n::tr_format!("Page {n}", n = i + 1),
    }
}

fn spreads(book: &Book) -> Vec<[Option<PageRef>; 2]> {
    let mut v = Vec::new();
    if book.has_cover() {
        v.push([None, Some(PageRef::Front)]);
    }
    for s in book.spreads() {
        v.push([s[0].map(PageRef::Page), s[1].map(PageRef::Page)]);
    }
    if book.has_cover() {
        v.push([Some(PageRef::Back), None]);
    }
    v
}

fn draw_spread(ui: &mut egui::Ui, app: &mut LccApp, s: [Option<PageRef>; 2], origin: egui::Pos2, pw: f32, ph: f32, labels: bool) {
    let t = Tokens::get(ui.ctx());
    for (side, r) in s.iter().enumerate() {
        let rect = Rect::from_min_size(origin + vec2(side as f32 * pw, 0.0), vec2(pw, ph));
        if let Some(r) = r {
            ui.painter().rect_filled(rect.translate(vec2(2.0, 3.0)), 0.0, Color32::from_black_alpha(60));
            draw_page(ui, app, *r, rect, true);
            if labels {
                let label = page_label(&app.ui.book.book, *r);
                ui.painter().text(pos2(rect.center().x, rect.bottom() + 9.0), Align2::CENTER_CENTER, label, t.font(10.5), t.text_dim);
            }
        }
    }
}

fn canvas(ui: &mut egui::Ui, app: &mut LccApp, area: Rect) {
    let book = app.ui.book.book.clone();
    let trim = book.trim();
    let aspect = trim.h / trim.w.max(1.0);
    let t = Tokens::get(ui.ctx());
    ui.painter().rect_filled(area, 0.0, t.canvas);
    register(ui.ctx(), "view:module:book", area);
    if book.pages.is_empty() && !book.has_cover() {
        ui.painter().text(
            area.center(),
            Align2::CENTER_CENTER,
            crate::i18n::tr("Use Auto Layout or Add Page to start the book"),
            t.font(15.0),
            t.text_dim,
        );
        return;
    }
    if book.page(app.ui.book.current).is_none() {
        app.ui.book.current = book.all_pages().first().copied().unwrap_or(PageRef::Page(0));
    }
    match app.ui.book.view {
        BookView::Multi => {
            let pw = app.ui.book.thumb.clamp(60.0, 400.0);
            let ph = pw * aspect;
            let gap = vec2(28.0, 34.0);
            let per_row = (((area.width() - gap.x) / (2.0 * pw + gap.x)).floor() as usize).max(1);
            let list = spreads(&book);
            let rows = list.len().div_ceil(per_row);
            ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
                egui::ScrollArea::vertical().id_salt("book-multi").auto_shrink([false, false]).show_following(ui, |ui| {
                    let total = vec2(area.width(), rows as f32 * (ph + gap.y) + gap.y);
                    let (r, _) = ui.allocate_exact_size(total, Sense::hover());
                    let row_w = per_row as f32 * (2.0 * pw + gap.x) - gap.x;
                    let x0 = r.left() + ((r.width() - row_w) / 2.0).max(gap.x / 2.0);
                    for (i, s) in list.iter().enumerate() {
                        let (row, col) = (i / per_row, i % per_row);
                        let o = pos2(x0 + col as f32 * (2.0 * pw + gap.x), r.top() + gap.y / 2.0 + row as f32 * (ph + gap.y));
                        if ui.is_rect_visible(Rect::from_min_size(o, vec2(2.0 * pw, ph))) {
                            draw_spread(ui, app, *s, o, pw, ph, true);
                        }
                    }
                });
            });
        }
        BookView::Spread | BookView::Single => {
            let spread = app.ui.book.view == BookView::Spread;
            let cur = app.ui.book.current;
            let s = if spread { spreads(&book).into_iter().find(|s| s.contains(&Some(cur))).unwrap_or([None, Some(cur)]) } else { [Some(cur), None] };
            let cols = if spread { 2.0 } else { 1.0 };
            let m = 40.0;
            let pw = ((area.width() - 2.0 * m) / cols).min((area.height() - 2.0 * m) / aspect).max(20.0);
            let ph = pw * aspect;
            let o = pos2(area.center().x - pw * cols / 2.0, area.center().y - ph / 2.0);
            let s = if spread { s } else { [s[0], None] };
            draw_spread(ui, app, s, o, pw, ph, true);
        }
        BookView::Zoomed => {
            let cur = app.ui.book.current;
            ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
                egui::ScrollArea::vertical().id_salt("book-zoomed").auto_shrink([false, false]).show_following(ui, |ui| {
                    let pw = (area.width() - 40.0).max(50.0);
                    let ph = pw * aspect;
                    let (r, _) = ui.allocate_exact_size(vec2(area.width(), ph + 40.0), Sense::hover());
                    draw_page(ui, app, cur, Rect::from_min_size(r.min + vec2(20.0, 20.0), vec2(pw, ph)), true);
                });
            });
        }
    }
}

fn toolbar(ui: &mut egui::Ui, app: &mut LccApp, r: Rect) {
    let t = Tokens::get(ui.ctx());
    ui.painter().rect_filled(r, 0.0, t.chrome);
    ui.scope_builder(UiBuilder::new().max_rect(r.shrink2(vec2(10.0, 5.0))), |ui| {
        ui.horizontal_centered(|ui| {
            for v in BookView::ALL {
                let on = app.ui.book.view == v;
                let resp = ui.pick_label(on, crate::i18n::tr(v.label()));
                register(ui.ctx(), format!("book:view:{}", v.key()), resp.rect);
                if resp.clicked() {
                    app.ui.book.view = v;
                }
            }
            ui.separator();
            let all = app.ui.book.book.all_pages();
            let pos = all.iter().position(|p| *p == app.ui.book.current);
            if ui.button("◀").clicked()
                && let Some(i) = pos.and_then(|i| i.checked_sub(1))
                && let Some(p) = all.get(i)
            {
                app.ui.book.current = *p;
                app.ui.book.cell = None;
            }
            ui.label(format!("{} / {}", ref_label(app.ui.book.current), app.ui.book.book.pages.len()));
            if ui.button("▶").clicked()
                && let Some(p) = pos.and_then(|i| all.get(i + 1))
            {
                app.ui.book.current = *p;
                app.ui.book.cell = None;
            }
            if app.ui.book.view == BookView::Multi {
                ui.separator();
                ui.add(egui::Slider::new(&mut app.ui.book.thumb, 60.0..=400.0).show_value(false).text(crate::i18n::tr("Size")));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = match app.ui.book.book.settings.kind {
                    lcc_book::BookKind::Pdf => "Export Book to PDF…",
                    lcc_book::BookKind::Jpeg => lcc_brand::msgid("Export Book to JPEG…"),
                };
                let resp = ui.button(crate::i18n::tr(label));
                register(ui.ctx(), "book:export", resp.rect);
                if resp.clicked() {
                    // (through the app, which shows a job too large for this computer in a dialog)
                    match app.run("book.export", json!({})) {
                        Ok(v) => {
                            let warnings = lcc_engine::export_warnings::warnings_of(&v);
                            if !warnings.is_empty() {
                                app.toast(ui.ctx(), crate::export_task::warnings_note(&warnings).trim_start_matches(" · ").to_string());
                            }
                        }
                        Err(e) => app.toast_error(ui.ctx(), e),
                    }
                }
                let status = with_status(|s| s.clone());
                if status.running {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                    ui.label(crate::i18n::tr_format!("Exporting {done}/{total}", done = status.done, total = status.total));
                } else if let Some(r) = &status.result {
                    match r {
                        Ok(files) => {
                            ui.label(egui::RichText::new(crate::i18n::tr_format!("Exported {n} file(s)", n = files.len())).color(t.text_dim))
                        }
                        Err(e) => ui.label(egui::RichText::new(crate::command_error::in_language(e)).color(Color32::from_rgb(230, 90, 80))),
                    };
                }
            });
        });
    });
}

fn filmstrip(ui: &mut egui::Ui, app: &mut LccApp, r: Rect) {
    if let Some(s) = crate::look::dense(ui) {
        return filmstrip_dense(ui, app, r, s);
    }
    let t = Tokens::get(ui.ctx());
    ui.painter().rect_filled(r, 0.0, t.chrome);
    register(ui.ctx(), "book:filmstrip", r);
    let ids = app.session.visible_cloned();
    let used: HashMap<String, usize> = app.ui.book.book.photos().into_iter().fold(HashMap::new(), |mut m, p| {
        *m.entry(p.to_string()).or_insert(0) += 1;
        m
    });
    let h = (r.height() - 12.0).max(20.0);
    ui.scope_builder(UiBuilder::new().max_rect(r.shrink(4.0)), |ui| {
        egui::ScrollArea::horizontal().id_salt("book-film").auto_shrink([false, false]).show_following(ui, |ui| {
            ui.horizontal(|ui| {
                for id in ids.iter().take(5000) {
                    let (cell, resp) = ui.allocate_exact_size(vec2(h, h), Sense::click_and_drag());
                    let name = app.session.catalog.photo(*id).map_or_else(|| id.0.to_string(), |p| p.file_name.clone());
                    crate::access::named(&resp, egui::WidgetType::Button, &name);
                    if !ui.is_rect_visible(cell) {
                        continue;
                    }
                    let inner = cell.shrink(3.0);
                    crate::panels::grid::request_thumb(app, *id, 256, 8);
                    ui.painter().rect_filled(cell, 2.0, Color32::from_gray(45));
                    if let Some(tex) = app.renderer.thumb(*id) {
                        paint_photo(ui.painter(), tex.id(), tex.size, inner, false, 1.0, [0.0, 0.0], Color32::WHITE);
                    }
                    if let Some(n) = used.get(&id.0.to_string()) {
                        let b = Rect::from_min_size(cell.right_top() + vec2(-18.0, 3.0), vec2(15.0, 13.0));
                        ui.painter().rect_filled(b, 3.0, t.accent);
                        ui.painter().text(b.center(), Align2::CENTER_CENTER, n.to_string(), t.font(9.0), Color32::WHITE);
                    }
                    register(ui.ctx(), format!("book:film:{}", id.0), cell);
                    resp.dnd_set_drag_payload(PhotoDrag(id.0));
                    if resp.clicked() {
                        let _ = app.run("library.select", json!({"ids": [id.0]}));
                    }
                }
            });
        });
    });
}

/// The strip in the new look: the same cells as the other modules, dragged onto the pages from the photo.
fn filmstrip_dense(ui: &mut egui::Ui, app: &mut LccApp, r: Rect, s: &'static crate::look::style::Style) {
    use crate::look::film::{Cell, Size};
    use crate::look::parts::Draw;
    use crate::look::style::State;
    let painter = ui.painter().clone();
    let d = Draw::new(&painter, s);
    d.block(r, s.canvas);
    register(ui.ctx(), "book:filmstrip", r);
    let ids = app.session.visible_cloned();
    let used: HashMap<String, usize> = app.ui.book.book.photos().into_iter().fold(HashMap::new(), |mut m, p| {
        *m.entry(p.to_string()).or_insert(0) += 1;
        m
    });
    let size = Size::of(r.height(), app.ui.settings.film_names);
    let pitch = size.pitch();
    let thumb_px = crate::panels::detail::film_thumb_px(size.cell.x, ui.ctx().pixels_per_point());
    let marks = app.ui.settings.film_badges;
    let body = r.shrink2(egui::vec2(0.0, 2.0));
    ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
        egui::ScrollArea::horizontal().id_salt("book-film").auto_shrink([false, false]).show_viewport_following(ui, |ui, vp| {
            let (area, _) = ui.allocate_exact_size(vec2(ids.len() as f32 * pitch, size.cell.y.min(body.height())), Sense::hover());
            let painter = ui.painter().clone();
            let d = Draw::new(&painter, s);
            for (i, id) in ids.iter().enumerate().take(50_000) {
                let cr = Rect::from_min_size(pos2(area.left() + i as f32 * pitch, area.top()), size.cell);
                let local = Rect::from_min_size(pos2(i as f32 * pitch, 0.0), cr.size());
                if !local.intersects(vp) {
                    continue;
                }
                let resp = ui.interact(cr, egui::Id::new(("book-film", id.0)), Sense::click_and_drag());
                crate::panels::grid::request_thumb(app, *id, thumb_px, 8);
                register(ui.ctx(), format!("book:film:{}", id.0), cr);
                resp.dnd_set_drag_payload(PhotoDrag(id.0));
                if resp.clicked() {
                    let _ = app.run("library.select", json!({"ids": [id.0]}));
                }
                let thumb = app.renderer.thumb(*id);
                let failed = thumb.is_none() && app.renderer.thumb_failure(*id).is_some();
                let Some(ph) = app.session.catalog.photo(*id) else { continue };
                crate::access::named(&resp, egui::WidgetType::Button, &ph.file_name);
                let stem = ph.file_name.rsplit_once('.').map_or(ph.file_name.as_str(), |(n, _)| n).to_owned();
                let video = if ph.kind == lcc_catalog::MediaKind::Video {
                    ph.duration.map(crate::panels::film::clock).unwrap_or_default()
                } else {
                    String::new()
                };
                let copy = ph.virtual_copy_name().unwrap_or_default().to_owned();
                let data = Cell {
                    name: &stem,
                    kind: &ph.format,
                    stars: if marks { usize::from(ph.rating.min(5)) } else { 0 },
                    flag: match ph.flag {
                        _ if !marks => None,
                        lcc_catalog::Flag::Pick => Some(crate::icons::Icon::FlagPickFilled),
                        lcc_catalog::Flag::Reject => Some(crate::icons::Icon::FlagReject),
                        lcc_catalog::Flag::None => None,
                    },
                    label: ph.label.filter(|_| marks).and_then(|l| lcc_catalog::ColorLabel::ALL.iter().position(|c| *c == l)),
                    edited: false,
                    cropped: false,
                    exported: false,
                    stack: "",
                    stack_hover: false,
                    copy: &copy,
                    video: &video,
                    away: false,
                    loading: thumb.is_none() && !failed,
                    unreadable: failed,
                };
                let sel = app.session.selection.state_of(*id);
                let state = if resp.is_pointer_button_down_on() || resp.dragged() {
                    State::Pressed
                } else if resp.hovered() {
                    State::Hover
                } else {
                    State::Normal
                };
                let room = size.room(cr);
                let photo = match &thumb {
                    Some(tex) if tex.size[0] > 0 && tex.size[1] > 0 => {
                        let [tw, th] = tex.size;
                        let k = (room.width() / tw as f32).min(room.height() / th as f32);
                        Rect::from_center_size(room.center(), vec2((tw as f32 * k).round().max(1.0), (th as f32 * k).round().max(1.0)))
                    }
                    _ => room,
                };
                let picture = |p: &egui::Painter, at: Rect| match &thumb {
                    Some(tex) => {
                        p.image(tex.id(), at, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                    }
                    None => {
                        p.rect_filled(at, 0.0, s.badge);
                    }
                };
                d.film_cell(
                    cr,
                    &data,
                    &size,
                    state,
                    sel != lcc_engine::SelectionState::NotSelected,
                    sel == lcc_engine::SelectionState::Active,
                    photo,
                    &picture,
                );
                // how many times the photo is in the book
                if let Some(n) = used.get(&id.0.to_string()) {
                    let text = n.to_string();
                    let w = d.wide(&text) + 2.0 * s.grid.step;
                    let b = Rect::from_min_size(pos2(photo.right() - w - s.grid.step, photo.top() + s.grid.step), vec2(w, s.grid.mark + 2.0));
                    d.block(b, s.badge);
                    d.text(b, egui::Align::Center, b.center().y, d.body(), &text);
                }
            }
        });
    });
}

fn op(app: &mut LccApp, ctx: &egui::Context, id: &str, p: Value) {
    match run(app, id, &p) {
        Ok(reply) => {
            if let Some(said) = reply_notice(id, &reply) {
                app.toast(ctx, said);
            }
        }
        Err(e) => app.toast_error(ctx, e),
    }
}

/// What the reply of a command the editor ran has to tell the person: what opening a saved book put aside, and what
/// changing a page's template could not carry over.
fn reply_notice(id: &str, reply: &Value) -> Option<String> {
    match id {
        "book.open" => {
            let notice: OpenNotice = serde_json::from_value(reply.get("notice")?.clone()).ok()?;
            let name = reply.get("opened").and_then(Value::as_str).unwrap_or_default();
            Some(notice.text(name))
        }
        "book.template" => {
            let photos = reply.get("unplaced").and_then(Value::as_array).map_or(0, Vec::len);
            let texts = reply.get("droppedText").and_then(Value::as_u64).unwrap_or(0);
            let mut said = Vec::new();
            if photos > 0 {
                said.push(
                    crate::i18n::tr_format!("{n} photo(s) had no slot on the new template and were taken off the page.", n = photos).to_string(),
                );
            }
            if texts > 0 {
                said.push(crate::i18n::tr_format!("Text in {n} cell(s) had no place on the new template and was dropped.", n = texts).to_string());
            }
            (!said.is_empty()).then(|| said.join(" "))
        }
        _ => None,
    }
}

fn center(ui: &mut egui::Ui, app: &mut LccApp) {
    if let Some(said) = text_problem() {
        app.toast(ui.ctx(), said);
    }
    let mut area = ui.available_rect_before_wrap();
    app.canvas_rect = Some(area);
    ui.allocate_rect(area, Sense::hover());
    if crate::module::edge_visible(app, Edge::Bottom) {
        let film = Rect::from_min_max(pos2(area.left(), area.bottom() - app.ui.film_height()), area.max);
        area.max.y = film.top();
        filmstrip(ui, app, film);
    }
    // both columns, when both are shown, have one maximum width
    let pair = (crate::module::edge_visible(app, Edge::Left) && crate::module::edge_visible(app, Edge::Right)).then(|| area.width());
    if crate::module::edge_visible(app, Edge::Right) {
        let (right, max) = crate::panels::side_rect(&mut area, false, app.ui.right_width, crate::state::RIGHT_WIDTH, pair);
        ui.scope_builder(UiBuilder::new().max_rect(right), |ui| right_panels(ui, app, right));
        if let Some(d) = crate::panels::side_handle(ui, right, false, "book:right", crate::state::RIGHT_WIDTH, max, pair.is_some()) {
            app.ui.set_side_width(false, d);
        }
    }
    if crate::module::edge_visible(app, Edge::Left) {
        let (left, max) = crate::panels::side_rect(&mut area, true, app.ui.left_width, crate::state::LEFT_WIDTH, pair);
        ui.scope_builder(UiBuilder::new().max_rect(left), |ui| left_panels(ui, app, left));
        if let Some(d) = crate::panels::side_handle(ui, left, true, "book:left", crate::state::LEFT_WIDTH, max, pair.is_some()) {
            app.ui.set_side_width(true, d);
        }
    }
    let bar = Rect::from_min_max(pos2(area.left(), area.bottom() - 34.0), area.max);
    area.max.y = bar.top();
    if app.ui.book.header_bar {
        let strip = Rect::from_min_max(area.min, pos2(area.right(), (area.top() + HEADER_H).min(area.bottom())));
        area.min.y = strip.bottom();
        header_bar(ui, app, strip);
    }
    canvas(ui, app, area);
    if app.ui.book.info_overlay {
        let t = Tokens::get(ui.ctx());
        let rows = info_rows(&app.ui.book);
        if let Some(r) = crate::overlay::paint(&ui.painter_at(area), &t, area, crate::overlay::Corner::BottomLeft, egui::Vec2::ZERO, &rows) {
            register(ui.ctx(), "book:info", r);
        }
    }
    toolbar(ui, app, bar);
}

const HEADER_H: f32 = 26.0;

pub fn header_text(b: &BookUi) -> String {
    let name = if b.creation.is_some() { b.book.name.clone() } else { crate::i18n::tr("Unsaved Book").to_string() };
    format!("{name}  ·  {}: {}", crate::i18n::tr("Pages"), b.book.pages.len())
}

pub fn info_rows(b: &BookUi) -> Vec<crate::overlay::Row> {
    use crate::overlay::Row;
    let s = &b.book.settings;
    let kind = match s.kind {
        lcc_book::BookKind::Pdf => "PDF",
        lcc_book::BookKind::Jpeg => "JPEG",
    };
    let current = match b.current {
        PageRef::Page(i) => crate::i18n::tr_format!("Page {page} of {pages}", page = i + 1, pages = b.book.pages.len()),
        cover => crate::i18n::tr(&cover.label()).to_string(),
    };
    vec![
        Row::text(format!("{}: {}", crate::i18n::tr("Size"), crate::i18n::tr(&s.size.label()))),
        Row::text(format!("{}: {kind}", crate::i18n::tr("Type"))),
        Row::text(format!("{}: {}", crate::i18n::tr("Pages"), b.book.pages.len())),
        Row::text(current),
    ]
}

fn header_bar(ui: &mut egui::Ui, app: &LccApp, r: Rect) {
    let t = Tokens::get(ui.ctx());
    let p = ui.painter_at(r);
    p.rect_filled(r, 0.0, t.chrome);
    p.line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1.0, t.divider));
    p.text(r.center(), Align2::CENTER_CENTER, header_text(&app.ui.book), t.font(12.0), t.text);
    register(ui.ctx(), "book:header", r);
}

fn side_frame(ui: &mut egui::Ui, r: Rect, add: impl FnOnce(&mut egui::Ui)) {
    let t = Tokens::get(ui.ctx());
    ui.painter().rect_filled(r, 0.0, t.chrome);
    ui.painter().line_segment([r.left_top(), r.left_bottom()], Stroke::new(1.0, t.divider));
    add(ui);
}

fn left_panels(ui: &mut egui::Ui, app: &mut LccApp, r: Rect) {
    side_frame(ui, r, |ui| {
        crate::panels::classic::stack(
            app,
            ui,
            crate::module::BOOK_LEFT,
            "book-left",
            |_, _| true,
            |app, ui, p| match p {
                PanelId::BookTemplates => templates_panel(ui, app),
                PanelId::BookSaved => saved_panel(ui, app),
                _ => {}
            },
        );
    });
}

fn templates_panel(ui: &mut egui::Ui, app: &mut LccApp) {
    ui.label(egui::RichText::new(crate::i18n::tr("Click to apply to the current page; ★ marks favourites.")).small());
    let all = lcc_book::templates::builtin();
    let favs = app.ui.book.book.favorites.clone();
    let mut groups: Vec<(String, Vec<&lcc_book::templates::Template>)> = Vec::new();
    if !favs.is_empty() {
        groups.push(("Favorites".into(), all.iter().filter(|t| favs.iter().any(|f| f == t.id)).collect()));
    }
    for g in lcc_book::templates::Group::ALL {
        groups.push((g.label().into(), all.iter().filter(|t| t.group == g).collect()));
    }
    let cur_tpl = app.ui.book.book.page(app.ui.book.current).map(|p| p.template.clone()).unwrap_or_default();
    for (name, list) in groups {
        ui.label(egui::RichText::new(crate::i18n::tr(&name)).small().strong());
        ui.horizontal_wrapped(|ui| {
            for tpl in list {
                let (rect, resp) = ui.allocate_exact_size(vec2(56.0, 44.0), Sense::click());
                let p = ui.painter();
                let on = tpl.id == cur_tpl;
                crate::access::choice(&resp, tpl.name, on);
                p.rect_filled(rect, 2.0, if on { Color32::from_gray(235) } else { Color32::from_gray(200) });
                for c in &tpl.cells {
                    let cr = Rect::from_min_size(
                        rect.min + vec2(c.rect.x * rect.width(), c.rect.y * rect.height()),
                        vec2(c.rect.w * rect.width(), c.rect.h * rect.height()),
                    );
                    if c.is_photo() {
                        p.rect_filled(cr, 0.0, Color32::from_gray(120));
                    } else {
                        for l in 0..3 {
                            let y = cr.top() + 3.0 + l as f32 * 4.0;
                            if y < cr.bottom() {
                                p.line_segment([pos2(cr.left() + 2.0, y), pos2(cr.right() - 2.0, y)], Stroke::new(1.0, Color32::from_gray(140)));
                            }
                        }
                    }
                }
                if favs.iter().any(|f| f == tpl.id) {
                    p.text(
                        rect.right_top() + vec2(-6.0, 6.0),
                        Align2::CENTER_CENTER,
                        "★",
                        egui::FontId::proportional(10.0),
                        Color32::from_rgb(240, 190, 40),
                    );
                }
                register(ui.ctx(), format!("book:template:{}", tpl.id), rect);
                let resp = resp.on_hover_text(crate::i18n::tr(tpl.name));
                if resp.clicked() {
                    op(app, ui.ctx(), "book.template", json!({"template": tpl.id}));
                }
                resp.context_menu(|ui| {
                    let fav = favs.iter().any(|f| f == tpl.id);
                    if ui.button(crate::i18n::tr(if fav { "Remove from Favorites" } else { "Add to Favorites" })).clicked() {
                        op(app, ui.ctx(), "book.favorite", json!({"template": tpl.id, "on": !fav}));
                        ui.close();
                    }
                    if ui.button(crate::i18n::tr("Add Page with This Template")).clicked() {
                        op(app, ui.ctx(), "book.addPage", json!({"template": tpl.id}));
                        ui.close();
                    }
                });
            }
        });
    }
}

fn saved_panel(ui: &mut egui::Ui, app: &mut LccApp) {
    ui.horizontal(|ui| {
        let r = ui.add(egui::TextEdit::singleline(&mut app.ui.book.save_name).hint_text(app.ui.book.book.name.clone()).desired_width(110.0));
        crate::access::label(&r, "Book name");
        if ui.button(crate::i18n::tr("Save")).clicked() {
            let n = if app.ui.book.save_name.trim().is_empty() { app.ui.book.book.name.clone() } else { app.ui.book.save_name.clone() };
            op(app, ui.ctx(), "book.save", json!({"name": n}));
        }
    });
    for n in saved_books() {
        ui.horizontal(|ui| {
            if ui.link(&n).clicked() {
                op(app, ui.ctx(), "book.open", json!({"name": n}));
            }
            if ui.small_button("✕").on_hover_text(crate::i18n::tr("Delete Saved Book")).clicked() {
                op(app, ui.ctx(), "book.deleteSaved", json!({"name": n}));
            }
        });
    }
}

fn right_panels(ui: &mut egui::Ui, app: &mut LccApp, r: Rect) {
    side_frame(ui, r, |ui| {
        crate::panels::classic::stack(
            app,
            ui,
            crate::module::BOOK_RIGHT,
            "book-right",
            |_, _| true,
            |app, ui, p| match p {
                PanelId::BookSettings => settings_panel(ui, app),
                PanelId::BookAuto => auto_panel(ui, app),
                PanelId::BookPage => page_panel(ui, app),
                PanelId::BookGuides => guides_panel(ui, app),
                PanelId::BookCell => cell_panel(ui, app),
                PanelId::BookText => text_panel(ui, app),
                PanelId::BookType => type_panel(ui, app),
                PanelId::BookBackground => background_panel(ui, app),
                _ => {}
            },
        );
    });
}

fn combo<T: Copy + PartialEq>(ui: &mut egui::Ui, salt: &str, label: &str, cur: T, all: &[T], name: impl Fn(T) -> String) -> Option<T> {
    let mut out = None;
    ui.horizontal(|ui| {
        if !label.is_empty() {
            ui.label(crate::i18n::tr(label));
        }
        egui::ComboBox::from_id_salt(salt).selected_text(crate::i18n::tr(&name(cur)).to_string()).show_ui(ui, |ui| {
            for v in all {
                if ui.pick_label(*v == cur, crate::i18n::tr(&name(*v))).clicked() && *v != cur {
                    out = Some(*v);
                }
            }
        });
    });
    out
}

fn enum_key<T: Serialize>(v: T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

fn settings_panel(ui: &mut egui::Ui, app: &mut LccApp) {
    let ctx = ui.ctx().clone();
    let s = app.ui.book.book.settings.clone();
    let mut name = app.ui.book.book.name.clone();
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Name"));
        if ui.text_edit_singleline(&mut name).changed() {
            op(app, &ctx, "book.settings", json!({"name": name}));
        }
    });
    if let Some(k) = combo(ui, "book-kind", "Book", s.kind, &[lcc_book::BookKind::Pdf, lcc_book::BookKind::Jpeg], |k| match k {
        lcc_book::BookKind::Pdf => "PDF".into(),
        lcc_book::BookKind::Jpeg => "JPEG".into(),
    }) {
        op(app, &ctx, "book.settings", json!({"kind": enum_key(k)}));
    }
    let mut sizes: Vec<lcc_book::BookSize> = lcc_book::BookSize::PRESETS.to_vec();
    let custom = match s.size {
        lcc_book::BookSize::Custom { .. } => s.size,
        _ => lcc_book::BookSize::Custom { w: 9.0, h: 9.0 },
    };
    sizes.push(custom);
    if let Some(sz) = combo(ui, "book-size", "Size", s.size, &sizes, |b| b.label()) {
        let mut p = json!({"size": sz.key()});
        if let lcc_book::BookSize::Custom { w, h } = sz {
            *p.field_mut("width") = json!(w);
            *p.field_mut("height") = json!(h);
        }
        op(app, &ctx, "book.settings", p);
    }
    if let lcc_book::BookSize::Custom { mut w, mut h } = s.size {
        ui.horizontal(|ui| {
            let a = ui.add(egui::DragValue::new(&mut w).range(2.0..=40.0).speed(0.05).suffix(" in"));
            ui.label("×");
            let b = ui.add(egui::DragValue::new(&mut h).range(2.0..=40.0).speed(0.05).suffix(" in"));
            if a.changed() || b.changed() {
                op(app, &ctx, "book.settings", json!({"width": w, "height": h}));
            }
        });
    }
    if let Some(c) =
        combo(ui, "book-cover", "Cover", s.cover, &[lcc_book::CoverType::Hardcover, lcc_book::CoverType::Softcover, lcc_book::CoverType::None], |c| {
            match c {
                lcc_book::CoverType::Hardcover => "Hardcover",
                lcc_book::CoverType::Softcover => "Softcover",
                lcc_book::CoverType::None => lcc_brand::msgid("No Cover"),
            }
            .into()
        })
    {
        op(app, &ctx, "book.settings", json!({"cover": enum_key(c)}));
    }
    let mut paper = s.paper.clone();
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Paper"));
        let r = ui.add(egui::TextEdit::singleline(&mut paper).hint_text(crate::i18n::tr("e.g. Lustre, 148 gsm")));
        crate::access::label(&r, "Paper");
        if r.changed() {
            op(app, &ctx, "book.settings", json!({"paper": paper}));
        }
    });
    let mut q = s.jpeg_quality;
    if ui.add(egui::Slider::new(&mut q, 1..=100).text(crate::i18n::tr("JPEG Quality"))).changed() {
        op(app, &ctx, "book.settings", json!({"jpegQuality": q}));
    }
    let mut res = s.resolution;
    if ui.add(egui::Slider::new(&mut res, 72..=600).suffix(" ppi").text(crate::i18n::tr("File Resolution"))).changed() {
        op(app, &ctx, "book.settings", json!({"resolution": res}));
    }
    if let Some(sh) = combo(
        ui,
        "book-sharp",
        "Sharpening",
        s.sharpening,
        &[lcc_book::Sharpening::Off, lcc_book::Sharpening::Low, lcc_book::Sharpening::Standard, lcc_book::Sharpening::High],
        |v| format!("{v:?}"),
    ) {
        op(app, &ctx, "book.settings", json!({"sharpening": enum_key(sh)}));
    }
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Colour Profile"));
        ui.label(egui::RichText::new(&s.color_profile).weak());
    });
    let mut bleed = s.bleed;
    if ui.add(egui::Slider::new(&mut bleed, 0.0..=36.0).suffix(" pt").text(crate::i18n::tr("Bleed"))).changed() {
        op(app, &ctx, "book.settings", json!({"bleed": bleed}));
    }
    let mut codes = app.ui.book.book.text_codes;
    if crate::widgets::text_codes_checkbox(ui, "bookTextCodes", &mut codes) {
        op(app, &ctx, "book.settings", json!({"textCodes": codes.0}));
    }
}

fn auto_panel(ui: &mut egui::Ui, app: &mut LccApp) {
    let ctx = ui.ctx().clone();
    let names: Vec<String> = lcc_book::auto::builtin_presets().into_iter().map(|p| p.name).collect();
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Preset"));
        egui::ComboBox::from_id_salt("book-preset").selected_text(crate::i18n::tr(&app.ui.book.preset).to_string()).width(170.0).show_ui(ui, |ui| {
            for n in &names {
                if ui.pick_label(*n == app.ui.book.preset, crate::i18n::tr(n)).clicked() {
                    app.ui.book.preset = n.clone();
                }
            }
        });
    });
    ui.horizontal(|ui| {
        let a = ui.button(crate::i18n::tr("Auto Layout"));
        register(ui.ctx(), "book:autoLayout", a.rect);
        if a.clicked() {
            op(app, &ctx, "book.autoLayout", json!({}));
        }
        let c = ui.button(crate::i18n::tr("Clear Layout"));
        register(ui.ctx(), "book:clearLayout", c.rect);
        if c.clicked() {
            op(app, &ctx, "book.clearLayout", json!({}));
        }
    });
    ui.label(egui::RichText::new(crate::i18n::tr("Lays out the selected photos, or every photo in the filmstrip.")).small().weak());
}

fn page_panel(ui: &mut egui::Ui, app: &mut LccApp) {
    let ctx = ui.ctx().clone();
    let cur = app.ui.book.current;
    ui.label(egui::RichText::new(page_label(&app.ui.book.book, cur)).strong());
    ui.horizontal(|ui| {
        if ui.button(crate::i18n::tr("Add Page")).clicked() {
            op(app, &ctx, "book.addPage", json!({}));
        }
        if ui.button(crate::i18n::tr("Add Blank")).clicked() {
            op(app, &ctx, "book.addPage", json!({"blank": true}));
        }
        if matches!(cur, PageRef::Page(_)) && ui.button(crate::i18n::tr("Remove Page")).clicked() {
            op(app, &ctx, "book.removePage", json!({}));
        }
    });
    let n = app.ui.book.book.numbers.clone();
    let mut show = n.show;
    ui.horizontal(|ui| {
        if ui.checkbox(&mut show, crate::i18n::tr("Page Numbers")).changed() {
            op(app, &ctx, "book.pageNumbers", json!({"show": show}));
        }
        if let Some(p) = combo(ui, "book-numpos", "", n.position, &lcc_book::NumberPos::ALL, |p| p.label().into()) {
            op(app, &ctx, "book.pageNumbers", json!({"position": enum_key(p)}));
        }
    });
    if let PageRef::Page(i) = cur {
        let mut hide = app.ui.book.book.pages.get(i).is_some_and(|p| p.hide_number);
        ui.horizontal(|ui| {
            if ui.checkbox(&mut hide, crate::i18n::tr("Hide Number on This Page")).changed() {
                op(app, &ctx, "book.pageNumbers", json!({"page": i + 1, "hide": hide}));
            }
            if ui.button(crate::i18n::tr("Apply to All")).clicked() {
                op(app, &ctx, "book.pageNumbers", json!({"applyToAll": true}));
            }
        });
    }
}

fn guides_panel(ui: &mut egui::Ui, app: &mut LccApp) {
    let ctx = ui.ctx().clone();
    let g = app.ui.book.book.guides;
    for (key, label, v) in [
        ("show", "Show Guides", g.show),
        ("bleed", "Page Bleed", g.bleed),
        ("textSafe", lcc_brand::msgid("Text Safe Area"), g.text_safe),
        ("photoCells", lcc_brand::msgid("Photo Cells"), g.photo_cells),
        ("fillerText", lcc_brand::msgid("Filler Text"), g.filler_text),
    ] {
        let mut on = v;
        if ui.checkbox(&mut on, crate::i18n::tr(label)).changed() {
            op(app, &ctx, "book.guides", json!({key: on}));
        }
    }
}

fn selected_cell(app: &LccApp) -> Option<lcc_book::BookCell> {
    app.ui.book.cell.and_then(|i| app.ui.book.book.page(app.ui.book.current).and_then(|p| p.cells.get(i).cloned()))
}

fn cell_panel(ui: &mut egui::Ui, app: &mut LccApp) {
    let ctx = ui.ctx().clone();
    let Some(c) = selected_cell(app) else {
        ui.label(egui::RichText::new(crate::i18n::tr("Click a cell on a page to edit it.")).weak());
        return;
    };
    let mut pad = c.padding;
    let mut linked = pad.linked;
    if ui.checkbox(&mut linked, crate::i18n::tr("Link All Sides")).changed() {
        op(app, &ctx, "book.cell", json!({"linked": linked}));
    }
    if pad.linked {
        let mut v = pad.top;
        if ui.add(egui::Slider::new(&mut v, 0.0..=144.0).suffix(" pt").text(crate::i18n::tr("Padding"))).changed() {
            op(app, &ctx, "book.cell", json!({"padding": v}));
        }
    } else {
        let mut changed = false;
        for (label, v) in [("Top", &mut pad.top), ("Right", &mut pad.right), ("Bottom", &mut pad.bottom), ("Left", &mut pad.left)] {
            changed |= ui.add(egui::Slider::new(v, 0.0..=144.0).suffix(" pt").text(crate::i18n::tr(label))).changed();
        }
        if changed {
            op(app, &ctx, "book.cell", json!({"padding": {"top": pad.top, "right": pad.right, "bottom": pad.bottom, "left": pad.left}}));
        }
    }
    if let CellContent::Photo { fill, zoom, pan, photo, .. } = c.content {
        let mut f = fill;
        if ui.checkbox(&mut f, crate::i18n::tr("Zoom to Fill")).changed() {
            op(app, &ctx, "book.cell", json!({"fill": f}));
        }
        let mut z = zoom;
        if ui.add(egui::Slider::new(&mut z, 1.0..=10.0).logarithmic(true).text(crate::i18n::tr("Zoom"))).changed() {
            op(app, &ctx, "book.cell", json!({"zoom": z}));
        }
        let (mut px, mut py) = (pan[0], pan[1]);
        let a = ui.add(egui::Slider::new(&mut px, -1.0..=1.0).text(crate::i18n::tr("Pan X")));
        let b = ui.add(egui::Slider::new(&mut py, -1.0..=1.0).text(crate::i18n::tr("Pan Y")));
        if a.changed() || b.changed() {
            op(app, &ctx, "book.cell", json!({"pan": [px, py]}));
        }
        ui.label(egui::RichText::new(crate::i18n::tr("Alt-drag a photo to pan it; drag it onto another cell to swap.")).small().weak());
        if photo.is_some() && ui.button(crate::i18n::tr("Remove Photo from Cell")).clicked() {
            op(app, &ctx, "book.place", json!({"photo": null}));
        }
    }
}

fn text_panel(ui: &mut egui::Ui, app: &mut LccApp) {
    let ctx = ui.ctx().clone();
    match selected_cell(app).map(|c| c.content) {
        Some(CellContent::Text { mut text, .. }) => {
            ui.label(crate::i18n::tr("Cell Text (tokens like {Title} work)"));
            let out = egui::TextEdit::multiline(&mut text).desired_rows(4).desired_width(f32::INFINITY).show(ui);
            remember_caret(app, TypeTarget::Cell, &out);
            let r = out.response.response;
            crate::access::label(&r, "Cell Text");
            if r.changed() {
                op(app, &ctx, "book.text", json!({"text": text}));
            }
        }
        Some(CellContent::Photo { text: pt, .. }) => {
            let mut on = pt.is_some();
            if ui.checkbox(&mut on, crate::i18n::tr("Photo Text")).changed() {
                op(app, &ctx, "book.photoText", json!({"enabled": on}));
                app.ui.book.type_target = TypeTarget::PhotoText;
            }
            if let Some(pt) = pt {
                let mut text = pt.text.clone();
                let out = egui::TextEdit::singleline(&mut text).hint_text("{Title}").show(ui);
                remember_caret(app, TypeTarget::PhotoText, &out);
                let r = out.response.response;
                crate::access::label(&r, "Photo Text");
                if r.changed() {
                    op(app, &ctx, "book.photoText", json!({"text": text}));
                }
                ui.horizontal_wrapped(|ui| {
                    for tok in ["{Title}", "{Caption}", "{Filename}", "{Date}", "{Exposure}", "{Camera}"] {
                        if ui.small_button(tok).clicked() {
                            op(app, &ctx, "book.photoText", json!({"text": tok}));
                        }
                    }
                });
                if let Some(pos) = combo(
                    ui,
                    "book-ptpos",
                    "Align",
                    pt.position,
                    &[lcc_book::PhotoTextPos::Above, lcc_book::PhotoTextPos::Below, lcc_book::PhotoTextPos::Over],
                    |p| format!("{p:?}"),
                ) {
                    op(app, &ctx, "book.photoText", json!({"position": enum_key(pos)}));
                }
                let mut off = pt.offset;
                if ui.add(egui::Slider::new(&mut off, -72.0..=144.0).suffix(" pt").text(crate::i18n::tr("Offset"))).changed() {
                    op(app, &ctx, "book.photoText", json!({"offset": off}));
                }
            }
        }
        None => {}
    }
    ui.separator();
    let pt = app.ui.book.book.page(app.ui.book.current).and_then(|p| p.text.clone());
    let mut on = pt.is_some();
    if ui.checkbox(&mut on, crate::i18n::tr("Page Text")).changed() {
        op(app, &ctx, "book.pageText", json!({"enabled": on}));
        app.ui.book.type_target = TypeTarget::PageText;
    }
    if let Some(pt) = pt {
        let mut text = pt.text.clone();
        let out = egui::TextEdit::multiline(&mut text).desired_rows(2).desired_width(f32::INFINITY).show(ui);
        remember_caret(app, TypeTarget::PageText, &out);
        let r = out.response.response;
        crate::access::label(&r, "Page Text");
        if r.changed() {
            op(app, &ctx, "book.pageText", json!({"text": text}));
        }
        if let Some(pos) =
            combo(ui, "book-pgpos", "Align", pt.position, &[lcc_book::PageTextPos::Top, lcc_book::PageTextPos::Bottom], |p| format!("{p:?}"))
        {
            op(app, &ctx, "book.pageText", json!({"position": enum_key(pos)}));
        }
        let mut off = pt.offset;
        if ui.add(egui::Slider::new(&mut off, 0.0..=288.0).suffix(" pt").text(crate::i18n::tr("Offset"))).changed() {
            op(app, &ctx, "book.pageText", json!({"offset": off}));
        }
    }
}

fn remember_caret(app: &mut LccApp, target: TypeTarget, out: &egui::text_edit::TextEditOutput) {
    if out.response.response.has_focus()
        && let Some(c) = out.cursor_range
        && let Ok(i) = u32::try_from(c.primary.index.0)
    {
        app.ui.book.kern_caret = Some((target, i));
    }
}

fn type_style(app: &LccApp) -> Option<lcc_book::TypeStyle> {
    let st = &app.ui.book;
    match st.type_target {
        TypeTarget::Numbers => Some(st.book.numbers.style.clone()),
        TypeTarget::PageText => st.book.page(st.current).and_then(|p| p.text.as_ref()).map(|t| t.style.clone()),
        TypeTarget::Cell | TypeTarget::PhotoText => match selected_cell(app)?.content {
            CellContent::Text { style, .. } => Some(style),
            CellContent::Photo { text, .. } => text.map(|t| t.style),
        },
    }
}

fn type_panel(ui: &mut egui::Ui, app: &mut LccApp) {
    let ctx = ui.ctx().clone();
    let targets = [TypeTarget::Cell, TypeTarget::PhotoText, TypeTarget::PageText, TypeTarget::Numbers];
    if let Some(t) = combo(ui, "book-typetarget", "Edit", app.ui.book.type_target, &targets, |t| t.label().into()) {
        app.ui.book.type_target = t;
    }
    let target = app.ui.book.type_target.key();
    let Some(s) = type_style(app) else {
        ui.label(egui::RichText::new(crate::i18n::tr("Select a text cell, or turn on photo or page text.")).weak());
        return;
    };
    let set = |app: &mut LccApp, patch: Value| op(app, &ctx, "book.type", json!({"target": target, "style": patch}));

    let mut presets: Vec<String> = lcc_book::text::builtin_presets().into_iter().map(|p| p.name).collect();
    presets.extend(app.ui.book.book.text_presets.iter().map(|p| p.name.clone()));
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Text Style Preset"));
        egui::ComboBox::from_id_salt("book-tpreset").selected_text("…").show_ui(ui, |ui| {
            for n in &presets {
                if ui.pick_label(false, n).clicked() {
                    op(app, &ctx, "book.type", json!({"target": target, "preset": n}));
                }
            }
            ui.separator();
            if ui.pick_label(false, crate::i18n::tr("Save Current Settings as New Preset")).clicked() {
                let name = crate::i18n::tr_format!("Style {n}", n = app.ui.book.book.text_presets.len() + 1);
                op(app, &ctx, "book.textPreset", json!({"name": name, "style": s}));
            }
        });
    });
    let families = font_families();
    let font_label = if s.font.is_empty() { crate::i18n::tr("Inter (default)").to_string() } else { s.font.clone() };
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Font"));
        egui::ComboBox::from_id_salt("book-font").selected_text(font_label).width(170.0).height(300.0).show_ui(ui, |ui| {
            if ui.pick_label(s.font.is_empty(), crate::i18n::tr("Inter (default)")).clicked() {
                set(app, json!({"font": ""}));
            }
            for f in &families {
                if ui.pick_label(*f == s.font, f).clicked() {
                    set(app, json!({"font": f}));
                }
            }
        });
    });
    if let Some(fs) = combo(ui, "book-fstyle", "Style", s.style, &lcc_book::FontStyle::ALL, |f| f.label().into()) {
        set(app, json!({"style": enum_key(fs)}));
    }
    let mut v = s.size;
    if ui.add(egui::Slider::new(&mut v, 1.0..=200.0).logarithmic(true).suffix(" pt").text(crate::i18n::tr("Size"))).changed() {
        set(app, json!({"size": v}));
    }
    let mut o = s.opacity * 100.0;
    if ui.add(egui::Slider::new(&mut o, 0.0..=100.0).suffix(" %").text(crate::i18n::tr("Opacity"))).changed() {
        set(app, json!({"opacity": o / 100.0}));
    }
    let mut col = s.color;
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Character Color"));
        let r = crate::color_readout::on_picker(ui.color_edit_button_srgb(&mut col), col);
        crate::access::label(&r, "Character Color");
        if r.changed() {
            set(app, json!({"color": col}));
        }
    });
    let mut tr = s.tracking;
    if ui.add(egui::Slider::new(&mut tr, -200.0..=1000.0).text(crate::i18n::tr("book text|Tracking"))).changed() {
        set(app, json!({"tracking": tr}));
    }
    let mut bl = s.baseline;
    if ui.add(egui::Slider::new(&mut bl, -72.0..=72.0).suffix(" pt").text(crate::i18n::tr("Baseline"))).changed() {
        set(app, json!({"baseline": bl}));
    }
    let mut auto = s.leading.is_none();
    let mut lead = s.leading.unwrap_or(s.size * 1.2);
    ui.horizontal(|ui| {
        if ui.checkbox(&mut auto, crate::i18n::tr("Auto Leading")).changed() {
            set(app, json!({"leading": if auto { Value::Null } else { json!(lead) }}));
        }
    });
    if !auto && ui.add(egui::Slider::new(&mut lead, 1.0..=300.0).suffix(" pt").text(crate::i18n::tr("Leading"))).changed() {
        set(app, json!({"leading": lead}));
    }
    if let Some(kk) =
        combo(ui, "book-kern", "Kerning", s.kerning, &[lcc_book::Kerning::Metrics, lcc_book::Kerning::Optical, lcc_book::Kerning::Off], |k| {
            format!("{k:?}")
        })
    {
        set(app, json!({"kerning": enum_key(kk)}));
    }

    match app.ui.book.kern_caret {
        Some((t, caret)) if t == app.ui.book.type_target && caret > 0 => {
            let at = caret - 1;
            let mut k = s.kern_at(at);
            let r = ui.add(egui::Slider::new(&mut k, -500.0..=500.0).text(crate::i18n::tr("Pair Kerning")));
            crate::access::label(&r, "Pair Kerning");
            if r.changed() {
                op(app, &ctx, "book.type", json!({"target": target, "kern": {"at": at, "amount": k.round()}}));
            }
        }
        _ => {
            ui.label(egui::RichText::new(crate::i18n::tr("Place the text cursor between two characters to kern them.")).weak());
        }
    }
    if !s.kerns.is_empty() && ui.small_button(crate::i18n::tr("Clear Pair Kerning")).clicked() {
        op(app, &ctx, "book.type", json!({"target": target, "clearKerns": true}));
    }
    let mut cols = s.columns;
    if ui.add(egui::Slider::new(&mut cols, 1..=6).text(crate::i18n::tr("Columns"))).changed() {
        set(app, json!({"columns": cols}));
    }
    let mut gut = s.gutter;
    if ui.add(egui::Slider::new(&mut gut, 0.0..=72.0).suffix(" pt").text(crate::i18n::tr("Gutter"))).changed() {
        set(app, json!({"gutter": gut}));
    }
    ui.horizontal(|ui| {
        for (a, l) in
            [(lcc_book::HAlign::Left, "⇤"), (lcc_book::HAlign::Center, "↔"), (lcc_book::HAlign::Right, "⇥"), (lcc_book::HAlign::Justify, "☰")]
        {
            if ui.pick_label(s.align == a, l).on_hover_text(crate::i18n::tr(&format!("{a:?}")).to_string()).clicked() {
                set(app, json!({"align": enum_key(a)}));
            }
        }
        ui.separator();
        for (a, l) in [(lcc_book::VAlign::Top, "⤒"), (lcc_book::VAlign::Middle, "↕"), (lcc_book::VAlign::Bottom, "⤓")] {
            if ui.pick_label(s.valign == a, l).on_hover_text(crate::i18n::tr(&format!("{a:?}")).to_string()).clicked() {
                set(app, json!({"valign": enum_key(a)}));
            }
        }
    });
}

fn background_panel(ui: &mut egui::Ui, app: &mut LccApp) {
    let ctx = ui.ctx().clone();
    let cur = app.ui.book.current;
    let own = app.ui.book.book.page(cur).is_some_and(|p| p.background.is_some());
    let mut all = !own;
    if ui.checkbox(&mut all, crate::i18n::tr("Apply Background Globally")).changed() {
        if all {
            op(app, &ctx, "book.background", json!({"page": page_json(cur), "clear": true}));
        } else {
            op(app, &ctx, "book.background", json!({"page": page_json(cur)}));
        }
    }
    let bg = app.ui.book.book.background_of(cur).clone();
    let target = if own { json!({"page": page_json(cur)}) } else { json!({}) };
    let set = |app: &mut LccApp, patch: Value| {
        let mut p = target.clone();
        if let (Some(o), Some(x)) = (p.as_object_mut(), patch.as_object()) {
            o.extend(x.clone());
        }
        op(app, &ctx, "book.background", p);
    };
    let mut col = bg.color;
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Background Color"));
        let r = crate::color_readout::on_picker(ui.color_edit_button_srgb(&mut col), col);
        crate::access::label(&r, "Background Color");
        if r.changed() {
            set(app, json!({"color": col}));
        }
    });
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Photo"));
        match &bg.photo {
            Some(id) => {
                ui.label(photo_info(app, id, app.ui.book.book.text_codes).filename);
                if ui.small_button("✕").clicked() {
                    set(app, json!({"photo": null}));
                }
            }
            None => {
                if ui.button(crate::i18n::tr("Use Selected Photo")).clicked()
                    && let Some(a) = app.session.active()
                {
                    set(app, json!({"photo": a.0.to_string()}));
                }
            }
        }
    });
    let mut po = bg.photo_opacity * 100.0;
    if ui.add(egui::Slider::new(&mut po, 0.0..=100.0).suffix(" %").text(crate::i18n::tr("Photo Opacity"))).changed() {
        set(app, json!({"photoOpacity": po / 100.0}));
    }

    let graphic_label = |g: lcc_book::Graphic| if g == lcc_book::Graphic::Frame { "book graphic|Frame".into() } else { g.label().into() };
    if let Some(g) = combo(ui, "book-graphic", "Graphic", bg.graphic, &lcc_book::Graphic::ALL, graphic_label) {
        set(app, json!({"graphic": enum_key(g)}));
    }
    let mut gc = bg.graphic_color;
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Graphic Color"));
        let r = crate::color_readout::on_picker(ui.color_edit_button_srgb(&mut gc), gc);
        crate::access::label(&r, "Graphic Color");
        if r.changed() {
            set(app, json!({"graphicColor": gc}));
        }
    });
    let mut go = bg.graphic_opacity * 100.0;
    if ui.add(egui::Slider::new(&mut go, 0.0..=100.0).suffix(" %").text(crate::i18n::tr("Graphic Opacity"))).changed() {
        set(app, json!({"graphicOpacity": go / 100.0}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::Headless;
    use std::time::Duration;

    const T: Duration = Duration::from_secs(30);

    fn demo() -> Headless {
        let app = LccApp::new(lcc_engine::Session::with_demo(), crate::Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, [1500.0, 950.0], 1.0);
        h.settle(Duration::from_secs(120));
        h
    }

    fn exports_one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn run(h: &mut Headless, id: &str, params: Value) -> Value {
        let r = h.request("engine.execute", json!({"command": id, "params": params}), T);
        assert_eq!(r["ok"], true, "{id}: {r}");
        h.step();
        r["result"].clone()
    }

    fn small_book(h: &mut Headless) {
        run(h, "book.settings", json!({"size": "smallSquare", "resolution": 72}));
    }

    #[test]
    fn book_preferences_shape_a_new_book() {
        let _turn = exports_one_at_a_time();
        let mut h = demo();
        run(&mut h, "module.book", json!({}));
        run(&mut h, "book.preferences", json!({"zoomToFill": false, "fillerText": false, "captionSafeArea": false, "autofill": true}));
        run(&mut h, "book.new", json!({}));
        let b = &h.app.ui.book.book;
        assert!(!b.pages.is_empty(), "auto-fill laid the photos out");
        assert!(!b.guides.filler_text && !b.guides.text_safe);
        let fills: Vec<bool> = b
            .pages
            .iter()
            .flat_map(|p| p.cells.iter())
            .filter_map(|c| if let CellContent::Photo { fill, .. } = &c.content { Some(*fill) } else { None })
            .collect();
        assert!(!fills.is_empty() && fills.iter().all(|f| !f));

        run(&mut h, "book.preferences", json!({"zoomToFill": true, "fillerText": true, "captionSafeArea": true, "autofill": false}));
        run(&mut h, "book.new", json!({}));
        assert!(h.app.ui.book.book.pages.is_empty());
        assert!(h.app.ui.book.book.guides.filler_text && h.app.ui.book.book.guides.text_safe);
    }

    #[test]
    fn book_module_lays_out_edits_and_exports() {
        let dir = lcc_testkit::TempDir::new("book-ui-test");
        let _turn = exports_one_at_a_time();
        let mut h = demo();
        run(&mut h, "module.book", json!({}));
        small_book(&mut h);
        let r = run(&mut h, "book.autoLayout", json!({"preset": "Two Per Page"}));
        assert!(r["pages"].as_u64().unwrap() >= 1, "{r}");
        h.settle(Duration::from_secs(60));
        assert!(h.app.widgets.iter().any(|(w, _)| w == "book:page:1"));
        run(&mut h, "book.view", json!({"mode": "spread"}));
        run(&mut h, "book.select", json!({"page": 1, "cell": 0}));
        run(&mut h, "book.cell", json!({"zoom": 1.5, "padding": 4}));
        run(&mut h, "book.photoText", json!({"text": "{Filename}"}));
        run(&mut h, "book.addPage", json!({"template": "text-page"}));
        run(&mut h, "book.select", json!({"cell": 0}));
        run(&mut h, "book.text", json!({"text": "A day by the sea"}));
        run(&mut h, "book.type", json!({"style": {"size": 20, "columns": 2}}));
        run(&mut h, "book.background", json!({"color": "#f4efe6", "graphic": "corners"}));
        run(&mut h, "book.pageNumbers", json!({"show": true}));
        run(&mut h, "book.undo", json!({}));
        assert!(!h.app.ui.book.book.numbers.show);
        run(&mut h, "book.redo", json!({}));
        assert!(h.app.ui.book.book.numbers.show);
        let doc = lcc_book::layoutdoc::to_layout(&h.app.ui.book.book);
        let saved = run(&mut h, "creation.save", json!({"kind": "book", "name": "Test Book", "document": serde_json::to_value(&doc).unwrap()}));
        let cid = saved["id"].as_u64().unwrap();
        let pages = h.app.ui.book.book.pages.len();
        run(&mut h, "book.clearLayout", json!({}));
        let r = run(&mut h, "book.open", json!({"id": cid}));
        assert_eq!(r["pages"].as_u64().unwrap() as usize, pages, "{r}");
        for v in BookView::ALL {
            run(&mut h, "book.view", json!({"mode": v.key()}));
            h.step();
        }

        let bad = h.request("engine.execute", json!({"command": "book.cell", "params": {"page": 1, "cell": 0, "zoom": "x"}}), T);
        assert_eq!(bad["ok"], false);
        let pdf = dir.join("b.pdf");
        let r = run(&mut h, "book.export", json!({"path": pdf.to_string_lossy(), "wait": true}));
        let f = r["files"][0].as_str().unwrap().to_string();
        let bytes = std::fs::read(&f).unwrap();
        assert!(bytes.starts_with(b"%PDF-"));
        let r = run(&mut h, "book.export", json!({"path": dir.join("pages").to_string_lossy(), "kind": "jpeg", "wait": true}));
        assert!(r["files"].as_array().unwrap().len() >= 3, "{r}");

        // too large for this computer: a script gets the figures, the button and the menu a dialog, and nothing starts
        h.app.run("app.jobMemoryOverride", json!({"class": "render", "gib": 0.000001})).unwrap();
        let over = dir.join("over.pdf");
        let e = h.app.run_typed("book.export", json!({"path": over.to_string_lossy()})).unwrap_err();
        assert_eq!(e.kind, lcc_engine::ErrorKind::ResourceLimit, "{e}");
        assert_eq!(h.app.ui.dialog, None, "a script opens nothing");
        let asked = h.app.run("book.export", json!({"path": over.to_string_lossy()})).unwrap();
        assert_eq!(asked, json!({"asked": true, "dialog": "jobRefusal"}));
        h.app.ui.dialog = None;
        assert!(!over.exists() && !with_status(|s| s.running));
        // with no path, too: refused before a file name is asked for
        let names = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (count, answer) = (names.clone(), dir.join("picked.pdf").to_string_lossy().into_owned());
        h.app.services.picker = Some(Box::new(move |_| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(Ok(vec![answer.clone()])).map_err(|e| e.to_string())?;
            Ok(rx)
        }));
        assert_eq!(h.app.run("book.export", json!({})).unwrap()["dialog"], "jobRefusal");
        assert_eq!(names.load(std::sync::atomic::Ordering::SeqCst), 0);
        h.app.ui.dialog = None;
        // the 600 dpi export below is estimated at more than the 8 GiB a 16 GB computer grants a render
        h.app.run("app.jobMemoryOverride", json!({"class": "render", "gib": 16})).unwrap();
        // the warning of an export started from the save window is said
        let largest = h.app.ui.book.book.clone();
        run(&mut h, "book.select", json!({"page": 1, "cell": 0}));
        run(&mut h, "book.cell", json!({"zoom": 10}));
        run(&mut h, "book.settings", json!({"resolution": 600, "cover": "none"}));
        // only the page with the too-small photo: at 600 dpi the whole book takes minutes on a slow runner
        h.app.ui.book.book.pages.truncate(1);
        assert_eq!(h.app.run("book.export", json!({})).unwrap()["waiting"], "dialog");
        h.step();
        let shown = h.app.ui.toast().map(|t| t.text.clone()).unwrap_or_default();
        assert!(shown.contains("below the resolution"), "{shown:?}");
        assert!(h.step_until(Duration::from_secs(120), |_| !with_status(|s| s.running)));
        let result = with_status(|s| s.result.clone());
        assert!(matches!(result, Some(Ok(_))), "the export from the save window should succeed: {result:?}");
        h.app.ui.book.book = largest;
        h.app.services.picker = None;

        {
            let _gate = test_gate().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let r = run(&mut h, "book.export", json!({"path": dir.join("c.pdf").to_string_lossy()}));
            let id = r["taskId"].as_u64().unwrap();
            let rows = h.app.session.activity.list();
            assert!(rows.iter().any(|t| t.id == id && t.kind == "export" && t.label == "Exporting book"), "{rows:?}");
        }
        let t0 = std::time::Instant::now();
        while with_status(|s| s.running) && t0.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(h.app.session.activity.list().iter().all(|t| t.label != "Exporting book"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn book_export_refuses_to_overwrite_an_original() {
        let dir = lcc_testkit::TempDir::new("book-guard");
        let _turn = exports_one_at_a_time();
        let mut h = demo();
        run(&mut h, "module.book", json!({}));
        small_book(&mut h);
        run(&mut h, "book.autoLayout", json!({"preset": "Two Per Page"}));
        std::fs::create_dir_all(&dir).unwrap();
        let orig = dir.join("scan.pdf");
        std::fs::write(&orig, b"original").unwrap();
        std::fs::write(dir.join("scan.xmp"), b"<x/>").unwrap();
        let id = h.app.session.catalog.alloc_photo_id();
        let p =
            lcc_catalog::Photo::new(id, lcc_catalog::Source::File { path: orig.to_string_lossy().into() }, "scan.pdf", "PDF", 60, 40, "2026-01-01");
        h.app.session.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let r = h.app.run("book.export", json!({"path": orig.to_string_lossy(), "wait": true}));
        assert!(r.is_err(), "{r:?}");
        assert_eq!(std::fs::read(&orig).unwrap(), b"original");

        let r = h.app.run("book.export", json!({"path": dir.join("scan.xmp").to_string_lossy(), "wait": true}));
        assert!(r.is_err(), "{r:?}");
        assert_eq!(std::fs::read(&orig).unwrap(), b"original");
        assert_eq!(std::fs::read(dir.join("scan.xmp")).unwrap(), b"<x/>");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn header_bar_and_info_overlay_follow_their_menu_toggles() {
        let mut h = demo();
        run(&mut h, "module.book", json!({}));
        run(&mut h, "book.autoLayout", json!({"preset": "Two Per Page"}));
        h.settle(Duration::from_secs(60));
        let on = |h: &Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
        assert!(!on(&h, "book:header") && !on(&h, "book:info"), "both start hidden");
        assert_eq!(crate::menubar::checked(&h.app, "book.headerBar"), Some(false));

        run(&mut h, "book.headerBar", json!({}));
        run(&mut h, "book.infoOverlay", json!({}));
        h.settle(Duration::from_secs(60));
        assert_eq!(crate::menubar::checked(&h.app, "book.headerBar"), Some(true));
        assert!(on(&h, "book:header") && on(&h, "book:info"));

        let b = &h.app.ui.book;
        assert!(header_text(b).starts_with(crate::i18n::tr("Unsaved Book")), "{}", header_text(b));
        assert!(header_text(b).ends_with(&b.book.pages.len().to_string()));
        let mut named = b.clone();
        named.creation = Some(7);
        named.book.name = "Holiday".into();
        assert!(header_text(&named).starts_with("Holiday"));
        let rows = info_rows(b);
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().any(|r| r.text.contains("PDF")));

        let back: BookUi = serde_json::from_str(&serde_json::to_string(b).unwrap()).unwrap();
        assert!(back.header_bar && back.info_overlay);
        assert!(!serde_json::from_str::<BookUi>("{}").unwrap().header_bar);

        run(&mut h, "book.headerBar", json!({"on": false}));
        h.settle(Duration::from_secs(60));
        assert!(!on(&h, "book:header") && on(&h, "book:info"));
    }

    /// A source whose every photo is a flat colour: the export tests care about the files, not the pictures.
    #[cfg(not(target_arch = "wasm32"))]
    struct Flat;
    #[cfg(not(target_arch = "wasm32"))]
    impl lcc_layout::render::PhotoSource for Flat {
        fn image(&self, _: &str, _: usize) -> Result<lcc_raster::Rgba8, String> {
            Ok(lcc_raster::Rgba8::filled(40, 30, [200, 30, 30, 255]))
        }
        fn info(&self, _: &str) -> lcc_layout::tokens::PhotoInfo {
            lcc_layout::tokens::PhotoInfo::default()
        }
    }

    /// A three-page book (no covers) at a low resolution, named `name`.
    #[cfg(not(target_arch = "wasm32"))]
    fn three_pages(name: &str) -> Book {
        let mut b = Book { name: name.into(), ..Book::default() };
        b.settings.cover = lcc_book::CoverType::None;
        b.settings.resolution = 72;
        for _ in 0..3 {
            b.pages.push(lcc_book::templates::page("1-full").unwrap());
        }
        b
    }

    /// `write_export` with the writer `write`, the guard `guard`, and a progress that answers `go(page)`.
    #[cfg(not(target_arch = "wasm32"))]
    fn export_with(
        book: &Book,
        kind: lcc_book::BookKind,
        path: &str,
        guard: &lcc_engine::originals::OriginalGuard,
        write: &dyn Fn(&str, &[u8]) -> Result<(), String>,
        drawn: &std::cell::Cell<usize>,
        go: &dyn Fn(usize) -> bool,
    ) -> Result<Vec<String>, ExportStop> {
        let mut engine = lcc_text::TextEngine::new();
        let mut progress = |done: usize, _total: usize| {
            drawn.set(drawn.get().max(done + 1));
            go(done)
        };
        write_export(book, kind, path, guard, write, &Flat, &mut engine, &mut progress)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn export_checks_every_target_before_drawing_and_new_names_too() {
        let dir = lcc_testkit::TempDir::new("book-export-targets");
        std::fs::create_dir_all(&dir).unwrap();
        let book = three_pages("Trip");
        let folder = format!("{}/", dir.display());
        // a catalogued original that is missing from disk, named like the second page file: the file would be
        // read as that photo (a new file the guard refused only when it was already there before)
        let mut guard = lcc_engine::originals::OriginalGuard::default();
        guard.add(&dir.join("Trip-002.jpg"), "IMG_2.JPG");
        let drawn = std::cell::Cell::new(0);
        let r = export_with(&book, lcc_book::BookKind::Jpeg, &folder, &guard, &lcc_engine::export::write_file, &drawn, &|_| true);
        let stop = r.unwrap_err();
        assert!(stop.why.contains("IMG_2.JPG"), "{stop:?}");
        assert!(stop.written.is_empty() && !stop.cancelled, "{stop:?}");
        assert_eq!(drawn.get(), 0, "no page was drawn for a set that could not be written");
        assert!(!dir.join("Trip-001.jpg").exists(), "the page before the refused one was not written either");

        // the same for a PDF named like a missing original
        let mut guard = lcc_engine::originals::OriginalGuard::default();
        guard.add(&dir.join("Trip.pdf"), "SCAN.PDF");
        let pdf = dir.join("Trip.pdf").to_string_lossy().into_owned();
        let r = export_with(&book, lcc_book::BookKind::Pdf, &pdf, &guard, &lcc_engine::export::write_file, &drawn, &|_| true);
        assert!(r.unwrap_err().why.contains("SCAN.PDF"));
        assert!(!dir.join("Trip.pdf").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn export_never_touches_a_neighbouring_part_file_and_leaves_none() {
        let dir = lcc_testkit::TempDir::new("book-export-part");
        std::fs::create_dir_all(&dir).unwrap();
        // the user's own file, named as the old staging file of Trip.pdf was
        std::fs::write(dir.join("Trip.part"), b"mine").unwrap();
        let book = three_pages("Trip");
        let pdf = dir.join("Trip.pdf").to_string_lossy().into_owned();
        let guard = lcc_engine::originals::OriginalGuard::default();
        let drawn = std::cell::Cell::new(0);
        let files = export_with(&book, lcc_book::BookKind::Pdf, &pdf, &guard, &lcc_engine::export::write_file, &drawn, &|_| true).unwrap();
        assert_eq!(files, vec![pdf.clone()]);
        assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF-"));
        assert_eq!(std::fs::read(dir.join("Trip.part")).unwrap(), b"mine");

        // a write that fails: no file of any name is left behind by the export
        let failing = |_: &str, _: &[u8]| -> Result<(), String> { Err("disk full".into()) };
        let count = || std::fs::read_dir(&dir).unwrap().count();
        let before = count();
        let other = dir.join("Other.pdf").to_string_lossy().into_owned();
        let stop = export_with(&book, lcc_book::BookKind::Pdf, &other, &guard, &failing, &drawn, &|_| true).unwrap_err();
        assert!(stop.why.contains("disk full"), "{stop:?}");
        assert_eq!(count(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_jpeg_export_that_stops_part_way_names_what_it_wrote() {
        let dir = lcc_testkit::TempDir::new("book-export-partial");
        std::fs::create_dir_all(&dir).unwrap();
        let book = three_pages("Trip");
        let folder = format!("{}/", dir.display());
        let guard = lcc_engine::originals::OriginalGuard::default();
        let drawn = std::cell::Cell::new(0);

        // the second page's file cannot be written
        let calls = std::cell::Cell::new(0);
        let flaky = |path: &str, bytes: &[u8]| -> Result<(), String> {
            calls.set(calls.get() + 1);
            if calls.get() == 2 { Err("the disk is full".into()) } else { lcc_engine::export::write_file(path, bytes) }
        };
        let stop = export_with(&book, lcc_book::BookKind::Jpeg, &folder, &guard, &flaky, &drawn, &|_| true).unwrap_err();
        assert_eq!(stop.written.len(), 1, "{stop:?}");
        assert!(!stop.cancelled);
        let said = stop.message();
        assert!(said.contains("the disk is full") && said.contains("1 of 3 page files"), "{said}");
        assert!(dir.join("Trip-001.jpg").exists() && !dir.join("Trip-002.jpg").exists());
        let leftovers =
            std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).filter(|e| !e.file_name().to_string_lossy().ends_with(".jpg")).count();
        assert_eq!(leftovers, 0, "no staging file is left behind");

        // a cancel while the second page is next: a cancel, with the first page named
        let stop =
            export_with(&book, lcc_book::BookKind::Jpeg, &folder, &guard, &lcc_engine::export::write_file, &drawn, &|done| done < 1).unwrap_err();
        assert!(stop.cancelled && stop.written.len() == 1, "{stop:?}");
        assert!(stop.message().starts_with("the book export was cancelled"), "{}", stop.message());

        // a cancel of a PDF writes nothing
        let pdf = dir.join("Trip.pdf").to_string_lossy().into_owned();
        let stop = export_with(&book, lcc_book::BookKind::Pdf, &pdf, &guard, &lcc_engine::export::write_file, &drawn, &|done| done < 1).unwrap_err();
        assert!(stop.cancelled && stop.written.is_empty());
        assert!(!dir.join("Trip.pdf").exists());

        // an export that finished is reported as it is: all three pages
        let files = export_with(&book, lcc_book::BookKind::Jpeg, &folder, &guard, &lcc_engine::export::write_file, &drawn, &|_| true).unwrap();
        assert_eq!(files.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn book_export_output_counts_the_page_pipeline() {
        let mut book = three_pages("Trip");
        book.settings.resolution = 300;
        book.settings.bleed = 9.0;
        let held = |kind, book: &Book| match export_output(book, kind).unwrap() {
            JobOutput::Book { working, kept_per_page } => (working, kept_per_page),
            other => panic!("{other:?}"),
        };
        // the page the export draws: a PDF's with its bleed, a JPEG's trim only
        let (pw, ph) = lcc_book::render::export_dims(&book, true).unwrap();
        let (jw, jh) = lcc_book::render::export_dims(&book, false).unwrap();
        assert!(pw > jw && ph > jh);
        let (pdf_working, pdf_kept) = held(lcc_book::BookKind::Pdf, &book);
        let (jpg_working, jpg_kept) = held(lcc_book::BookKind::Jpeg, &book);
        let per_px = lcc_book::render::EXPORT_BYTES_PER_PIXEL as u64;
        // at least the page pipeline, and no less than the old half a byte a pixel of encoded page + one bitmap
        assert!(pdf_working >= (pw * ph) as u64 * per_px && jpg_working >= (jw * jh) as u64 * per_px);
        assert!(pdf_working > (pw * ph) as u64 * 4 + (pw * ph) as u64 / 2);
        // The sharpening's band of working planes is counted beside the page pipeline, and only where it is the larger
        // of the two (they are not live together: the photo layer is gone when the page is sharpened).
        let old = |book: &Book, w: usize, h: usize| {
            let px = (w * h) as u64;
            px * per_px + px * encoded_bytes_per_pixel(book.settings.jpeg_quality)
        };
        let working_of = |book: &Book| {
            let (w, h) = lcc_book::render::export_dims(book, false).unwrap();
            (held(lcc_book::BookKind::Jpeg, book).0, w, h)
        };
        // off: the figure is the pipeline's, as before the sharpening was banded
        let mut off = book.clone();
        off.settings.sharpening = lcc_book::Sharpening::Off;
        let (w, h, wk) = (jw, jh, held(lcc_book::BookKind::Jpeg, &off).0);
        assert_eq!(wk, old(&off, w, h));
        // a big page (52 MP): the band is far under the pipeline's 12 bytes a pixel, so the figure is unchanged
        let mut big = book.clone();
        big.settings.size = lcc_book::BookSize::Custom { w: 24.0, h: 24.0 };
        let (wk, w, h) = working_of(&big);
        assert_eq!(wk, old(&big, w, h), "{w}x{h}");
        // a small page (3 × 3 in at 100 ppi): the band is the page's own planes and exceeds the pipeline's 12 bytes a pixel
        let mut small = book.clone();
        small.settings.size = lcc_book::BookSize::Custom { w: 3.0, h: 3.0 };
        small.settings.resolution = 100;
        let (wk, w, h) = working_of(&small);
        let planes = lcc_book::export::sharpen_working_bytes(w, h, small.settings.sharpening, small.settings.resolution) as u64;
        assert!(planes > 0 && wk > old(&small, w, h), "{wk} against {}", old(&small, w, h));
        assert_eq!(wk, (w * h) as u64 * 4 + planes + (w * h) as u64 * encoded_bytes_per_pixel(small.settings.jpeg_quality));
        // a PDF keeps every encoded page; JPEG pages are written as they come
        assert!(pdf_kept > 0 && jpg_kept == 0);
        // a higher quality encodes bigger pages
        let mut fine = book.clone();
        fine.settings.jpeg_quality = 100;
        assert!(held(lcc_book::BookKind::Pdf, &fine).1 > pdf_kept);
        // the quality steps are pinned at their edges: 80/81 and 92/93
        assert_eq!([80, 81, 92, 93].map(encoded_bytes_per_pixel), [1, 2, 2, 3]);
        // a page the renderer would refuse is refused here, with no photo looked at
        let mut huge = book.clone();
        huge.settings.resolution = 1200;
        huge.settings.size = lcc_book::BookSize::Custom { w: 100.0, h: 100.0 };
        assert!(export_output(&huge, lcc_book::BookKind::Pdf).is_err());
    }

    #[test]
    fn an_export_names_the_cell_that_places_a_photo_the_library_lost() {
        let mut book = three_pages("Trip");
        for (page, id) in book.pages.iter_mut().zip(["10", "11", "12"]) {
            if let CellContent::Photo { photo, .. } = &mut page.cells[0].content {
                *photo = Some(id.into());
            }
        }
        assert_eq!(missing_photo(&book, |_| true), None);
        let said = missing_photo(&book, |id| id != "11").unwrap();
        assert!(said.contains("cell 1") && said.contains("photo 11") && said.contains("age 2"), "{said}");
        book.background.photo = Some("77".into());
        let said = missing_photo(&book, |id| id != "77").unwrap();
        assert!(said.contains("background photo 77"), "{said}");
        // the first one found is the one named
        assert!(missing_photo(&book, |_| false).unwrap().contains("photo 10"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_jpeg_path_is_a_folder_or_a_file_name_prefix() {
        let dir = lcc_testkit::TempDir::new("book-jpeg-destination");
        std::fs::create_dir_all(dir.join("exists")).unwrap();
        let book = three_pages("My Trip");
        let at = |p: &str| export_targets(&book, lcc_book::BookKind::Jpeg, p);
        let d = dir.display();
        // On Windows the files are joined with `\` after the `/` the test writes, so both sides are compared with
        // every separator as `/`. The comparison stays exact otherwise, so a stray separator or name still fails.
        let same = |got: &str, want: String| assert_eq!(got.replace('\\', "/"), want.replace('\\', "/"));
        // an existing folder, or a name ending in a separator: the files are named after the book
        same(&at(&format!("{d}/exists"))[0], format!("{d}/exists/My Trip-001.jpg"));
        same(&at(&format!("{d}/new/"))[0], format!("{d}/new/My Trip-001.jpg"));
        // anything else is the prefix of the page files, written beside it (the extension is dropped)
        same(&at(&format!("{d}/MyBook"))[0], format!("{d}/MyBook-001.jpg"));
        same(&at(&format!("{d}/MyBook.jpg"))[2], format!("{d}/MyBook-003.jpg"));
        // and a PDF gets its extension
        same(&export_targets(&book, lcc_book::BookKind::Pdf, &format!("{d}/b"))[0], format!("{d}/b.pdf"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The preview paints a page with the egui painter and the export with the book renderer; for the page colour and
    /// the graphic they must agree (the shapes come from one function, the colours and opacity are each painter's own).
    /// Compared by what is at the middle of the page and of the graphic's band (a band wide enough for either to cover whole pixels).
    #[test]
    fn the_preview_and_the_export_paint_a_page_background_alike() {
        let _turn = exports_one_at_a_time();
        let mut h = demo();
        run(&mut h, "module.book", json!({}));
        small_book(&mut h);
        run(&mut h, "book.addPage", json!({"blank": true}));
        run(&mut h, "book.view", json!({"mode": "single"}));
        run(&mut h, "book.background", json!({"color": [240, 230, 210], "graphic": "band", "graphicColor": [20, 60, 140], "graphicOpacity": 0.5}));
        let img = h.snapshot(Duration::from_secs(60));
        let page = h.app.widgets.iter().find(|(w, _)| w == "book:page:1").map(|(_, r)| *r).expect("the page is on screen");
        let book = h.app.ui.book.book.clone();
        let trim = book.trim();
        let (k, ppp) = (page.width() / trim.w, 1.0);
        // the export's page at the size the preview drew it
        let dpi = k * 72.0 * ppp;
        let mut engine = lcc_text::TextEngine::new();
        let opt = lcc_book::render::Options { dpi, ..Default::default() };
        let exported = lcc_book::render::render_page(&book, PageRef::Page(0), &CatalogInfo::new(&h.app, &book), &mut engine, &opt).unwrap().image;
        let shown = |x: f32, y: f32| {
            let c = img.pixels[(y.round() as usize) * img.size[0] + x.round() as usize];
            [c.r(), c.g(), c.b()]
        };
        let made = |x: f32, y: f32| {
            let p = exported.get((x * dpi / 72.0).round() as usize, (y * dpi / 72.0).round() as usize);
            [p[0], p[1], p[2]]
        };
        let mut probes = vec![(trim.w / 2.0, trim.h / 2.0)];
        probes.extend(lcc_book::render::graphic_rects(book.background.graphic, trim.w, trim.h).iter().map(|g| (g.x + g.w / 2.0, g.y + g.h / 2.0)));
        assert_eq!(probes.len(), 2, "the premise: the page has a band");
        for (x, y) in probes {
            let (a, b) = (shown(page.min.x + x * k, page.min.y + y * k), made(x, y));
            assert!(a.iter().zip(&b).all(|(p, q)| p.abs_diff(*q) <= 3), "at ({x:.0}, {y:.0}) pt the preview shows {a:?}, the export {b:?}");
        }
        // the premise: a graphic point is not the page colour, so the probes tell the two apart
        assert_ne!(made(trim.w / 2.0, trim.h / 2.0), made(probes_first_graphic(&book, trim).0, probes_first_graphic(&book, trim).1));
    }

    /// The middle of the first graphic rectangle of `book`'s background.
    fn probes_first_graphic(book: &Book, trim: lcc_layout::Size) -> (f32, f32) {
        let g = lcc_book::render::graphic_rects(book.background.graphic, trim.w, trim.h)[0];
        (g.x + g.w / 2.0, g.y + g.h / 2.0)
    }

    #[test]
    fn saved_book_names_follow_the_apps_one_file_name_rule() {
        // separators and characters Windows forbids become `_` (they used to be deleted: `a/b` and `ab` were one name)
        assert_eq!(safe_name(" a/b:c ").as_deref(), Some("a_b_c"));
        assert_ne!(safe_name("a/b"), safe_name("ab"));
        assert_eq!(safe_name(".."), None);
        assert_eq!(safe_name("   "), None);
        // a device name Windows reserves is kept off, with or without an extension
        for n in ["NUL", "con", "COM1", "lpt9.txt"] {
            let f = safe_name(n).unwrap();
            assert_ne!(f.to_ascii_uppercase().split('.').next().unwrap(), n.to_ascii_uppercase().split('.').next().unwrap(), "{n} -> {f}");
        }
        // a name is cut in bytes, not characters, at a character boundary, leaving room for what is added after it
        let long = "é".repeat(300);
        let f = safe_name(&long).unwrap();
        assert!(f.len() <= lcc_engine::rename::MAX_NAME_BYTES - lcc_engine::rename::NAME_SPARE_BYTES && f.chars().all(|c| c == 'é'), "{}", f.len());
        // just under and at the cut
        let at = "a".repeat(lcc_engine::rename::MAX_NAME_BYTES - lcc_engine::rename::NAME_SPARE_BYTES);
        assert_eq!(safe_name(&at).as_deref(), Some(at.as_str()));
        assert_eq!(safe_name(&format!("{at}b")).as_deref(), Some(at.as_str()));
    }

    #[test]
    fn every_book_command_is_listed_once_and_something_handles_it() {
        let listed: Vec<(&str, &str)> = crate::module::SHELL_COMMANDS.iter().filter(|c| is_book_command(c.0)).map(|c| (c.0, c.1)).collect();
        let mut ids: Vec<&str> = listed.iter().map(|c| c.0).collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count, "a command is listed twice");
        // an op that is not listed cannot be run: the dispatch is gated by the list
        for o in lcc_book::ops::OPS {
            let Some(entry) = listed.iter().find(|c| c.0 == o.0) else { panic!("{} is an op of the book crate but not in SHELL_COMMANDS", o.0) };
            assert_eq!(entry.1, o.1, "{}: the menu label differs from the op's", o.0);
        }
        for (id, _) in &listed {
            assert!(
                lcc_book::ops::OPS.iter().any(|o| o.0 == *id) || UI_COMMANDS.contains(id),
                "{id} is listed but no op and no editor command is called that"
            );
        }
        for id in UI_COMMANDS {
            assert!(listed.iter().any(|c| c.0 == *id), "{id} is handled by the editor but not in SHELL_COMMANDS");
        }
    }

    #[test]
    fn page_level_params_default_to_the_editors_page_and_cell_only_where_the_op_takes_one() {
        let mut st = BookUi { current: PageRef::Page(2), cell: Some(1), ..BookUi::default() };
        assert_eq!(complete_params(&st, "book.text", &json!({"text": "x"})), json!({"text": "x", "page": 3, "cell": 1}));
        // ops that name a page but no cell are not sent one: the crate refuses a key an op does not take
        for id in ["book.template", "book.removePage", "book.pageText"] {
            assert_eq!(complete_params(&st, id, &json!({})), json!({"page": 3}), "{id}");
        }
        // what the caller gave is kept, a page given needs no cell added
        assert_eq!(
            complete_params(&st, "book.text", &json!({"page": "back", "cell": 0, "text": "x"})),
            json!({"page": "back", "cell": 0, "text": "x"})
        );
        assert_eq!(complete_params(&st, "book.cell", &json!({"page": 1, "zoom": 2})), json!({"page": 1, "zoom": 2}));
        // no selected cell, no cell
        st.cell = None;
        assert_eq!(complete_params(&st, "book.cell", &json!({"zoom": 2})), json!({"zoom": 2, "page": 3}));
        // page numbers are the book's, not a page's: no page
        assert_eq!(complete_params(&st, "book.type", &json!({"target": "numbers"})), json!({"target": "numbers"}));
        // a page is added after the current interior page, and after nothing from a cover
        assert_eq!(complete_params(&st, "book.addPage", &json!(null)), json!({"after": 3}));
        assert_eq!(complete_params(&st, "book.addPage", &json!({"after": 1})), json!({"after": 1}));
        st.current = PageRef::Front;
        assert_eq!(complete_params(&st, "book.addPage", &json!({})), json!({}));
        // a value that is not an object goes to the op to be refused
        assert_eq!(complete_params(&st, "book.text", &json!("x")), json!("x"));
        // every op the editor completes has a page parameter, and takes whatever is added to it
        st.current = PageRef::Page(0);
        st.cell = Some(0);
        for id in PAGE_OPS {
            let op = lcc_book::ops::OPS.iter().find(|o| o.0 == *id).unwrap_or_else(|| panic!("{id} is not an op"));
            let q = complete_params(&st, id, &json!({}));
            assert!(q.as_object().unwrap().keys().all(|k| op.3.contains(&k.as_str())), "{id}: {q} has a key the op does not take");
            assert!(op.3.contains(&"page"), "{id} has no page parameter");
        }
    }

    #[test]
    fn what_a_reply_tells_the_person_is_said_once_and_only_when_something_was_lost() {
        assert_eq!(reply_notice("book.template", &json!({"template": "x", "unplaced": [], "droppedText": 0})), None);
        let said = reply_notice("book.template", &json!({"unplaced": ["7", "8"], "droppedText": 3})).unwrap();
        assert!(said.contains("2 photo(s)") && said.contains("3 cell(s)"), "{said}");
        let said = reply_notice("book.template", &json!({"unplaced": [], "droppedText": 1})).unwrap();
        assert!(said.contains("1 cell(s)") && !said.contains("photo"), "{said}");
        assert_eq!(reply_notice("book.cell", &json!({"unplaced": ["7"]})), None, "only a template change has anything to say");
        // opening: nothing to say without a notice, and each notice names the book
        assert_eq!(reply_notice("book.open", &json!({"opened": "Trip", "notice": null})), None);
        for notice in [
            OpenNotice::FileUnusable { why: "bad".into() },
            OpenNotice::FileDiffers { lossy: false },
            OpenNotice::FileDiffers { lossy: true },
            OpenNotice::Rebuilt,
        ] {
            let reply = json!({"opened": "Trip", "notice": notice});
            assert!(reply_notice("book.open", &reply).unwrap().contains("Trip"), "{notice:?}");
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_font_the_computer_lacks_is_said_before_an_export() {
        let mut book = three_pages("Trip");
        assert_eq!(font_warning(&book), None);
        let mut page = lcc_book::templates::page("text-page").unwrap();
        for c in &mut page.cells {
            if let CellContent::Text { style, .. } = &mut c.content {
                style.font = "Zz No Such Family".into();
            }
        }
        book.pages.push(page);
        let said = font_warning(&book).unwrap();
        assert!(said.contains("Zz No Such Family"), "{said}");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_character_no_font_can_draw_is_said_before_an_export() {
        let mut book = three_pages("Trip");
        assert_eq!(undrawable_text_warning(&book), None);
        let mut page = lcc_book::templates::page("text-page").unwrap();
        for c in &mut page.cells {
            if let CellContent::Text { text, .. } = &mut c.content {
                *text = "Tofu \u{10FFFD}".into();
            }
        }
        book.pages.push(page.clone());
        book.pages.push(page);
        let said = undrawable_text_warning(&book).unwrap();
        assert!(said.contains("Page 4, Page 5"), "{said}");
        assert!(!said.contains("Page 1"), "{said}");
    }

    /// A book as its collection holds it.
    fn collection_of(book: &Book) -> lcc_layout::Document {
        let doc = lcc_book::layoutdoc::to_layout(book);
        lcc_layout::Document::from_json(&doc.to_json().unwrap()).unwrap()
    }

    #[test]
    fn a_saved_book_opens_from_its_file_only_when_the_file_is_that_collections_book() {
        use lcc_book::layoutdoc::SidecarText;
        let mut book = three_pages("Trip");
        book.settings.paper = "Lustre".into();
        let doc = collection_of(&book);
        let file = book.to_json().unwrap();
        // the file and the collection agree: the file, nothing said
        let (b, notice) = open_collection(SidecarText::Text(&file), &doc, "Trip").unwrap();
        assert_eq!((b.settings.paper.as_str(), notice), ("Lustre", None));
        // no file: the collection carries the whole book, nothing lost, nothing said
        let (b, notice) = open_collection(SidecarText::Missing, &doc, "Trip").unwrap();
        assert_eq!((b.settings.paper.as_str(), notice), ("Lustre", None));
        // a file that cannot be read or does not parse is said, with its reason, and the collection is opened
        for (file, why) in [(SidecarText::Unreadable("permission denied"), "permission denied"), (SidecarText::Text("{not json"), "")] {
            let (b, notice) = open_collection(file, &doc, "Trip").unwrap();
            assert_eq!(b.pages.len(), 3);
            assert!(matches!(&notice, Some(OpenNotice::FileUnusable { why: w }) if w.contains(why)), "{notice:?}");
        }
        // a file from a newer build is an error: the person is not given the older copy to save over it
        let mut newer: Value = serde_json::from_str(&file).unwrap();
        newer["version"] = json!(lcc_book::BOOK_VERSION + 1);
        assert!(open_collection(SidecarText::Text(&newer.to_string()), &doc, "Trip").is_err());
        // another book's file under the same name (or this one's after the collection was edited): the collection
        let mut other = three_pages("Trip");
        other.pages.pop();
        let (b, notice) = open_collection(SidecarText::Text(&other.to_json().unwrap()), &doc, "Trip").unwrap();
        assert_eq!((b.pages.len(), notice), (3, Some(OpenNotice::FileDiffers { lossy: false })));
        // a collection saved without the book inside (an older build) cannot say, and keeps its file
        let mut old = doc.clone();
        old.settings = None;
        let (b, notice) = open_collection(SidecarText::Text(&other.to_json().unwrap()), &old, "Trip").unwrap();
        assert_eq!((b.pages.len(), notice), (2, None));
        // ... and with no file, what the layout can say is opened, and the loss is said
        let (_, notice) = open_collection(SidecarText::Missing, &old, "Trip").unwrap();
        assert_eq!(notice, Some(OpenNotice::Rebuilt));
    }

    #[test]
    fn saved_books_never_share_a_name_and_a_failed_file_is_said() {
        let dir = lcc_testkit::TempDir::new("book-saved");
        std::fs::create_dir_all(&dir).unwrap();
        let _turn = exports_one_at_a_time();
        let mut h = demo();
        run(&mut h, "module.book", json!({}));
        small_book(&mut h);
        run(&mut h, "book.autoLayout", json!({"preset": "Two Per Page"}));
        let first = saved_in(&dir, &mut h.app, "book.save", &json!({"name": "Trip"})).unwrap();
        let first_id = first["creation"].as_u64().unwrap();
        let first_file = std::fs::read_to_string(dir.join("Trip.json")).unwrap();

        // a different book under the same name, or one that makes the same file name, is refused; nothing is replaced
        run(&mut h, "book.new", json!({}));
        run(&mut h, "book.settings", json!({"resolution": 100}));
        h.app.ui.book.creation = None;
        let e = saved_in(&dir, &mut h.app, "book.save", &json!({"name": "Trip"})).unwrap_err();
        assert!(e.contains("already exists"), "{e}");
        assert_eq!(std::fs::read_to_string(dir.join("Trip.json")).unwrap(), first_file, "the first book's file is as it was");
        assert_eq!(book_collections(&h.app).len(), 1, "no second collection was made");
        saved_in(&dir, &mut h.app, "book.save", &json!({"name": "Trip: two"})).unwrap();
        h.app.ui.book.creation = None;
        let e = saved_in(&dir, &mut h.app, "book.save", &json!({"name": "Trip| two"})).unwrap_err();
        assert!(e.contains("already exists"), "two names that are one file name: {e}");
        assert_eq!(book_collections(&h.app).len(), 2);

        // the book that holds a collection saves into it
        h.app.ui.book.creation = Some(first_id);
        saved_in(&dir, &mut h.app, "book.save", &json!({"name": "Trip"})).unwrap();
        assert_eq!(book_collections(&h.app).len(), 2);
        // opened by name, a book that has a collection is bound to it (so saving again updates it)
        h.app.ui.book.creation = None;
        let opened = saved_in(&dir, &mut h.app, "book.open", &json!({"name": "Trip"})).unwrap();
        assert_eq!(opened["creation"], json!(first_id));
        assert_eq!(h.app.ui.book.creation, Some(first_id));

        // the book file cannot be written: the error says the collection is saved, and the book stays bound to it
        run(&mut h, "book.settings", json!({"resolution": 150}));
        let blocked = dir.join("not-a-folder");
        std::fs::write(&blocked, b"x").unwrap();
        let e = saved_in(&blocked, &mut h.app, "book.save", &json!({"name": "Trip"})).unwrap_err();
        assert!(e.contains("saved as a collection") && e.contains("book file was not written"), "{e}");
        assert_eq!(h.app.ui.book.creation, Some(first_id));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
