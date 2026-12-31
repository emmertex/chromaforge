//! Plug-in Manager's Marketplace tab (File ▸ Plug-ins ▸ Plug-in Marketplace…): listed plug-ins and pixel filters,
//! search + tier filter, platforms and requested permissions per entry, Install. An installed entry's page links to the
//! Installed tab (update, automatic updates, removal): no update control is drawn here.
//!
//! The window is the Plug-in Manager's ([`super::plugins`]): it draws this tab with [`begin`], [`body_ui`] and
//! [`finish`]; state here outlives it. List = engine's `marketplace.list`, refetched the first time the tab shows in
//! each window opening (newest releases). Network waits run on a worker with an activity-stack row; installing runs
//! here, where the session is.

use crate::dialog_window::HoldWidth as _;
use crate::widgets::FollowFocus as _;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use lcc_engine::activity::{Cancel, TaskGuard};
use lcc_engine::cmd::marketplace::{self as market, Download, InstallAs};
use serde_json::{Value, json};

use crate::LccApp;
use crate::i18n::{tr, tr_format};

#[derive(Clone, Debug, PartialEq)]
struct SignerAsk {
    id: String,
    name: String,
    reason: String,
}

#[derive(Clone, Debug, Default)]
struct State {
    /// List fetched for this opening of the Plug-in Manager.
    fetched_open: bool,
    query: String,
    selected: Option<String>,
    message: String,
    ask: Option<SignerAsk>,
    /// When the automatic pass last checked whether to run.
    auto_looked: Option<std::time::Instant>,
}

/// Signer question's window id (under the Plug-in Manager's, like its other questions).
pub(super) fn signer_key() -> egui::Id {
    egui::Id::new("plugin-manager").with("signer")
}

#[cfg(not(test))]
static STATE: Mutex<Option<State>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    static STATE: std::cell::RefCell<Option<State>> = const { std::cell::RefCell::new(None) };
    pub(crate) static LIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn look_again() {
    let mut s = state();
    s.auto_looked = None;
    set_state(s);
}

#[cfg(test)]
pub(crate) fn ask_signer() {
    let mut s = state();
    s.ask = Some(SignerAsk { id: "test.signer".into(), name: "Signed Elsewhere".into(), reason: "Signed by a different key.".into() });
    set_state(s);
}

/// Whether the Marketplace tab shows, whether the signer question is up, and the search text.
#[cfg(test)]
pub(crate) fn showing() -> (bool, bool, String) {
    let s = state();
    (super::plugins::market_showing(), s.ask.is_some(), s.query)
}

fn live() -> bool {
    #[cfg(test)]
    return LIVE.get();
    #[cfg(not(test))]
    true
}

fn state() -> State {
    #[cfg(not(test))]
    let s = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    #[cfg(test)]
    let s = STATE.with_borrow(Clone::clone);
    s.unwrap_or_default()
}

fn set_state(s: State) {
    #[cfg(not(test))]
    {
        *STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(s);
    }
    #[cfg(test)]
    STATE.set(Some(s));
}

/// Signer question is up (only over the Plug-in Manager): it owns the keyboard ([`crate::keyboard::modal_open`]).
pub(crate) fn modal_open() -> bool {
    #[cfg(not(test))]
    return STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().is_some_and(|s| s.ask.is_some());
    #[cfg(test)]
    STATE.with_borrow(|s| s.as_ref().is_some_and(|s| s.ask.is_some()))
}

fn app_ctx(app: &LccApp) -> egui::Context {
    app.tasks.repaint.clone().unwrap_or_default()
}

/// UI commands: `plugins.marketplace {open?, query?, id?}` opens the Plug-in Manager on the Marketplace tab (closes
/// it if already showing), optionally with a search and a selected entry; `plugins.marketplaceLink {id?, link}`
/// opens an entry's `homepage`, `repository` or `changelog`, or (no `id`) the marketplace's own page.
pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let ctx = app_ctx(app);
    let mut s = state();
    let r = match id {
        "plugins.marketplace" => {
            let open = p.get("open").and_then(Value::as_bool).unwrap_or(!super::plugins::market_showing());
            super::plugins::show_market(open);
            if let Some(q) = p.get("query").and_then(Value::as_str) {
                s.query = q.chars().take(200).collect();
            }
            if let Some(id) = p.get("id").and_then(Value::as_str) {
                s.selected = Some(id.to_string());
            }
            Ok(json!({"open": super::plugins::market_showing(), "query": s.query, "selected": s.selected}))
        }
        "plugins.marketplaceLink" => open_link(app, p),
        _ => return None,
    };
    set_state(s);
    ctx.request_repaint();
    Some(r)
}

fn at<'a>(v: &'a Value, key: &str) -> &'a Value {
    v.get(key).unwrap_or(&Value::Null)
}

fn is(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool) == Some(true)
}

fn first_updated<'a>(r: &'a Value, key: &str) -> Option<&'a str> {
    r.get("updated")?.get(0)?.get(key)?.as_str()
}

const LINKS: &[&str] = &["homepage", "repository", "changelog"];

fn open_link(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let link = p.get("link").and_then(Value::as_str).unwrap_or("source");
    let list = market::listing(&json!({"community": true}));
    let url = match p.get("id").and_then(Value::as_str) {
        None => at(&list, "source").as_str().map(str::to_string),
        Some(id) if LINKS.contains(&link) => at(&list, "entries")
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| at(e, "id").as_str() == Some(id))
            .and_then(|e| at(e, link).as_str())
            .map(str::to_string),
        Some(_) => return Err(format!("plugins.marketplaceLink: no link {link:?} (homepage, repository or changelog)")),
    };
    let url = url.ok_or_else(|| tr("The marketplace has no such link").to_string())?;
    crate::links::open(app, &url)
}

enum Done {
    Refreshed(Result<(), String>),
    Downloaded { id: String, how: InstallAs, download: Result<Box<Download>, String> },
    Updates { auto: bool, by_user: bool, downloads: Vec<Result<market::Fetched, (String, String)>> },
}

struct Task {
    done: std::sync::mpsc::Receiver<Done>,
    _guard: TaskGuard,
}

#[cfg(not(test))]
static TASK: Mutex<Option<Task>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    static TASK: &'static Mutex<Option<Task>> = Box::leak(Box::new(Mutex::new(None)));
}

fn task_lock() -> std::sync::MutexGuard<'static, Option<Task>> {
    #[cfg(not(test))]
    let task = &TASK;
    #[cfg(test)]
    let task = TASK.with(|t| *t);
    task.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn running() -> bool {
    task_lock().is_some()
}

const DROP: Cancel = Cancel::Drop("one fetch or download; nothing is installed until the UI thread takes the result");

fn start(app: &mut LccApp, ctx: &egui::Context, label: &str, cancel: Cancel, work: impl FnOnce() -> Done + Send + 'static) -> Result<(), String> {
    let mut g = task_lock();
    if g.is_some() {
        return Err(tr("The marketplace is busy; try again in a moment").to_string());
    }
    let (tx, done) = std::sync::mpsc::channel();
    let repaint = ctx.clone();
    std::thread::Builder::new()
        .name("plugin-marketplace".into())
        .spawn(move || {
            let _ = tx.send(work());
            repaint.request_repaint();
        })
        .map_err(|e| e.to_string())?;
    let guard = app.session.activity.start("plugins", label, cancel);
    *g = Some(Task { done, _guard: guard });
    Ok(())
}

fn start_refresh(app: &mut LccApp, ctx: &egui::Context) -> Result<(), String> {
    // the row's ✕ stops the fetch: it ends at once and the index stays as it was
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    start(app, ctx, "Fetching the plug-in marketplace", Cancel::Flag(stop), move || Done::Refreshed(market::refresh_until(&flag)))
}

fn start_install(app: &mut LccApp, ctx: &egui::Context, id: String, how: InstallAs) -> Result<(), String> {
    start(app, ctx, "Downloading a plug-in", DROP, move || {
        let download = market::download(&id).map(Box::new);
        Done::Downloaded { id, how, download }
    })
}

/// The Installed tab's **Update** for a plug-in or filter whose update comes from the index.
pub(crate) fn update_one(app: &mut LccApp, ctx: &egui::Context, id: &str) -> Result<(), String> {
    let how = InstallAs { by_user: !app.synthetic_frame, ..InstallAs::default() };
    start_install(app, ctx, id.to_string(), how)
}

/// What a download or install said, when the Marketplace tab isn't up to show it: the Installed tab's Update
/// (from the index) and Update All end here, so the Plug-in Manager shows it as a notice.
pub(crate) fn take_message() -> Option<String> {
    let mut s = state();
    if s.message.is_empty() {
        return None;
    }
    let text = std::mem::take(&mut s.message);
    set_state(s);
    Some(text)
}

/// The Installed tab's **Update All**: every update found, each from its own source. The user's own
/// click keeps the programs they allowed; one the control channel made does not.
pub(crate) fn update_all(app: &mut LccApp, ctx: &egui::Context) -> Result<(), String> {
    let by_user = !app.synthetic_frame;
    start(app, ctx, "Downloading plug-in updates", DROP, move || Done::Updates { auto: false, by_user, downloads: market::download_updates(false) })
}

fn start_auto(app: &mut LccApp, ctx: &egui::Context) -> Result<(), String> {
    start(app, ctx, "Checking plug-ins for updates", DROP, || {
        // the index's updates are installed only from an index fetched in this pass: a saved one can be
        // stale, and its host may be what is down. The feeds answer for themselves either way.
        let index_fetched = match market::refresh() {
            Ok(()) => true,
            Err(e) => {
                log::info!("marketplace: the automatic update pass fetched nothing: {e}");
                false
            }
        };
        // the plug-ins' own feeds too, each a day after its last check
        market::check_feeds_due(&|| false);
        // the automatic pass keeps what the user allowed: a feed file is always signed by the
        // pinned key and refused when it asks for more than the installed version does
        Done::Updates { auto: true, by_user: true, downloads: market::download_updates_with(true, index_fetched) }
    })
}

const AUTO_LOOK: std::time::Duration = std::time::Duration::from_secs(30 * 60);

pub fn poll(app: &mut LccApp, ctx: &egui::Context) {
    let mut s = state();
    let first = s.auto_looked.is_none();
    // only where the app may do network work by itself and keeps its settings: not a headless session,
    // `--memory` or a `<PREFIX>_NO_PREFS` run (the same host flag as the start-up update check)
    if live() && app.startup_update_check && s.auto_looked.is_none_or(|at| at.elapsed() >= AUTO_LOOK) && !running() {
        s.auto_looked = Some(std::time::Instant::now());
        if market::auto_update_wanted()
            && (first || (market::refresh_due() && !market::last_fetch_offline()))
            && let Err(e) = start_auto(app, ctx)
        {
            log::info!("marketplace: the automatic update pass didn't start: {e}");
        }
        set_state(s.clone());
    }
    let done = {
        let mut g = task_lock();
        let Some(task) = g.as_ref() else { return };
        let done = match task.done.try_recv() {
            Ok(d) => d,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Done::Refreshed(Err(tr("the plug-in worker stopped unexpectedly").to_string())),
        };
        *g = None;
        done
    };
    match done {
        Done::Refreshed(Ok(())) => {}
        Done::Refreshed(Err(e)) => log::info!("marketplace: {e}"),
        Done::Downloaded { download: Err(e), .. } => s.message = e,
        Done::Downloaded { id, how, download: Ok(d) } => match market::install_downloaded(&mut app.session, &d, &how) {
            Ok(v) if is(&v, "installed") => {
                let (name, version) = (d.entry.name.as_str(), d.entry.version.as_str());
                let new = at(&v, "from").is_null();
                app.toast(
                    ctx,
                    if new {
                        tr_format!("Installed {name} {version}", name = name, version = version)
                    } else {
                        tr_format!("Updated {name} to version {version}", name = name, version = version)
                    },
                );
                // a new plug-in (Install, or the signer question's Install Anyway) switches to the Installed tab
                // when the Marketplace tab is showing; an update leaves the tab
                if new
                    && super::plugins::market_showing()
                    && let Some(Err(e)) = super::plugins::run(app, "plugins.page", &json!({"id": id}))
                {
                    s.message = e;
                }
            }
            Ok(v) => s.ask = Some(SignerAsk { id, name: d.entry.name.clone(), reason: at(&v, "reason").as_str().unwrap_or_default().to_string() }),
            Err(e) => s.message = e.to_string(),
        },
        Done::Updates { auto, by_user, downloads } => {
            let r = market::install_updates(&mut app.session, &downloads, auto, by_user);
            let updated = at(&r, "updated").as_array().map_or(0, Vec::len);
            if auto {
                auto_notice(app, ctx, &r, updated);
            } else {
                match (updated, first_updated(&r, "name"), first_updated(&r, "version")) {
                    (0, ..) => {}
                    (1, Some(name), Some(version)) => {
                        app.toast(ctx, tr_format!("Updated {name} to version {version}", name = name, version = version))
                    }
                    (n, ..) => app.toast(ctx, tr_format!("Updated {count} plug-ins", count = n)),
                }
            }
            if !auto && let Some(why) = at(&r, "waiting").get(0).and_then(|w| w.get("why")).and_then(Value::as_str) {
                s.message = why.to_string();
            }
        }
    }
    set_state(s);
    ctx.request_repaint();
}

/// What the automatic pass says when it installed something or left something for the user. One
/// plug-in updated: its name and both versions, with a button that goes back to the version it
/// replaced (`plugin.rollback`). Several: how many (each one's page has its own Go Back). Nothing
/// installed but one left for the user: why (the Installed tab keeps the reason too).
fn auto_notice(app: &mut LccApp, ctx: &egui::Context, r: &Value, updated: usize) {
    let first = |key: &str| first_updated(r, key).map(str::to_string);
    match (updated, first("id"), first("name"), first("version")) {
        (0, ..) => {
            let left = at(r, "waiting").as_array().and_then(|w| w.iter().find_map(|w| Some((w.get("name")?.as_str()?, w.get("why")?.as_str()?))));
            if let Some((name, why)) = left {
                app.toast(ctx, tr_format!("Not updated automatically: {reason}", reason = format!("{name}: {why}")));
            }
        }
        (1, Some(id), Some(name), Some(version)) => {
            let text = match first("was") {
                Some(was) => tr_format!("Updated {name} from version {was} to {version} automatically", name = name, was = was, version = version),
                None => tr_format!("Updated {name} to version {version}", name = name, version = version),
            };
            app.toast_with_action(ctx, text, tr("Go Back"), "plugin.rollback", json!({"id": id}));
            // the one button whose click is the user's own Go Back
            if let Some(a) = app.ui.toast_action.as_mut() {
                a.users_go_back = true;
            }
        }
        (n, ..) => app.toast(ctx, tr_format!("Updated {count} plug-ins", count = n)),
    }
}

const LIST_W: f32 = 270.0;
/// Minimum list/page height when the window shrinks.
const MIN_BODY_H: f32 = 200.0;
const MIN_PAGE_W: f32 = 380.0;
/// Tab width on open, and the narrowest its page allows.
pub(crate) const WIDTH: f32 = LIST_W + 580.0;
pub(crate) const MIN_WIDTH: f32 = LIST_W + MIN_PAGE_W;
/// Footer room (separator + row) under list and page, until measured.
const FOOTER_H: f32 = 40.0;

/// The Marketplace tab for one Plug-in Manager frame: state, the list when shown, and clicks, for [`finish`].
pub(crate) struct View {
    s: State,
    list: Option<Value>,
    actions: Vec<(&'static str, Value)>,
}

/// What the Marketplace asks the Plug-in Manager to do after its frame.
pub(crate) enum Then {
    /// Show this installed plug-in on the Installed tab.
    OpenInstalled(String),
}

/// Starts a frame of the open Plug-in Manager; `showing` = Marketplace tab shown (fetches the list the first time
/// per window opening).
pub(crate) fn begin(showing: bool) -> View {
    let mut s = state();
    let mut actions = Vec::new();
    if !s.fetched_open {
        // every opening refetches (whichever tab shows: the Installed tab's updates come from it too): nothing pinned
        s.fetched_open = true;
        // with the network known to be down the saved index is used: a fetch would only wait (the next
        // opening tries again, and the answer expires by itself)
        if live() && !market::network_unreachable() {
            actions.push(("market.refresh", Value::Null));
        }
    }
    let list = showing.then(|| {
        let list = market::listing(&json!({"query": s.query}));
        let entries = at(&list, "entries").as_array().map(Vec::as_slice).unwrap_or_default();
        if !entries.iter().any(|e| s.selected.as_deref() == at(e, "id").as_str()) {
            s.selected = entries.first().and_then(|e| at(e, "id").as_str()).map(str::to_string);
        }
        list
    });
    View { s, list, actions }
}

/// The signer question is up over the Plug-in Manager: the manager answers its Esc (below).
pub(crate) fn asking(v: &View) -> bool {
    v.s.ask.is_some()
}

/// Esc on the open Plug-in Manager: cancels the signer question if up (and says so); otherwise closes the window.
pub(crate) fn esc_answers(v: &mut View) -> bool {
    v.s.ask.take().is_some()
}

/// Plug-in Manager closed: next opening refetches; no question pending.
pub(crate) fn closed() {
    let mut s = state();
    if s.fetched_open || s.ask.is_some() {
        s.fetched_open = false;
        s.ask = None;
        set_state(s);
    }
}

/// Tab contents under the Plug-in Manager's header/tab strip; list and page fill the height down to the footer.
pub(crate) fn body_ui(ui: &mut egui::Ui, v: &mut View) {
    let Some(list) = v.list.as_ref() else { return };
    let (s, actions) = (&mut v.s, &mut v.actions);
    if !is(list, "available") {
        ui.label(tr("This build has no plug-in marketplace. Plug-ins install from files in the Plug-in Manager."));
        return;
    }
    let entries: Vec<&Value> = at(list, "entries").as_array().into_iter().flatten().collect();
    let selected = entries.iter().find(|e| s.selected.as_deref() == at(e, "id").as_str()).copied();
    let busy = running();
    ui.horizontal(|ui| {
        let field = crate::text_field::TextField::singleline("marketplaceSearch", &mut s.query).hint(tr("Search plug-ins")).width(LIST_W - 8.0);
        field.show(ui);
    });
    ui.horizontal_wrapped(|ui| {
        let mut community = at(list, "community").as_bool().unwrap_or(false);
        let c = ui.checkbox(&mut community, tr("Show community plug-ins (higher risk)"));
        crate::widgets::register(ui.ctx(), "marketplaceCommunity", c.rect);
        if c.changed() {
            actions.push(("marketplace.setCommunity", json!({"on": community})));
        }
    });
    if is(list, "community") {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            tr("Community plug-ins passed automatic checks only: nobody has reviewed what they do. Install one only if you trust its author."),
        );
    }
    if !s.message.is_empty() {
        ui.colored_label(ui.visuals().warn_fg_color, &s.message);
    }
    if let Some(err) = at(list, "error").as_str() {
        ui.colored_label(ui.visuals().warn_fg_color, tr_format!("Couldn't fetch the marketplace: {error}", error = err));
    }
    ui.separator();
    // list and page take the window's height down to the footer
    let body_h = super::plugins::body_height(ui, "marketplace", FOOTER_H, MIN_BODY_H);
    let body = ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(egui::vec2(LIST_W, body_h), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_min_size(egui::vec2(LIST_W, body_h));
            egui::ScrollArea::vertical().id_salt("marketplace-list").auto_shrink([false, false]).max_height(body_h).show_following(ui, |ui| {
                list_ui(ui, list, &entries, s.selected.as_deref(), busy, actions);
            });
        });
        let (line, _) = ui.allocate_exact_size(egui::vec2(9.0, body_h), egui::Sense::hover());
        ui.painter().vline(line.center().x, line.y_range(), ui.visuals().widgets.noninteractive.bg_stroke);
        let w = ui.available_width();
        ui.allocate_ui_with_layout(egui::vec2(w, body_h), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_min_height(body_h);
            ui.set_max_width(w);
            if let Some(e) = selected {
                egui::ScrollArea::vertical().id_salt("marketplace-page").auto_shrink([false, false]).max_height(body_h).show_following(ui, |ui| {
                    page_ui(ui, e, at(list, "platform").as_str().unwrap_or(""), busy, actions);
                });
            }
        });
    });
    ui.separator();
    footer_ui(ui, list, actions);
    super::plugins::measure_under(ui, "marketplace", body.response.rect.bottom());
}

/// Ends the frame: signer question over the window, then clicks. Returns what the Plug-in Manager does next (it
/// applies it to its own state, held this frame).
pub(crate) fn finish(app: &mut LccApp, ctx: &egui::Context, v: View) -> Option<Then> {
    let View { mut s, actions: mut queued, .. } = v;
    signer_ask_ui(ctx, &mut s, &mut queued);
    let mut then = None;
    for (id, p) in queued {
        s.message.clear();
        let r: Result<(), String> = match id {
            "market.select" => {
                s.selected = at(&p, "id").as_str().map(str::to_string);
                Ok(())
            }
            "market.refresh" => start_refresh(app, ctx),
            "market.install" => {
                let how =
                    InstallAs { by_user: !app.synthetic_frame, any_signer: is(&p, "anySigner") && !app.synthetic_frame, ..InstallAs::default() };
                start_install(app, ctx, at(&p, "id").as_str().unwrap_or("").to_string(), how)
            }
            "market.openInstalled" => {
                then = at(&p, "id").as_str().map(|id| Then::OpenInstalled(id.to_string()));
                Ok(())
            }
            "market.link" => open_link(app, &p).map(|_| ()),
            _ => app.session.execute(id, &p).map(|_| ()).map_err(|e| e.to_string()),
        };
        if let Err(e) = r {
            s.message = e;
        }
    }
    set_state(s);
    then
}

fn list_ui(ui: &mut egui::Ui, list: &Value, entries: &[&Value], selected: Option<&str>, busy: bool, actions: &mut Vec<(&'static str, Value)>) {
    if entries.is_empty() {
        ui.add_space(8.0);
        let text = if at(list, "fetchedAt").is_null() {
            if busy { tr("Fetching the list…") } else { tr("The list hasn't been fetched yet.") }
        } else if at(list, "total").as_u64() == Some(0) {
            tr("The marketplace lists nothing yet.")
        } else {
            tr("No plug-ins match.")
        };
        ui.weak(text);
    }
    for e in entries {
        let id = at(e, "id").as_str().unwrap_or("");
        if entry_row(ui, e, selected == Some(id)) {
            actions.push(("market.select", json!({"id": id})));
        }
    }
    if let Some(n) = at(list, "hiddenCommunity").as_u64().filter(|n| *n > 0) {
        ui.add_space(6.0);
        ui.weak(tr_format!("{count} community plug-ins aren't shown.", count = n));
    }
}

fn status(e: &Value) -> Option<&'static str> {
    if !at(e, "installed").is_null() {
        Some(tr("Installed"))
    } else if !is(e, "supported") {
        Some(tr("Not for this system"))
    } else {
        None
    }
}

fn paint_tier(painter: &egui::Painter, c: egui::Pos2, vetted: bool, t: &crate::theme::Tokens) {
    if vetted {
        painter.circle_filled(c, 5.5, t.accent);
        let tick = vec![c + egui::vec2(-2.6, 0.2), c + egui::vec2(-0.8, 2.0), c + egui::vec2(2.8, -1.9)];
        painter.add(egui::Shape::line(tick, egui::Stroke::new(1.4, t.chrome)));
    } else {
        painter.circle_stroke(c, 4.5, egui::Stroke::new(1.4, t.caution));
    }
}

fn entry_row(ui: &mut egui::Ui, e: &Value, selected: bool) -> bool {
    let t = crate::theme::Tokens::get(ui.ctx());
    let (id, name) = (at(e, "id").as_str().unwrap_or(""), at(e, "name").as_str().unwrap_or(""));
    let vetted = at(e, "tier").as_str() == Some("vetted");
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 42.0), egui::Sense::click());
    crate::widgets::register(ui.ctx(), format!("marketplaceEntry:{id}"), rect);
    let tier = if vetted { tr("Vetted") } else { tr("Community") };
    crate::widgets::announce_selected(&resp, format!("{name} ({tier})"), selected);
    let fill = if selected {
        t.pressed
    } else if resp.hovered() {
        t.hover
    } else {
        egui::Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 4.0, fill);
    let icon = egui::Rect::from_min_size(rect.min + egui::vec2(5.0, 7.0), egui::vec2(28.0, 28.0));
    super::plugin_icon::paint_for(ui, icon, id);
    paint_tier(ui.painter(), egui::pos2(icon.right() - 1.0, icon.bottom() - 1.0), vetted, &t);
    let left = icon.right() + 10.0;
    let right_text = status(e).unwrap_or_else(|| at(e, "version").as_str().unwrap_or(""));
    let right_color = t.text_dim;
    let right = ui.painter().text(
        egui::pos2(rect.right() - 6.0, rect.top() + 13.0),
        egui::Align2::RIGHT_CENTER,
        right_text,
        egui::FontId::proportional(11.5),
        right_color,
    );
    let name_clip = egui::Rect::from_min_max(egui::pos2(left, rect.top()), egui::pos2(right.left() - 6.0, rect.center().y + 1.0));
    let painter = ui.painter();
    painter.with_clip_rect(name_clip).text(
        egui::pos2(left, rect.top() + 13.0),
        egui::Align2::LEFT_CENTER,
        name,
        egui::FontId::proportional(13.0),
        t.text,
    );
    let sub_clip = egui::Rect::from_min_max(egui::pos2(left, rect.center().y), egui::pos2(rect.right() - 6.0, rect.bottom()));
    let summary = at(e, "summary").as_str().filter(|s| !s.is_empty()).or(at(e, "author").as_str()).unwrap_or("");
    painter.with_clip_rect(sub_clip).text(
        egui::pos2(left, rect.bottom() - 12.0),
        egui::Align2::LEFT_CENTER,
        summary,
        egui::FontId::proportional(11.0),
        t.text_dim,
    );
    resp.clicked()
}

fn chip(ui: &mut egui::Ui, text: &str, fill: egui::Color32, fg: egui::Color32) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), egui::FontId::proportional(11.5), fg);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + egui::vec2(14.0, 6.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 9.0, fill);
    ui.painter().galley(rect.min + egui::vec2(7.0, 3.0), galley, fg);
    resp
}

fn platform_name(p: &str) -> &str {
    match p {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        "android" => "Android",
        other => other,
    }
}

const SHOWN_PLATFORMS: &[&str] = &["macos", "windows", "linux", "android"];

fn strings(v: &Value) -> Vec<&str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).collect()
}

fn asks(e: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for g in strings(at(e, "permissions")) {
        let values = match g {
            "network" => strings(at(e, "network")),
            "fs" => strings(at(e, "fs")),
            "programs" => strings(at(e, "programs")),
            _ => Vec::new(),
        };
        let label = super::plugins::group_label(g);
        if values.is_empty() {
            out.push(label.to_string());
        } else {
            out.push(format!("{label}: {}", values.join(", ")));
        }
    }
    out
}

/// Selected entry's page.
fn page_ui(ui: &mut egui::Ui, e: &Value, platform: &str, busy: bool, actions: &mut Vec<(&'static str, Value)>) {
    use crate::button::{Button, Kind};
    let t = crate::theme::Tokens::get(ui.ctx());
    let text = |key: &str| e[key].as_str().unwrap_or("");
    let (id, name, version) = (text("id"), text("name"), text("version"));
    let vetted = at(e, "tier").as_str() == Some("vetted");
    let filter = at(e, "kind").as_str() == Some("filter");
    let installed = at(e, "installed").as_str();
    ui.horizontal(|ui| {
        let (icon, _) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::hover());
        super::plugin_icon::paint_for(ui, icon, id);
        ui.vertical(|ui| {
            ui.label(egui::RichText::new(name).font(t.semibold(16.0)).color(t.text));
            let by = match text("author") {
                "" => tr_format!("Version {version}", version = version),
                author => format!("{} · {author}", tr_format!("Version {version}", version = version)),
            };
            ui.weak(by);
        });
    });
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        let tier =
            if vetted { chip(ui, tr("Vetted"), t.accent, t.chrome) } else { chip(ui, tr("Community"), t.caution.gamma_multiply(0.25), t.text) };
        crate::widgets::register(ui.ctx(), format!("marketplaceTier:{id}"), tier.rect);
        chip(ui, if filter { tr("Pixel filter") } else { tr("Plug-in") }, t.inset, t.text_label);
    });
    let reviewed = match (vetted, text("reviewedBy"), text("reviewedOn")) {
        (true, "", _) => tr("A marketplace maintainer reviewed its source.").to_string(),
        (true, by, "") => tr_format!("Reviewed by {reviewer}, a marketplace maintainer.", reviewer = by),
        (true, by, on) => tr_format!("Reviewed by {reviewer}, a marketplace maintainer, on {date}.", reviewer = by, date = on),
        (false, ..) => tr("Passed automatic checks only. Nobody has reviewed what it does.").to_string(),
    };
    ui.label(egui::RichText::new(reviewed).color(if vetted { t.text_label } else { ui.visuals().warn_fg_color }));
    ui.add_space(6.0);
    if is(e, "conflict") {
        ui.colored_label(ui.visuals().warn_fg_color, tr("Another kind of module with this id is installed. Remove it in the Plug-in Manager first."));
    }
    ui.horizontal_wrapped(|ui| {
        let can = is(e, "installable") && !is(e, "conflict") && !busy;
        // an installed entry's update, automatic updates and removal are on its Installed-tab page
        if installed.is_none()
            && Button::new("Install").kind(Kind::Primary).enabled(can).busy(busy).widget(format!("button:marketplaceInstall:{id}")).show(ui).clicked()
        {
            actions.push(("market.install", json!({"id": id})));
        }
        if installed.is_some() && Button::new("Open installed plug-in").widget(format!("button:marketplaceOpenInstalled:{id}")).show(ui).clicked() {
            actions.push(("market.openInstalled", json!({"id": id})));
        }
    });
    ui.add_space(8.0);
    let description = match text("description") {
        "" => text("summary"),
        d => d,
    };
    if !description.is_empty() {
        ui.label(description);
        ui.add_space(6.0);
    }

    ui.label(egui::RichText::new(tr("Works on").to_uppercase()).small().strong());
    ui.horizontal_wrapped(|ui| {
        let supported = strings(at(e, "platforms"));
        for p in SHOWN_PLATFORMS {
            let on = supported.contains(p);
            let label = format!("{} {}", if on { "✓" } else { "×" }, platform_name(p));
            let r = if on { chip(ui, &label, t.inset, t.text) } else { chip(ui, &label, egui::Color32::TRANSPARENT, t.text_disabled) };
            crate::widgets::register(ui.ctx(), format!("marketplacePlatform:{id}:{p}:{}", if on { "yes" } else { "no" }), r.rect);
            r.on_hover_text(if on { tr("Supported") } else { tr("Not supported") });
        }
    });
    if !is(e, "supported") {
        ui.colored_label(ui.visuals().warn_fg_color, tr_format!("It isn't available for {platform}.", platform = platform_name(platform)));
    }
    let missing = strings(at(e, "missing"));
    if !missing.is_empty() {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!("{} {}", tr("It needs features this version of the app doesn't have:"), missing.join(", ")),
        );
    }
    ui.add_space(6.0);

    ui.label(egui::RichText::new(tr("May ask you for").to_uppercase()).small().strong());
    let asks = asks(e);
    if filter {
        ui.label(tr("Nothing. A pixel filter only computes pixels: it can't reach your files, your library or the network."));
    } else if asks.is_empty() {
        ui.label(tr("Nothing."));
    } else {
        for a in &asks {
            ui.label(format!("•  {a}"));
        }
        ui.weak(tr("Installing allows none of it: the plug-in asks you the first time it needs each one."));
    }
    ui.add_space(6.0);

    let mut facts: Vec<(&str, String)> = Vec::new();
    match at(e, "signer").as_str() {
        Some(fp) => facts.push((tr("Signed by"), fp.to_string())),
        None if !filter => facts.push((tr("Signed by"), tr("Nobody: the file isn't signed").to_string())),
        None => {}
    }
    if !text("license").is_empty() {
        facts.push((tr("Licence"), text("license").to_string()));
    }
    if let Some(day) = text("released").get(..10) {
        facts.push((tr("Released"), day.to_string()));
    }
    if let Some(bytes) = at(e, "size").as_u64().filter(|n| *n > 0) {
        facts.push((tr("Size"), format!("{} KB", bytes.div_ceil(1024))));
    }
    egui::Grid::new(("marketplace-facts", id)).num_columns(2).spacing([14.0, 3.0]).show(ui, |ui| {
        for (name, value) in &facts {
            ui.label(egui::RichText::new(*name).color(t.text_dim));
            ui.label(value);
            ui.end_row();
        }
    });
    ui.horizontal_wrapped(|ui| {
        for (link, label) in [("homepage", tr("Homepage")), ("repository", tr("Source Code")), ("changelog", tr("Changelog"))] {
            if let Some(url) = at(e, link).as_str()
                && let Some(host) = lcc_engine::cmd::plugins::link_host(url)
            {
                let r = ui.link(format!("{label} ({host})")).on_hover_text(url);
                crate::widgets::register(ui.ctx(), format!("link:marketplace-{link}-{id}"), r.rect);
                if r.clicked() {
                    actions.push(("market.link", json!({"id": id, "link": link})));
                }
            }
        }
    });
}

fn footer_ui(ui: &mut egui::Ui, list: &Value, actions: &mut Vec<(&'static str, Value)>) {
    use crate::button::Button;
    let row = ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if at(list, "source").is_string() && Button::new("Marketplace Website").small().widget("button:marketplaceWebsite").show(ui).clicked() {
            actions.push(("market.link", json!({})));
        }
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            let text = match at(list, "generated").as_str().and_then(|g| g.get(..10)) {
                Some(day) => tr_format!("Each plug-in's newest release, as listed on {date}.", date = day),
                None => tr("Each plug-in's newest release.").to_string(),
            };
            ui.add(egui::Label::new(egui::RichText::new(text).weak()).truncate());
        });
    });
    crate::widgets::register(ui.ctx(), "pluginsFooter", row.response.rect);
}

fn signer_ask_ui(ctx: &egui::Context, s: &mut State, actions: &mut Vec<(&'static str, Value)>) {
    use crate::button::{Button, Kind};
    let Some(ask) = s.ask.clone() else { return };
    let mut keep = true;
    let shown = egui::Window::new(tr("A different signer"))
        .title_bar(false)
        .frame(crate::dialog_frame::card_frame(ctx))
        .collapsible(false)
        .held(crate::dialog_window::Kind::Question, signer_key(), 420.0)
        .show(ctx, |ui| {
            crate::dialog_frame::card_header(ui, tr("A different signer"), None);
            ui.label(&ask.reason);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if Button::new("Cancel").kind(Kind::Primary).widget("button:marketplaceSignerCancel").show(ui).clicked() {
                    keep = false;
                }
                if Button::new("Install Anyway").widget("button:marketplaceSignerAccept").show(ui).clicked() {
                    actions.push(("market.install", json!({"id": ask.id, "anySigner": true})));
                    keep = false;
                }
            });
        });
    // drawn over the Plug-in Manager: its layer wins
    if let Some(w) = &shown {
        ctx.memory_mut(|m| m.set_modal_layer(w.response.layer_id));
    }
    if !keep {
        s.ask = None;
    }
}
