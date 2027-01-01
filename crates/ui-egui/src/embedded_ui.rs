//! Metadata ▸ Image File Metadata (issue #2258): what a person's check, read, write or synchronization of the metadata
//! inside image files shows. The work runs in the engine's background job, pumped by [`poll`] once per frame; what came
//! of it is said in the catalog dialog "Metadata in Image Files": a preview with its choices and the key that does it,
//! or how it ended. A script's call ([`LccApp::run_typed`]) gets the documented reply and opens nothing.
//!
//! With "Write Pending Metadata When Quitting" on, quitting asks first while a change waits (`ask_before_quitting`,
//! from `notices::may_close`); `quit_card` is that question, the wait for the write, and what to do about files that
//! could not be written. Nothing else writes at the end of a session: closing or changing the library does not.

use std::collections::HashSet;
use std::sync::Arc;

use lcc_catalog::PhotoId;
use serde_json::{Map, Value, json};

use crate::LccApp;
use crate::catalog_ui::CatalogDialog;
use crate::json_ext::JsonExt as _;
use crate::panels::notices::{self, Choice};
use crate::widgets::FollowFocus as _;

const CHECK: &str = "photo.checkEmbeddedMetadata";
const READ: &str = "photo.readMetadataFromImageFiles";
const WRITE: &str = "photo.writeMetadataToImageFiles";
const SYNC: &str = "photo.syncMetadataWithImageFiles";
const PENDING: &str = "library.writePendingMetadata";

/// Shows some photos: what the window's Show keys run, with the ids of those they stand beside.
pub(crate) const FILTER: &str = "library.filterEmbeddedMetadata";

/// The states of a photo that differs from its file.
const DIFFERING: &[&str] = &["catalogNewer", "fileNewer", "conflict", "unknown"];

/// Most photos the window lists by name.
const LISTED: usize = 100;

/// What the window holds: the engine's report on some photos, and the choices the report was made with.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub command: String,
    /// The command's result (shared: the window is drawn from a copy, and `ids` can name a whole library).
    pub report: Arc<Value>,
    /// Also replace what is newer, conflicting or unknown on the other side.
    pub overwrite: bool,
    /// What photos changed on both sides get: skip, catalog or file.
    pub conflicts: String,
    /// The photos looked at (selection, view or all), while that can be chosen.
    pub scope: Option<String>,
}

/// A call whose report is still to come.
struct Asked {
    command: String,
    overwrite: bool,
    conflicts: String,
    scope: Option<String>,
    /// It is the preview on screen, made anew for another choice in it: what the window showed before that choice.
    again: Option<Shown>,
}

#[derive(Default)]
pub struct EmbeddedUi {
    /// What the running job was asked for by a person (nothing: it is a script's).
    asked: Option<Asked>,
    /// A report no window shows yet, and whether it replaces the one on screen.
    ready: Option<(Shown, bool)>,
    /// How far the running job is: photos done, of how many.
    progress: (u64, u64),
    /// Its last pump took nothing in: the file in hand takes longer than a frame has time for.
    waits: bool,
    /// What came of a job no person asked for, until the script that started it asks ([`taken`]).
    report: Option<Value>,
    /// What came of the changes that wait, in the quit under way.
    quitting: Quitting,
    /// The photos that quit says nothing of: their file was known to be gone when it asked, and has been ever since.
    unsaid: HashSet<PhotoId>,
    /// The library this is of ([`lcc_engine::Session::library_generation`]).
    library: Option<u64>,
}

/// How far a quit is with the changes that wait to be written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Quitting {
    /// No quit has asked about them.
    #[default]
    Unasked,
    /// The question is on screen, about that many photos.
    Asked { waiting: usize },
    /// Write and Quit: they are being written, or just were.
    Writing,
    /// The write is over, and that many photos still wait.
    Failed { waiting: usize },
    /// Written, or left as they are: this quit does not ask again.
    Answered,
}

impl Asked {
    fn of(command: &str, p: &Value) -> Asked {
        let named = ["ids", "id", "folder", "album"].iter().any(|key| !p.field(key).is_null());
        let done = p.field("confirm").as_bool() == Some(true);
        let scope = (!named && !done && command != PENDING).then(|| p.field("scope").as_str().unwrap_or("selection").to_string());
        Asked {
            command: command.to_string(),
            overwrite: p.field("overwrite").as_bool().unwrap_or(false),
            conflicts: p.field("conflicts").as_str().unwrap_or("skip").to_string(),
            scope,
            again: None,
        }
    }

    fn answered(self, report: Value) -> (Shown, bool) {
        let Asked { command, overwrite, conflicts, scope, again } = self;
        (Shown { command, report: Arc::new(report), overwrite, conflicts, scope }, again.is_some())
    }
}

impl Shown {
    fn count(&self, state: &str) -> u64 {
        self.report.field("counts").field(state).as_u64().unwrap_or(0)
    }

    /// The photos the report's plan counts as `what`; none where it has no such number.
    fn planned(&self, what: &str) -> Option<u64> {
        self.report.field("plan").field(what).as_u64()
    }

    fn left(&self) -> u64 {
        self.planned("left").unwrap_or(0)
    }

    /// The photos the report counts in any of `groups`.
    fn grouped<'a>(&'a self, groups: &'a [&'a str]) -> impl Iterator<Item = &'a Value> {
        let all = self.report.field("groups");
        groups.iter().filter_map(move |group| all.field(group).as_array()).flatten()
    }

    /// Nothing was done yet: the window says what would be.
    fn preview(&self) -> bool {
        self.report.field("preview").as_bool() == Some(true)
    }

    /// It was stopped on its way: the numbers are those of some of the photos.
    fn stopped(&self) -> bool {
        self.report.field("cancelled").as_bool() == Some(true)
    }

    /// The key may do what the preview says: not after a stop, as it would also act on the photos nobody looked at.
    fn can_act(&self) -> bool {
        self.preview() && !self.stopped() && ["write", "read"].iter().any(|way| self.planned(way).is_some_and(|n| n > 0))
    }

    /// The choices, as parameters of the command.
    fn choices(&self) -> Map<String, Value> {
        let mut p = Map::new();
        match self.command.as_str() {
            READ | WRITE => {
                p.insert("overwrite".into(), json!(self.overwrite));
            }
            SYNC => {
                p.insert("conflicts".into(), json!(self.conflicts));
            }
            _ => {}
        }
        p
    }

    /// The command that does what the preview shows; nothing when there is nothing to do.
    pub fn confirmed(&self) -> Option<(String, Value)> {
        if !self.can_act() {
            return None;
        }
        let mut p = self.choices();
        if self.command != PENDING {
            p.insert("ids".into(), self.report.field("ids").clone());
        }
        p.insert("confirm".into(), json!(true));
        Some((self.command.clone(), Value::Object(p)))
    }

    /// The photos of this window, as parameters of a command.
    fn photos(&self) -> Map<String, Value> {
        let (key, photos) = match &self.scope {
            Some(scope) => ("scope", json!(scope)),
            None => ("ids", self.report.field("ids").clone()),
        };
        Map::from_iter([(key.to_string(), photos)])
    }
}

/// A person's check, read, write or synchronization (`show: true`): runs in the background, and [`poll`] opens the window with
/// what came of it.
pub fn start(app: &mut LccApp, command: &str, p: &Value) -> Result<Value, String> {
    let mut params = p.as_object().cloned().unwrap_or_default();
    params.remove("show");
    run(app, Asked::of(command, p), params)
}

fn on_screen(app: &LccApp) -> bool {
    matches!(app.catalog_ui.dialog, Some(CatalogDialog::EmbeddedSync(_)))
}

/// Forgets what was of another library: photo ids belong to one.
fn of_this_library(app: &mut LccApp) {
    let library = Some(app.session.library_generation());
    let was = app.catalog_ui.embedded.library;
    if was == library {
        return;
    }
    app.catalog_ui.embedded = EmbeddedUi { library, ..Default::default() };
    if was.is_some() && on_screen(app) {
        app.catalog_ui.dialog = None;
    }
}

/// Refuses another call while a person waits for a job. The engine does so too, but not once the job was stopped: it
/// would end that one unseen, and the report of the next would be taken for its report.
pub fn free(app: &mut LccApp) -> Result<(), String> {
    of_this_library(app);
    if app.catalog_ui.embedded.asked.is_some() {
        return Err("metadata in image files is already being worked on: let it finish, or stop it in the activity stack".into());
    }
    Ok(())
}

/// The job a person waited for is gone without a report. A preview that was being made anew leaves the window as it was
/// before the other choice, which its numbers are not of. Returns whether there was one.
fn lost(app: &mut LccApp) -> bool {
    let Some(asked) = app.catalog_ui.embedded.asked.take() else { return false };
    if let Some(before) = asked.again
        && on_screen(app)
    {
        app.catalog_ui.dialog = Some(CatalogDialog::EmbeddedSync(before));
    }
    true
}

fn run(app: &mut LccApp, asked: Asked, mut params: Map<String, Value>) -> Result<Value, String> {
    free(app)?;
    params.insert("background".into(), json!(true));
    // (which photos each number is of, for the Show keys)
    params.insert("groups".into(), json!(true));
    let reply = app.session.execute(&asked.command, &Value::Object(params)).map_err(|e| e.to_string())?;
    let ui = &mut app.catalog_ui.embedded;
    if reply.field("started").as_bool() == Some(true) {
        ui.progress = (0, reply.field("total").as_u64().unwrap_or(0));
        ui.asked = Some(asked);
    } else {
        // (no file to read: it is done already)
        ui.ready = Some(asked.answered(reply.clone()));
    }
    // (the next frame works on it, or shows it)
    if let Some(ctx) = app.tasks.repaint.as_ref() {
        ctx.request_repaint();
    }
    Ok(reply)
}

/// `photo.embeddedMetadataPump` from a script: the result of the job it started, when the app has pumped that to its end.
/// A job a person waits for is only told of: its report is the window's, so [`poll`] alone works on it.
pub fn taken(app: &mut LccApp) -> Option<Value> {
    of_this_library(app);
    let running = app.session.embedded_job_running();
    let ui = &mut app.catalog_ui.embedded;
    if running {
        ui.asked.as_ref()?;
        let (done, total) = ui.progress;
        return Some(json!({"running": true, "done": done, "total": total}));
    }
    let result = ui.report.take()?;
    Some(json!({"running": false, "result": result}))
}

/// The preview on screen, made anew for the choices in `c`; it was `before`. Returns whether it could be asked for.
fn preview_again(app: &mut LccApp, ctx: &egui::Context, c: &Shown, before: Shown) -> bool {
    let mut params = c.choices();
    if c.command != PENDING {
        params.extend(c.photos());
    }
    let asked =
        Asked { command: c.command.clone(), overwrite: c.overwrite, conflicts: c.conflicts.clone(), scope: c.scope.clone(), again: Some(before) };
    let r = run(app, asked, params);
    ctx.request_repaint();
    app.report_once(ctx, r).is_some()
}

/// Once per frame: keeps the engine's job going while there is one (its files are read and written by a thread of its own)
/// and lets it note baselines while it keeps track of edits to unchecked photos; opens the window of a report once
/// no other is open.
pub fn poll(app: &mut LccApp, ctx: &egui::Context) {
    of_this_library(app);
    let window = on_screen(app);
    if !app.session.embedded_job_running() {
        // (it ended elsewhere than in `pump`)
        lost(app);
    } else if !window && app.catalog_ui.embedded.asked.take_if(|asked| asked.again.is_some()).is_some() {
        // the window was closed while its preview was being made anew: nobody waits for it (a preview changes nothing)
        app.session.embedded_stop();
    }
    // (not in the middle of a drag: a read ends in an undo step of its own)
    if app.session.embedded_wants_pump() && app.session.interaction.is_none() {
        pump(app, ctx);
    }
    show_ready(app, ctx);
}

fn pump(app: &mut LccApp, ctx: &egui::Context) {
    // (many files are done with within the frame; one that was not is only asked after)
    let budget = if app.catalog_ui.embedded.waits { 0 } else { 8 };
    let reply = app.session.execute("photo.embeddedMetadataPump", &json!({"budgetMs": budget}));
    let again = std::time::Duration::from_millis(500);
    match reply {
        Ok(mut reply) => {
            let result = reply.field_mut("result").take();
            let ui = &mut app.catalog_ui.embedded;
            ui.waits = false;
            if !result.is_null() {
                if let Some(asked) = ui.asked.take() {
                    // a preview stopped in the activity stack was not wanted; what a stopped transfer did is said
                    let unwanted = result.field("cancelled") == true && result.field("preview") == true && asked.again.is_none();
                    if !unwanted {
                        ui.ready = Some(asked.answered(result));
                    }
                } else {
                    ui.report = Some(result);
                }
            } else if let (Some(done), Some(total)) = (reply.field("done").as_u64(), reply.field("total").as_u64()) {
                ui.waits = (done, total) == ui.progress;
                ui.progress = (done, total);
            }
            // (a stopped job's file is still being replaced on a slow drive: asked again in a while)
            let next = match (reply.field("waiting") == true, ui.waits) {
                (true, _) => again,
                (false, true) => std::time::Duration::from_millis(10),
                (false, false) => std::time::Duration::ZERO,
            };
            ctx.request_repaint_after(next);
        }
        // refused for now (a backup of the catalog is being made): the job waits
        Err(e) if app.session.embedded_job_running() => {
            log::debug!("metadata in image files: {e}");
            ctx.request_repaint_after(again);
        }
        Err(e) => {
            log::warn!("metadata in image files: {e}");
            if lost(app) {
                app.report_once(ctx, Err::<Value, String>(e.to_string()));
            }
            ctx.request_repaint_after(again);
        }
    }
}

/// Puts a report on screen: in the window it was asked from, or in one of its own once nothing else waits for an answer.
fn show_ready(app: &mut LccApp, ctx: &egui::Context) {
    let Some((shown, again)) = app.catalog_ui.embedded.ready.take() else { return };
    let free = if again { on_screen(app) } else { !crate::keyboard::answer_waiting(app) };
    if free {
        app.catalog_ui.dialog = Some(CatalogDialog::EmbeddedSync(shown));
        ctx.request_repaint();
    } else if !again {
        app.catalog_ui.embedded.ready = Some((shown, false));
    }
}

/// The Library's grid, where [`FILTER`] shows the photos.
pub(crate) fn to_grid(app: &mut LccApp) {
    app.leave_fullscreen_preview();
    if app.ui.module != crate::module::ModuleId::Library
        && let Err(e) = app.run("module.library", json!({}))
    {
        log::warn!("module.library: {e}");
        return;
    }
    if !app.ui.view.is_grid() {
        app.ui.view = crate::menus::grid_to_return_to(app);
    }
}

/// The preview on screen is being made anew, or was and is not shown yet.
pub(crate) fn working(app: &LccApp) -> bool {
    let ui = &app.catalog_ui.embedded;
    ui.asked.as_ref().is_some_and(|asked| asked.again.is_some()) || ui.ready.as_ref().is_some_and(|(_, again)| *again)
}

/// A category's name.
fn category(key: &str) -> &str {
    match key {
        "rating" => crate::i18n::tr("Rating"),
        "label" => crate::i18n::tr("Label"),
        "pick" => crate::i18n::tr("Flag"),
        "title" => crate::i18n::tr("Title"),
        "caption" => crate::i18n::tr("Caption"),
        "keywords" => crate::i18n::tr("Keywords"),
        "people" => crate::i18n::tr("People"),
        "creator" => crate::i18n::tr("Creator"),
        "copyright" => crate::i18n::tr("Copyright"),
        "gps" => crate::i18n::tr("GPS"),
        other => other,
    }
}

fn categories(list: &Value) -> String {
    let names: Vec<&str> = list.as_array().into_iter().flatten().filter_map(Value::as_str).map(category).collect();
    names.join(", ")
}

/// Why nothing was done with a photo, or not all of it: the engine's own words translated, what the system says after them
/// as it is.
pub(crate) fn reason(why: &str) -> String {
    use lcc_engine::embedded_sync::reasons;
    for lead in reasons::LEADS.iter().copied() {
        let Some(rest) = why.strip_prefix(lead) else { continue };
        let rest = rest.trim_start();
        let rest = if lead == reasons::ALSO_CHANGES { rest.split(", ").map(category).collect::<Vec<_>>().join(", ") } else { rest.to_string() };
        return format!("{} {rest}", crate::i18n::tr(lead));
    }
    crate::i18n::tr(why).to_string()
}

/// The photos there is something to say of: which categories differ or go over, which are held back, and why nothing is done.
pub(crate) fn lines(app: &LccApp, report: &Value) -> Vec<String> {
    let line = |row: &Value| {
        if row.field("state") == "unsupported" {
            return None;
        }
        let (changed, held) = (categories(row.field("changed")), categories(row.field("held")));
        let mut said = Vec::new();
        if !changed.is_empty() {
            said.push(changed);
        }
        if !held.is_empty() {
            said.push(format!("{}: {held}", crate::i18n::tr("Held back")));
        }
        said.extend(row.field("error").as_str().or_else(|| row.field("why").as_str()).map(reason));
        if said.is_empty() {
            return None;
        }
        let photo = row.field("id").as_u64().and_then(|id| app.session.catalog.photo(PhotoId(id)));
        let name = photo.map(|p| p.file_name.as_str()).unwrap_or_default();
        Some(format!("{name} · {}", said.join(" · ")))
    };
    report.field("photos").as_array().into_iter().flatten().filter_map(line).take(LISTED).collect()
}

/// A key that shows the photos the report counts in `groups`, and no others.
fn show_key(ui: &mut egui::Ui, c: &Shown, text: &str, key: &str, groups: &[&str], action: &mut Option<(String, Value)>) {
    let r = ui.button(text);
    crate::widgets::register(ui.ctx(), format!("button:embeddedShow-{key}"), r.rect);
    if r.clicked() {
        let ids: Vec<&Value> = c.grouped(groups).collect();
        *action = Some((FILTER.into(), json!({"ids": ids})));
    }
}

/// `text: n`, with a key that shows those photos where `show` names their group in the report.
fn count_row(ui: &mut egui::Ui, c: &Shown, text: &str, n: u64, show: Option<&str>, action: &mut Option<(String, Value)>) {
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("{text}: {n}"));
        if let Some(group) = show.filter(|group| c.grouped(&[*group]).next().is_some()) {
            show_key(ui, c, crate::i18n::tr("Show"), group, &[group], action);
        }
    });
}

fn radio(ui: &mut egui::Ui, value: &mut String, key: &str, text: &str, widget: &str) {
    let r = ui.radio_value(value, key.to_string(), text);
    crate::widgets::register(ui.ctx(), widget, r.rect);
}

/// How the photos stand; in a check with a key to show those that stand one way.
fn states(ui: &mut egui::Ui, c: &Shown, action: &mut Option<(String, Value)>) {
    let rows = [
        ("catalogNewer", crate::i18n::tr("Catalog newer")),
        ("fileNewer", crate::i18n::tr("File newer")),
        ("conflict", crate::i18n::tr("Conflict")),
        ("unknown", crate::i18n::tr("Unknown")),
        ("inSync", crate::i18n::tr("In sync")),
        ("unsupported", crate::i18n::tr("Not supported")),
        ("missing", crate::i18n::tr("Missing or offline")),
        ("unreadable", crate::i18n::tr("Unreadable")),
    ];
    for (state, text) in rows {
        let n = c.count(state);
        if n > 0 {
            count_row(ui, c, text, n, (c.command == CHECK).then_some(state), action);
        }
    }
}

/// What a transfer did.
fn outcome(ui: &mut egui::Ui, c: &Shown, action: &mut Option<(String, Value)>) {
    let n = |key: &str| c.report.field(key).as_u64();
    if let Some(n) = n("written") {
        count_row(ui, c, crate::i18n::tr("Written into image files"), n, None, action);
    }
    if let Some(n) = n("read") {
        count_row(ui, c, crate::i18n::tr("Read into the catalog"), n, None, action);
    }
    if let Some(n) = n("unchanged").filter(|n| *n > 0) {
        count_row(ui, c, crate::i18n::tr("Unchanged"), n, None, action);
    }
    if c.left() > 0 {
        count_row(ui, c, crate::i18n::tr("Left as they are"), c.left(), Some("left"), action);
    }
    if let Some(n) = n("held").filter(|n| *n > 0) {
        count_row(ui, c, crate::i18n::tr("Held back"), n, Some("held"), action);
    }
    if let Some(n) = n("failed").filter(|n| *n > 0) {
        count_row(ui, c, crate::i18n::tr("Failed"), n, Some("failed"), action);
    }
    if c.count("unsupported") > 0 {
        count_row(ui, c, crate::i18n::tr("Not supported"), c.count("unsupported"), None, action);
    }
    if let Some(n) = n("pending").filter(|n| *n > 0) {
        count_row(ui, c, crate::i18n::tr("Waiting to be written"), n, Some("pending"), action);
    }
}

/// What a preview would do, and the choices that change it.
fn plan(ui: &mut egui::Ui, c: &mut Shown) {
    if let Some(n) = c.planned("write") {
        ui.label(egui::RichText::new(format!("{}: {n}", crate::i18n::tr("To be written into image files"))).strong());
    }
    if let Some(n) = c.planned("read") {
        ui.label(egui::RichText::new(format!("{}: {n}", crate::i18n::tr("To be read into the catalog"))).strong());
    }
    let left = c.left();
    if left > 0 {
        ui.label(format!("{}: {left}", crate::i18n::tr("Left as they are")));
    }
    // (after a stop the choices are the way to a whole preview, whatever it had found by then)
    let stopped = c.stopped();
    match c.command.as_str() {
        READ | WRITE if left > 0 || c.overwrite || stopped => {
            let text = crate::i18n::tr("Also replace metadata that is newer, conflicting or unknown on the other side");
            let r = ui.checkbox(&mut c.overwrite, text);
            crate::widgets::register(ui.ctx(), "check:embeddedOverwrite", r.rect);
        }
        SYNC if c.count("conflict") > 0 || stopped => {
            ui.label(crate::i18n::tr("Photos changed on both sides:"));
            ui.horizontal_wrapped(|ui| {
                radio(ui, &mut c.conflicts, "skip", crate::i18n::tr("Skip"), "radio:embeddedConflictsSkip");
                radio(ui, &mut c.conflicts, "catalog", crate::i18n::tr("Catalog wins"), "radio:embeddedConflictsCatalog");
                radio(ui, &mut c.conflicts, "file", crate::i18n::tr("File wins"), "radio:embeddedConflictsFile");
            });
        }
        _ => {}
    }
}

/// What a check found can be shown together, or taken further.
fn next_steps(ui: &mut egui::Ui, c: &Shown, action: &mut Option<(String, Value)>) {
    let steps = [
        ("button:embeddedNextSync", crate::i18n::tr("Synchronize Metadata with Image Files"), SYNC),
        ("button:embeddedNextWrite", crate::i18n::tr("Write Metadata into Image Files"), WRITE),
        ("button:embeddedNextRead", crate::i18n::tr("Read Metadata from Image Files"), READ),
    ];
    for (widget, text, command) in steps {
        let r = ui.button(text);
        crate::widgets::register(ui.ctx(), widget, r.rect);
        if r.clicked() {
            *action = Some((command.to_string(), Value::Object(c.photos())));
        }
    }
    show_key(ui, c, crate::i18n::tr("Show All Mismatches"), "mismatch", DIFFERING, action);
}

/// What the window says. `action` is a command for after it is drawn.
pub fn body(app: &mut LccApp, ui: &mut egui::Ui, t: &crate::theme::Tokens, c: &mut Shown, action: &mut Option<(String, Value)>) {
    let dim = |s: &str| egui::RichText::new(s).color(t.text_dim);
    let working = working(app);
    let was = c.clone();
    let heading = match c.command.as_str() {
        CHECK => crate::i18n::tr("Check Metadata in Image Files"),
        READ => crate::i18n::tr("Read Metadata from Image Files"),
        SYNC => crate::i18n::tr("Synchronize Metadata with Image Files"),
        PENDING => crate::i18n::tr("Write Pending Metadata Now"),
        _ => crate::i18n::tr("Write Metadata into Image Files"),
    };
    ui.label(egui::RichText::new(heading).strong());
    ui.add_enabled_ui(!working, |ui| {
        if let Some(scope) = &mut c.scope {
            ui.horizontal_wrapped(|ui| {
                radio(ui, scope, "selection", crate::i18n::tr("Selected photos"), "radio:embeddedScopeSelection");
                radio(ui, scope, "view", crate::i18n::tr("Photos in view"), "radio:embeddedScopeView");
                radio(ui, scope, "all", crate::i18n::tr("All photos"), "radio:embeddedScopeAll");
            });
        }
        if c.stopped() {
            ui.label(egui::RichText::new(crate::i18n::tr("Stopped")).strong());
        }
        if c.report.field("total").as_u64() == Some(0) {
            ui.label(crate::i18n::tr("No photos"));
        }
        if c.command == CHECK || c.preview() {
            states(ui, c, action);
        }
        if c.preview() {
            plan(ui, c);
        } else if c.command != CHECK {
            outcome(ui, c, action);
        }
        if (c.command == CHECK || c.preview()) && c.count("unknown") > 0 {
            ui.label(dim(crate::i18n::tr("Unknown: the catalog and the file differ, and nothing says which of them is newer.")));
        }
        let lines = lines(app, &c.report);
        if !lines.is_empty() {
            egui::ScrollArea::vertical().id_salt("embedded-photos").max_height(120.0).min_scrolled_height(120.0).show_following(ui, |ui| {
                for line in lines {
                    ui.label(egui::RichText::new(line).weak());
                }
            });
        }
        let differing: u64 = DIFFERING.iter().map(|state| c.count(state)).sum();
        if c.command == CHECK && differing > 0 {
            next_steps(ui, c, action);
        }
    });
    if working {
        let (done, total) = app.catalog_ui.embedded.progress;
        ui.label(dim(&format!("{}: {done} / {total}", crate::i18n::tr("Checking metadata in image files"))));
    }
    ui.label(dim(if c.preview() && c.command != READ {
        crate::i18n::tr("Only JPEG files are written. Each file is checked again right before it is replaced, and Undo does not change it back.")
    } else {
        crate::i18n::tr("Only JPEG originals take part. Other photos are reported as not supported.")
    }));
    // another choice is another preview: the numbers on screen are always those of what the key does
    let changed = (c.overwrite, &c.conflicts, &c.scope) != (was.overwrite, &was.conflicts, &was.scope);
    if changed && !preview_again(app, ui.ctx(), c, was.clone()) {
        *c = was;
    }
}

/// The keys at the foot: do what the preview shows, or close.
pub fn foot(app: &LccApp, ui: &mut egui::Ui, c: &Shown, close: &mut bool, action: &mut Option<(String, Value)>) {
    if !c.preview() {
        *close |= close_key(ui);
        return;
    }
    let ready = c.can_act() && !working(app);
    match keys(
        ui,
        if c.command == SYNC {
            "Synchronize"
        } else if c.command == READ {
            "Read"
        } else {
            "Write"
        },
        ready,
    ) {
        Some(true) => *action = c.confirmed(),
        Some(false) => *close = true,
        None => {}
    }
}

/// Cancel, and `ok` that does it: whether it was the second that was clicked, if any was.
fn keys(ui: &mut egui::Ui, ok: &str, ready: bool) -> Option<bool> {
    ui.add_space(4.0);
    if crate::look::dense(ui).is_some() {
        let keys = [("Cancel", "button:catalogCancel", true), (ok, "button:embeddedConfirm", ready)];
        return crate::dialog_look::foot_keys(ui, &keys).map(|key| key > 0);
    }
    let mut clicked = None;
    ui.horizontal(|ui| {
        let r = ui.button(crate::i18n::tr("Cancel"));
        crate::widgets::register(ui.ctx(), "button:catalogCancel", r.rect);
        if r.clicked() {
            clicked = Some(false);
        }
        let r = ui.add_enabled(ready, egui::Button::new(egui::RichText::new(crate::i18n::tr(ok)).strong()));
        crate::widgets::register(ui.ctx(), "button:embeddedConfirm", r.rect);
        if r.clicked() {
            clicked = Some(true);
        }
    });
    clicked
}

fn close_key(ui: &mut egui::Ui) -> bool {
    ui.add_space(4.0);
    if crate::look::dense(ui).is_some() {
        return crate::dialog_look::foot_keys(ui, &[("Close", "button:embeddedClose", true)]).is_some();
    }
    let r = ui.button(egui::RichText::new(crate::i18n::tr("Close")).strong());
    crate::widgets::register(ui.ctx(), "button:embeddedClose", r.rect);
    r.clicked()
}

impl EmbeddedUi {
    /// The quit was called off: the next one asks again. A write it began goes on, as a row of the activity stack.
    pub(crate) fn quit_called_off(&mut self) {
        self.quitting = Quitting::Unasked;
        self.unsaid.clear();
    }
}

/// The keys of the quit question, of the wait for the write, and of what could not be written.
const ASKED: &[(&str, &str, Choice)] = &[
    ("quitMetadataWrite", "Write and Quit", Choice::Retry),
    ("quitMetadataSkip", "Quit Without Writing", Choice::QuitAnyway),
    ("quitCancel", "Cancel", Choice::Cancel),
];
const WRITING: &[(&str, &str, Choice)] =
    &[("quitMetadataSkip", "Quit Without Writing", Choice::QuitAnyway), ("quitCancel", "Cancel", Choice::Cancel)];
const FAILED: &[(&str, &str, Choice)] =
    &[("quitRetry", "Try Again", Choice::Retry), ("quitAnyway", "Quit Anyway", Choice::QuitAnyway), ("quitCancel", "Cancel", Choice::Cancel)];

/// Before the app quits: asks whether to write the changes that wait into their image files, when that is to be done on
/// quitting and one of the files may be there to be written. Returns whether the quit waits for the answer.
pub(crate) fn ask_before_quitting(app: &mut LccApp) -> bool {
    of_this_library(app);
    if !app.session.embedded.write_on_close || app.catalog_ui.embedded.quitting == Quitting::Answered {
        return false;
    }
    app.catalog_ui.embedded.unsaid = app.session.embedded_away();
    let waiting = still_waiting(app);
    if waiting == 0 {
        return false;
    }
    quit_waits(app, Quitting::Asked { waiting });
    true
}

/// The quit waits in `state`, and its prompt says so.
fn quit_waits(app: &mut LccApp, state: Quitting) {
    let text = match state {
        Quitting::Writing => crate::i18n::tr("Writing metadata into image files…"),
        Quitting::Failed { .. } => crate::i18n::tr("Some image files could not be written. Their changes stay pending."),
        Quitting::Unasked | Quitting::Asked { .. } | Quitting::Answered => {
            crate::i18n::tr("Some photos have metadata changes that are not yet written into their image files. Write them now, before {app} quits?")
        }
    };
    app.quit_prompt = Some(crate::QuitPrompt::Metadata(text.to_string()));
    app.catalog_ui.embedded.quitting = state;
}

/// The quit goes on to its other questions, or ends the app.
fn quit_goes_on(app: &mut LccApp) {
    app.quit_prompt = None;
    if notices::may_close(app) {
        app.ui.quit = true;
    }
}

/// How many of the photos that wait the user is told of: all but those whose file was known to be gone when the quit asked
/// and still is. They are told apart by photo, not by number: one of them that came back and was written hides no other
/// that failed, however well known it is by now that the file of that one is gone.
fn still_waiting(app: &mut LccApp) -> usize {
    let away = app.session.embedded_away();
    let unsaid = &mut app.catalog_ui.embedded.unsaid;
    unsaid.retain(|id| away.contains(id));
    let unsaid = unsaid.len();
    app.session.embedded_pending().0.saturating_sub(unsaid)
}

/// Write and Quit, or Try Again: a job like any other, worked on by [`poll`].
fn write_and_quit(app: &mut LccApp, ctx: &egui::Context) {
    let state = match app.session.execute(PENDING, &json!({"confirm": true, "background": true})) {
        Ok(reply) => {
            app.catalog_ui.embedded.progress = (0, reply.field("total").as_u64().unwrap_or(0));
            Quitting::Writing
        }
        Err(e) => {
            log::warn!("quit: pending metadata was not written into image files: {e}");
            Quitting::Failed { waiting: still_waiting(app) }
        }
    };
    quit_waits(app, state);
    ctx.request_repaint();
}

/// One frame of the prompt [`ask_before_quitting`] put up. The app quits once everything that could be tried is written,
/// or was refused for good (the photo keeps the reason, and waits again after its next change).
pub(crate) fn quit_card(app: &mut LccApp, ctx: &egui::Context) {
    if app.catalog_ui.embedded.quitting == Quitting::Writing && !app.session.embedded_job_running() {
        if let Some(report) = app.catalog_ui.embedded.report.take() {
            let n = |key: &str| report.field(key).as_u64().unwrap_or(0);
            log::info!("quit: metadata written into {} image files, {} held back, {} failed", n("written"), n("held"), n("failed"));
        }
        let waiting = still_waiting(app);
        if waiting == 0 {
            app.catalog_ui.embedded.quitting = Quitting::Answered;
            quit_goes_on(app);
            return;
        }
        quit_waits(app, Quitting::Failed { waiting });
    }
    let photos = |n: usize| format!("{}: {n}", crate::i18n::tr("Photos waiting"));
    let state = app.catalog_ui.embedded.quitting;
    let (hint, keys, busy) = match state {
        Quitting::Asked { waiting } => (photos(waiting), ASKED, false),
        Quitting::Writing => {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            let (done, total) = app.catalog_ui.embedded.progress;
            (format!("{done} / {total}"), WRITING, true)
        }
        Quitting::Failed { waiting } => (photos(waiting), FAILED, false),
        // (another library was opened behind the question, which was not about it)
        Quitting::Unasked | Quitting::Answered => {
            quit_goes_on(app);
            return;
        }
    };
    let text = app.quit_prompt.as_ref().map(|prompt| prompt.text().to_string()).unwrap_or_default();
    let clicked = notices::card(ctx, "quit-metadata", "Write pending metadata before quitting?", &text, Some(&hint), keys, busy);
    match clicked.and_then(|i| keys.get(i)) {
        Some((_, _, Choice::Retry)) => write_and_quit(app, ctx),
        Some((_, _, Choice::QuitAnyway)) => {
            // (what was written by now is recorded, the rest goes on waiting)
            if busy {
                app.session.embedded_stop();
            }
            app.catalog_ui.embedded.quitting = Quitting::Answered;
            quit_goes_on(app);
        }
        Some((_, _, Choice::Cancel | Choice::Ok)) => {
            app.quit_prompt = None;
            notices::quit_called_off(app);
        }
        None => {}
    }
}
