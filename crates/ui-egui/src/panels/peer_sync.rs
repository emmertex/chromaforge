//! Settings ▸ Sync: a main page (this device, one row per other device, syncing the open catalog, storage) and the
//! pages it leads to ([`Page`]): pairing (find, a code both people confirm), what this device shares (with its name,
//! camera roll and addresses), and one per other device (status, address, what to keep of it, remove). A tab wide
//! enough shows the main page beside the chosen one. All via the engine's `sync.*` commands
//! ([`lcc_engine::device_sync`]); no network or disk access here.
//!
//! [`pump`] runs every frame, Settings open or not: starts the service once devices are paired, keeps the status
//! known (slowly while the tab is closed), runs `sync.tick` each second while sync runs (0.15 s during an exchange).
//! [`dialogs`] asks how to share a collection created while syncing; [`waiting`] counts what needs an answer (the top
//! bar's cloud shows it).

use crate::dialog_window::HoldWidth as _;
use crate::json_ext::JsonExt as _;
use crate::popup_typeahead::PopupItems;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use egui::RichText;
use lcc_brand::msgid;
use lcc_sync::model::{Grant, Take};
use lcc_sync::pill::Pill;
use serde_json::{Value, json};

use crate::LccApp;
use crate::i18n::{tr, tr_format};
use crate::icons::Icon;
use crate::theme::Tokens;
use crate::widgets::{register, text_button};

const STOP_AFTER: f64 = 1.0;
const POLL_EVERY: f64 = 0.4;
const POLL_CLOSED: f64 = 2.0;
const TICK_EVERY: f64 = 1.0;
/// Tick interval during an exchange (seconds): each round waits for both apps' next tick, so a slow one crawls.
const TICK_BUSY: f64 = 0.15;
/// Fast ticks continue this long after a tick that answered/started an exchange, bridging rounds with no job (seconds).
const BUSY_FOR: f64 = 2.0;
/// After this long looking with nothing found, the tab says what to check (seconds).
const HINT_AFTER: f64 = 10.0;
/// From this width the tab shows the main page and the chosen page side by side.
const TWO_COLUMNS: f32 = 600.0;
/// Room between the two columns (the cards reach past their column at each side).
const COLUMN_GAP: f32 = 32.0;

/// Which page of the tab is open. A tab wide enough shows [`Page::Main`] beside the others, with
/// [`Page::Sharing`] chosen while `Main` is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Page {
    #[default]
    Main,
    Pairing,
    Sharing,
    /// Another device, by its id.
    Device(String),
}

/// Where the tab is, kept while Settings is open.
#[derive(Default)]
struct Nav {
    page: Page,
    /// The page drawn last: another one starts at its top.
    drawn: Page,
    /// The tab showed two columns.
    wide: bool,
    /// A pairing was in progress: a new one opens its page once.
    pairing: bool,
    /// The pairing page was opened, or not needed, because of no other device.
    first: bool,
    /// The pairing page shown was opened for that, and not by the person: Back leaves the tab.
    unasked: bool,
    /// An invitation was waiting: a new one shows the main page once.
    offered: bool,
    /// "Share everything" was unticked, or a collection chosen by itself: the list stays.
    choosing: bool,
    /// The device whose "Change for some collections" is folded open.
    some: Option<String>,
    /// A search reads a page with that row folded, to tell what only its collections say.
    read_closed: bool,
    /// The Settings search the tab last went to.
    searched: String,
    /// How tall the tab was last drawn: kept while its pages are read for a search.
    height: f32,
}

#[derive(Clone, Debug, PartialEq)]
struct Setup {
    device: String,
    name: String,
    catalogue: bool,
    keep_mine: bool,
}

#[derive(Default)]
pub struct PeerSyncUi {
    /// The last `sync.status` (shared: the screen takes a handle each frame instead of a copy).
    pub(crate) status: Arc<Value>,
    polled: f64,
    seen: f64,
    pub(crate) finding: Option<f64>,
    pub(crate) started: bool,
    name: String,
    name_loaded: bool,
    pub(crate) errors: BTreeMap<String, String>,
    /// Each paired device's "Address" field (by id): its text as typed, and the saved address it started from.
    addresses: BTreeMap<String, (String, String)>,
    /// The text of "Device not listed? Enter its address:".
    pair_address: String,
    /// The pairing in progress was started with that address: once it succeeded, the field empties.
    pair_address_sent: bool,
    ticked: f64,
    /// The engine was given a waker that repaints on a queued job ([`pump`]).
    waker_set: bool,
    /// Until when ticks run at [`TICK_BUSY`]: an exchange is going.
    busy_until: f64,
    setup: Option<Setup>,
    confirm_remove: Option<String>,
    confirm_leave: bool,
    later: BTreeSet<u64>,
    nav: Nav,
}

impl PeerSyncUi {
    /// Drops the typed "Address" text of devices that are no longer paired, so it doesn't come back if one is paired again.
    fn forget_unpaired(&mut self, paired: &[Value]) {
        self.addresses.retain(|id, _| paired.iter().any(|d| s(d, "deviceId") == id));
    }

    /// The text of a paired device's "Address" field, whose saved address is `saved`. One saved elsewhere meanwhile
    /// (a pairing by address) replaces what the field held, or leaving the field would put the old one back.
    fn address_text(&mut self, id: &str, saved: &str) -> &mut String {
        let (text, was) = self.addresses.entry(id.to_string()).or_insert_with(|| (saved.to_string(), saved.to_string()));
        if was != saved {
            (*text, *was) = (saved.to_string(), saved.to_string());
        }
        text
    }

    #[cfg(test)]
    pub(crate) fn addresses_in_status(&self) -> Vec<String> {
        arr(&self.status, "addresses").iter().filter_map(|a| a.as_str().map(str::to_string)).collect()
    }

    #[cfg(test)]
    pub(crate) fn status_port(&self) -> Option<u64> {
        self.status["port"].as_u64()
    }

    #[cfg(test)]
    pub(crate) fn status_pairing(&self) -> &Value {
        &self.status["pairing"]
    }

    #[cfg(test)]
    pub(crate) fn pair_address_typed(&self) -> &str {
        &self.pair_address
    }

    #[cfg(test)]
    pub(crate) fn page(&self) -> &Page {
        &self.nav.page
    }

    #[cfg(test)]
    pub(crate) fn set_status_for_test(&mut self, status: Value) {
        self.status = Arc::new(status);
        self.polled = f64::INFINITY;
        self.finding = Some(f64::NEG_INFINITY);
        self.started = true;
    }
}

fn run(app: &mut LccApp, key: &str, cmd: &str, params: Value) -> Option<Value> {
    match app.session.execute(cmd, &params) {
        Ok(v) => {
            app.peer_sync.errors.remove(key);
            if v.get("catalogue").is_some() || v.get("paired").is_some() {
                app.peer_sync.status = Arc::new(v.clone());
            }
            Some(v)
        }
        Err(e) => {
            app.peer_sync.errors.insert(key.to_string(), e.to_string());
            None
        }
    }
}

fn error_line(app: &LccApp, ui: &mut egui::Ui, t: &Tokens, key: &str) {
    if let Some(e) = app.peer_sync.errors.get(key) {
        let r = crate::dialog_frame::note(ui, RichText::new(e).size(11.0).color(t.reject));
        register(ui.ctx(), format!("error:sync-{key}"), r.rect);
    }
}

#[cfg(test)]
impl PeerSyncUi {
    /// What the Name field holds.
    pub(crate) fn shown_name(&self) -> &str {
        &self.name
    }
}

pub fn pump(app: &mut LccApp, ctx: &egui::Context) {
    let now = ctx.input(|i| i.time);
    if !app.peer_sync.waker_set {
        // a job queued by an exchange thread wakes the next frame, which ticks at once instead of waiting for the timer
        app.peer_sync.waker_set = true;
        let ctx = ctx.clone();
        app.session.device_sync.set_waker(Some(Arc::new(move || ctx.request_repaint())));
    }
    // Settings closed: the tab starts from its first page the next time
    if app.ui.dialog.is_none() {
        app.peer_sync.nav = Nav::default();
        app.peer_sync.confirm_remove = None;
        app.peer_sync.confirm_leave = false;
    }
    let closed = now - app.peer_sync.seen > STOP_AFTER;
    if app.peer_sync.finding.is_some() && closed {
        app.peer_sync.finding = None;
        let _ = app.session.execute("sync.find", &json!({"on": false}));
    }
    // Settings ▸ Sync ▸ Previews kept on this device (a lower size removes previews at once; unchanged, nothing)
    app.session.set_sync_preview_keep_mb(app.ui.settings.sync_preview_keep_mb);
    if !app.peer_sync.started && app.example_machine.is_none() {
        app.peer_sync.started = true;
        match app.session.execute("sync.start", &json!({})) {
            Ok(v) => {
                if running(&v) {
                    *Arc::make_mut(&mut app.peer_sync.status).field_mut("running") = json!(true);
                    app.peer_sync.ticked = f64::NEG_INFINITY;
                }
            }
            Err(e) => log::info!("sync: {e}"),
        }
    }
    if closed && now - app.peer_sync.polled >= POLL_CLOSED {
        app.peer_sync.polled = now;
        if let Ok(v) = app.session.execute("sync.status", &json!({})) {
            app.peer_sync.status = Arc::new(v);
        }
    }
    let every = if exchanging(&app.peer_sync.status) || now < app.peer_sync.busy_until { TICK_BUSY } else { TICK_EVERY };
    if running(&app.peer_sync.status) && tick_due(now, app.peer_sync.ticked, every, app.session.device_sync.jobs_pending()) {
        app.peer_sync.ticked = now;
        match app.session.execute("sync.tick", &json!({})) {
            // (the tick reports jobs answered/exchanges started: no status call needed)
            Ok(v) => {
                if v.get("jobs").and_then(Value::as_u64).unwrap_or(0) + v.get("started").and_then(Value::as_u64).unwrap_or(0) > 0 {
                    app.peer_sync.busy_until = now + BUSY_FOR;
                }
            }
            Err(e) => log::info!("sync tick: {e}"),
        }
    }
    if running(&app.peer_sync.status) {
        let next = if exchanging(&app.peer_sync.status) || now < app.peer_sync.busy_until { TICK_BUSY } else { TICK_EVERY };
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(next));
    }
}

/// "Previews 1,234 / 2,950 · Originals 0 / 12" from a `progress` list (`[{depth, have, want}]`, one
/// per depth something is wanted at). Empty when nothing is taken. A depth is named here as it is
/// added to the engine's levels (an unknown one is shown by its own name).
fn progress_text(progress: &Value) -> String {
    let levels = progress.as_array().map(Vec::as_slice).unwrap_or_default();
    // (nothing more is to come: what can't be had is said by itself, not as a count still to reach)
    let finished = levels.iter().all(|l| number(l, "have").saturating_add(number(l, "gone")) >= number(l, "want"));
    let parts: Vec<String> = levels
        .iter()
        .map(|l| {
            let name = match s(l, "depth") {
                "thumb" => tr("Thumbnails").to_string(),
                "preview" => tr("Previews").to_string(),
                "full" => tr("Originals").to_string(),
                other => other.to_string(),
            };
            let n = |k: &str| group_of(number(l, k));
            if finished && number(l, "gone") > 0 {
                tr_format!("{what} {have} · {n} not available", what = name, have = n("have"), n = n("gone"))
            } else {
                format!("{name} {} / {}", n("have"), n("want"))
            }
        })
        .collect();
    parts.join(" · ")
}

/// [`progress_text`], and "Syncing…" after it while an exchange runs and something is still missing.
fn progress_line(progress: &Value, busy: bool) -> String {
    let text = progress_text(progress);
    let behind = progress.as_array().is_some_and(|a| a.iter().any(|l| number(l, "have").saturating_add(number(l, "gone")) < number(l, "want")));
    if busy && behind { format!("{text} · {}", tr("Syncing…")) } else { text }
}

/// `sync.tick` due this frame: timer elapsed, or an exchange thread has a job waiting (the timer only paces periodic
/// exchange scheduling).
fn tick_due(now: f64, ticked: f64, every: f64, jobs_pending: bool) -> bool {
    jobs_pending || now - ticked >= every
}

/// Last status shows an exchange running with some device.
fn exchanging(status: &Value) -> bool {
    status.get("links").and_then(Value::as_object).is_some_and(|l| l.values().any(|d| d.get("running").and_then(Value::as_bool) == Some(true)))
}

/// Open catalog syncs with other devices (as last known; [`pump`] keeps it fresh).
pub(crate) fn catalog_syncs(app: &LccApp) -> bool {
    !app.peer_sync.status.field("catalogue").field("group").is_null()
}

fn running(v: &Value) -> bool {
    v.get("running").and_then(Value::as_bool).unwrap_or(false)
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn arr(v: &Value, key: &str) -> Vec<Value> {
    v.get(key).and_then(Value::as_array).cloned().unwrap_or_default()
}

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn undecided(app: &LccApp) -> Vec<(u64, String)> {
    arr(app.peer_sync.status.field("catalogue"), "undecided")
        .iter()
        .filter_map(|u| Some((u.get("album")?.as_u64()?, s(u, "name").to_string())))
        .filter(|(a, _)| !app.peer_sync.later.contains(a))
        .collect()
}

pub fn waiting(app: &LccApp) -> usize {
    arr(&app.peer_sync.status, "offers").len() + undecided(app).len()
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// "Live · synced 2 min ago" / "Offline · last synced on 2026-12-12"; "Live" or "Offline" alone before the first.
fn idle_text(online: bool, last: i64, now: i64) -> String {
    let state = if online { tr("Live") } else { tr("Offline") };
    if last <= 0 {
        return state.to_string();
    }
    let ago = now.saturating_sub(last).max(0);
    let date = || {
        let stamp = lcc_catalog::dates::local(last).unwrap_or_else(|| lcc_catalog::dates::civil(last));
        stamp.get(..10).unwrap_or(&stamp).to_string()
    };
    let synced = if online {
        match ago {
            0..60 => tr("synced just now").to_string(),
            60..3600 => tr_format!("synced {n} min ago", n = ago / 60),
            3600..86_400 => tr_format!("synced {n} h ago", n = ago / 3600),
            _ => tr_format!("synced on {date}", date = date()),
        }
    } else {
        match ago {
            0..60 => tr("last synced just now").to_string(),
            60..3600 => tr_format!("last synced {n} min ago", n = ago / 60),
            3600..86_400 => tr_format!("last synced {n} h ago", n = ago / 3600),
            _ => tr_format!("last synced on {date}", date = date()),
        }
    };
    format!("{state} · {synced}")
}

/// How a device's status line reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    /// Something only a person can put right.
    Error,
    Caution,
    Quiet,
    /// Cut off and carrying on by itself: quiet words, an orange dot.
    Paused,
}

fn number(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn group_of(v: u64) -> String {
    super::grid::group_digits(usize::try_from(v).unwrap_or(usize::MAX))
}

fn depth_name(depth: &str) -> &str {
    match depth {
        "thumb" => tr("Thumbnails"),
        "preview" => tr("Previews"),
        "full" => tr("Originals"),
        other => other,
    }
}

/// Levels held, wanted, and missing for good (the other device can't supply them), by depth.
type Levels = BTreeMap<String, (u64, u64, u64)>;

fn add_levels(into: &mut Levels, progress: &Value) {
    for l in progress.as_array().into_iter().flatten() {
        let at = into.entry(s(l, "depth").to_string()).or_default();
        at.0 = at.0.saturating_add(number(l, "have"));
        at.1 = at.1.saturating_add(number(l, "want"));
        at.2 = at.2.saturating_add(number(l, "gone"));
    }
}

/// What this device takes of device `id`'s collections: the photo records held and wanted, and the files by depth.
/// While everything taken is that device's, the catalog's totals (which count a photo once).
fn taken_from(status: &Value, id: &str) -> ((u64, u64), Levels) {
    let cat = status.field("catalogue");
    let theirs: Vec<&Value> = cat.get("collections").and_then(Value::as_array).into_iter().flatten().filter(|c| !flag(c, "mine")).collect();
    let taken = |c: &&Value| {
        number(c.field("details"), "want") > 0 || c.field("progress").as_array().is_some_and(|a| a.iter().any(|l| number(l, "want") > 0))
    };
    let mut levels = Levels::new();
    let mut details = (0u64, 0u64);
    let only = theirs.iter().any(taken) && theirs.iter().filter(|c| taken(c)).all(|c| s(c, "owner") == id && !flag(c, "immich"));
    if only && !cat.field("details").is_null() {
        add_levels(&mut levels, cat.field("progress"));
        return ((number(cat.field("details"), "have"), number(cat.field("details"), "want")), levels);
    }
    for c in theirs.iter().filter(|c| s(c, "owner") == id && !flag(c, "immich")) {
        add_levels(&mut levels, c.field("progress"));
        details.0 = details.0.saturating_add(number(c.field("details"), "have"));
        details.1 = details.1.saturating_add(number(c.field("details"), "want"));
    }
    (details, levels)
}

/// "Live · 37 have no thumbnail on Computer", when device `id` answered it can't supply some of what is taken from it.
fn lacking_line(status: &Value, id: &str, name: &str) -> Option<String> {
    let depths = status.field("catalogue").field("lacks").field(id);
    let (thumbs, previews, originals) = (number(depths, "thumb"), number(depths, "preview"), number(depths, "full"));
    let all = thumbs.saturating_add(previews).saturating_add(originals);
    if all == 0 {
        return None;
    }
    let n = group_of(all);
    let what = if all == thumbs {
        if all == 1 {
            tr_format!("1 has no thumbnail on {name}", name = name)
        } else {
            tr_format!("{n} have no thumbnail on {name}", n = n, name = name)
        }
    } else if all == previews {
        if all == 1 { tr_format!("1 has no preview on {name}", name = name) } else { tr_format!("{n} have no preview on {name}", n = n, name = name) }
    } else if all == originals {
        if all == 1 {
            tr_format!("1 has no original on {name}", name = name)
        } else {
            tr_format!("{n} have no original on {name}", n = n, name = name)
        }
    } else {
        tr_format!("{n} can't be had from {name}", n = n, name = name)
    };
    Some(format!("{} · {what}", tr("Live")))
}

/// The one status line of the device `id`, from `sync.status` (the first that applies): not paired there or an
/// error; while an exchange runs, the list of photos, their details, the deepest level of files still missing, or
/// "Syncing…"; after a cut-off, "Reconnecting…" while the device is being tried, or paused when the last try got no
/// answer; live, and how many it can't supply once only those are missing; else live or offline with the last exchange.
fn device_status(status: &Value, id: &str, now: i64) -> (String, Tone) {
    fn find<'a>(list: Option<&'a Value>, id: &str) -> Option<&'a Value> {
        list.and_then(Value::as_array).and_then(|a| a.iter().find(|d| s(d, "deviceId") == id))
    }
    let paired = find(status.get("paired"), id);
    let member = find(status.field("catalogue").field("group").get("devices"), id);
    if paired.is_some_and(|d| flag(d, "notPairedThere")) {
        return (tr("Not paired on the other device: pair again").to_string(), Tone::Caution);
    }
    if paired.is_none() && member.is_some_and(|d| !flag(d, "paired")) {
        return (tr("Not paired with this device").to_string(), Tone::Caution);
    }
    let link = status.field("links").field(id);
    let error = s(link, "error");
    if !error.is_empty() {
        return (error.to_string(), Tone::Error);
    }
    // (the engine clears `interrupted` once both sides have said hello: running and interrupted is a try under way)
    let interrupted = flag(link, "interrupted");
    let reconnecting = || (tr("Reconnecting…").to_string(), Tone::Quiet);
    if flag(link, "running") && interrupted {
        return reconnecting();
    }
    let ((have, want), levels) = taken_from(status, id);
    let online = paired.or(member).is_some_and(|d| flag(d, "online"));
    let name = paired.or(member).map_or("", |d| s(d, "name"));
    // (once nothing more can come: said the same whether an exchange runs or not, or the line would flip)
    let finished = have >= want && levels.values().all(|(h, w, g)| h.saturating_add(*g) >= *w);
    let lacking = if online && finished && !interrupted { lacking_line(status, id, name) } else { None };
    if flag(link, "running") {
        if have < want {
            let line = if have == 0 {
                tr_format!("Getting the list of photos: {n} so far", n = group_of(want))
            } else {
                tr_format!("Getting photo details: {have} of {want}", have = group_of(have), want = group_of(want))
            };
            return (line, Tone::Quiet);
        }
        // the deepest first; a depth added later comes before all, by its own name
        let rank = |d: &str| match d {
            "thumb" => 0,
            "preview" => 1,
            "full" => 2,
            _ => 3,
        };
        let missing = levels.iter().filter(|(_, (h, w, g))| h.saturating_add(*g) < *w).max_by_key(|(d, _)| rank(d));
        let line = match missing {
            Some((depth, (h, w, _))) => tr_format!("{what} {have} of {want}", what = depth_name(depth), have = group_of(*h), want = group_of(*w)),
            None => lacking.unwrap_or_else(|| tr("Syncing…").to_string()),
        };
        return (line, Tone::Quiet);
    }
    // (one that is away is offline: there is nothing for it to carry on with just now)
    if online && interrupted {
        if number(link, "unheard") == 0 {
            return reconnecting();
        }
        return (tr_format!("Paused: {name} can't be reached. Carries on by itself.", name = name), Tone::Paused);
    }
    if let Some(line) = lacking {
        return (line, Tone::Quiet);
    }
    (idle_text(online, link.get("last").and_then(Value::as_i64).unwrap_or(0), now), Tone::Quiet)
}

/// Another device as the tab lists it: paired, in the sync, or the owner of a listed collection.
#[derive(Clone, Debug)]
struct Other {
    id: String,
    name: String,
    online: bool,
    paired: Option<Value>,
    member: bool,
}

fn others(st: &Value) -> Vec<Other> {
    let mut out: Vec<Other> = arr(st, "paired")
        .into_iter()
        .map(|d| Other { id: s(&d, "deviceId").into(), name: s(&d, "name").into(), online: flag(&d, "online"), paired: Some(d), member: false })
        .collect();
    let cat = st.field("catalogue");
    let members = arr(cat.field("group"), "devices");
    for d in members.iter().filter(|d| !flag(d, "me") && !flag(d, "left")) {
        match out.iter_mut().find(|o| o.id == s(d, "deviceId")) {
            Some(o) => o.member = true,
            None => {
                out.push(Other { id: s(d, "deviceId").into(), name: s(d, "name").into(), online: flag(d, "online"), paired: None, member: true });
            }
        }
    }
    for c in arr(cat, "collections") {
        let owner = s(&c, "owner");
        if !flag(&c, "mine") && !flag(&c, "immich") && !owner.is_empty() && !out.iter().any(|o| o.id == owner) {
            out.push(Other { id: owner.into(), name: s(&c, "ownerName").into(), online: false, paired: None, member: false });
        }
    }
    out
}

/// Back (Android) or Esc: from a page of the tab to its first page. False when there is nowhere
/// further back to go in the tab.
pub(crate) fn back(app: &mut LccApp) -> bool {
    if !can_go_back(app) {
        return false;
    }
    first_page(app);
    true
}

fn first_page(app: &mut LccApp) {
    app.peer_sync.nav.page = Page::Main;
    app.peer_sync.confirm_remove = None;
}

/// The Sync tab is open on an inner page the person went to, with no first page beside it.
pub(crate) fn can_go_back(app: &LccApp) -> bool {
    matches!(&app.ui.dialog, Some(crate::state::Dialog::Settings { tab }) if crate::settings_screen::section_of(tab) == "sync")
        && !app.peer_sync.nav.wide
        && app.peer_sync.nav.page != Page::Main
        && !app.peer_sync.nav.unasked
}

pub fn settings_tab(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    let now = ui.input(|i| i.time);
    if !crate::settings_search::off_screen(ui.ctx()) {
        app.peer_sync.seen = now;
        if app.peer_sync.finding.is_none() {
            app.peer_sync.finding = Some(now);
            if app.example_machine.is_none() && run(app, "find", "sync.find", json!({"on": true})).is_some() {
                app.peer_sync.polled = now;
            }
        }
        if now - app.peer_sync.polled >= POLL_EVERY {
            app.peer_sync.polled = now;
            if let Ok(v) = app.session.execute("sync.status", &json!({})) {
                app.peer_sync.status = Arc::new(v);
            }
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(POLL_EVERY));
    }
    let mut st = app.peer_sync.status.clone();
    if let Some(m) = &app.example_machine {
        crate::example_machine::sync_status(Arc::make_mut(&mut st), &m.device_name);
    }
    if !app.peer_sync.name_loaded && !s(&st, "name").is_empty() {
        app.peer_sync.name = s(&st, "name").to_string();
        app.peer_sync.name_loaded = true;
    }

    let cat = st.get("catalogue").filter(|c| !c.is_null()).cloned();
    if cat.as_ref().is_some_and(|c| c.field("opening") == true) && !crate::settings_search::off_screen(ui.ctx()) {
        // (whether this catalog syncs, and with what, isn't read yet)
        ui.label(tr("Opening your catalog"));
        return;
    }
    let group = cat.as_ref().and_then(|c| c.get("group")).filter(|g| !g.is_null()).cloned();
    let view = View {
        rows: cat.as_ref().zip(group.as_ref()).map(|(c, g)| rows(app, c, g)).unwrap_or_default(),
        others: others(&st),
        st: st.clone(),
        cat,
        group,
    };
    // (a column of the tab, and a phone's screen, have no room for a label column)
    let stack = !crate::dialog_frame::plain(ui);
    let draw = |app: &mut LccApp, ui: &mut egui::Ui| {
        if crate::settings_search::off_screen(ui.ctx()) {
            // every page, so the search finds what is on each
            for page in view.pages() {
                draw_page(app, ui, t, &view, &page, now, true, true);
                crate::dialog_frame::group_end(ui);
            }
        } else {
            on_screen(app, ui, t, &view, now);
        }
    };
    if stack { crate::dialog_frame::stacked_rows(ui, |ui| draw(app, ui)) } else { draw(app, ui) }
}

/// What one frame of the tab draws from.
struct View {
    st: Arc<Value>,
    cat: Option<Value>,
    group: Option<Value>,
    /// The catalog's collections while it syncs ([`rows`]).
    rows: Vec<Row>,
    others: Vec<Other>,
}

impl View {
    fn pages(&self) -> Vec<Page> {
        [Page::Main, Page::Pairing, Page::Sharing].into_iter().chain(self.others.iter().map(|o| Page::Device(o.id.clone()))).collect()
    }

    fn own(&self) -> impl Iterator<Item = &Row> {
        self.rows.iter().filter(|r| r.mine && !r.immich)
    }
}

/// Opens the page that needs the person: a pairing that starts (also one asked by the other device), the pairing
/// page while there is no other device, the main page for a new invitation; and leaves a device's page once the
/// device is gone.
fn follow(app: &mut LccApp, view: &View) {
    let st = &view.st;
    let pairing = st.get("pairing").filter(|p| !p.is_null());
    let stage = pairing.map_or("", |p| s(p, "stage"));
    let active = matches!(stage, "connecting" | "confirm" | "waiting");
    if !active {
        let sent = std::mem::take(&mut app.peer_sync.pair_address_sent);
        if sent && stage == "paired" && !pairing.is_some_and(|p| flag(p, "incoming")) {
            app.peer_sync.pair_address.clear();
        }
    }
    app.peer_sync.forget_unpaired(&arr(st, "paired"));
    // (nothing is known before the first status)
    if st.get("paired").is_none() {
        return;
    }
    let nav = &mut app.peer_sync.nav;
    if let Page::Device(id) = &nav.page
        && !view.others.iter().any(|o| o.id == *id)
    {
        nav.page = Page::Main;
    }
    let offered = !arr(st, "offers").is_empty();
    if offered && !nav.offered && !active {
        nav.page = Page::Main;
    }
    nav.offered = offered;
    if !nav.first {
        nav.first = true;
        if view.others.is_empty() && !offered {
            nav.page = Page::Pairing;
            nav.unasked = true;
        }
    }
    nav.unasked &= nav.page == Page::Pairing;
    if active && !nav.pairing {
        nav.page = Page::Pairing;
    }
    nav.pairing = active;
}

/// A Settings search for something on a page that isn't open opens that page. True when the pages were read in
/// this pass: then none may be drawn on screen in it too (their fields' ids are their own), and it is thrown away.
fn go_to_search(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, view: &View, now: f64, wide: bool) -> bool {
    let query = app.modern_sheets.settings.search.clone();
    if app.peer_sync.nav.searched == query {
        return false;
    }
    // (in a pass egui draws nothing in, a page says nothing: read them in the next)
    if !ui.is_visible() {
        ui.ctx().request_repaint();
        return false;
    }
    app.peer_sync.nav.searched = query.clone();
    let words = crate::settings_search::words(&query);
    if words.is_empty() {
        return false;
    }
    // each page folded, and apart from it what its folded row holds: a word only there opens the row
    let mut said: Vec<(Page, String)> = Vec::new();
    let mut folded: Vec<(Page, String)> = Vec::new();
    app.peer_sync.nav.read_closed = true;
    for (i, page) in view.pages().into_iter().enumerate() {
        let salt = format!("syncPage{i}");
        let mut text = crate::settings_search::read_apart(app, ui, "sync", &salt, |app, ui| draw_page(app, ui, t, view, &page, now, true, true));
        if let Page::Device(id) = &page {
            let theirs: Vec<&Row> = view.rows.iter().filter(|r| !r.mine && !r.immich && r.owner_id == *id).collect();
            if view.others.iter().any(|o| o.id == *id && o.member) && folds(&theirs, above(view, id, &theirs)) {
                let salt = format!("syncFold{i}");
                let inside = crate::settings_search::read_apart(app, ui, "sync", &salt, |app, ui| {
                    fold_rows(app, ui, t, &theirs, above(view, id, &theirs));
                });
                folded.push((page.clone(), std::mem::take(&mut text)));
                text = format!("{}\n{inside}", folded.last().map_or("", |(_, closed)| closed.as_str()));
            }
        }
        said.push((page, text));
    }
    app.peer_sync.nav.read_closed = false;
    let hits = |page: &Page| said.iter().find(|(p, _)| p == page).map_or(0, |(_, text)| words.iter().filter(|w| text.contains(w.as_str())).count());
    let open = app.peer_sync.nav.page.clone();
    let shown = if !wide {
        hits(&open)
    } else {
        let right = if open == Page::Main { Page::Sharing } else { open.clone() };
        hits(&Page::Main).max(hits(&right))
    };
    // (the first of the pages with the most of the words, if it has more than what is shown)
    if let Some((page, _)) = said.iter().rev().max_by_key(|(p, _)| hits(p))
        && hits(page) > shown
    {
        app.peer_sync.nav.page = page.clone();
    }
    let chosen = app.peer_sync.nav.page.clone();
    if let Page::Device(id) = &chosen
        && let Some((_, closed)) = folded.iter().find(|(p, _)| *p == chosen)
        && let Some((_, all)) = said.iter().find(|(p, _)| *p == chosen)
        && words.iter().any(|w| all.contains(w.as_str()) && !closed.contains(w.as_str()))
    {
        app.peer_sync.nav.some = Some(id.clone());
    }
    true
}

fn on_screen(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, view: &View, now: f64) {
    let wide = ui.available_width() >= TWO_COLUMNS;
    app.peer_sync.nav.wide = wide;
    follow(app, view);
    if go_to_search(app, ui, t, view, now, wide) {
        ui.add_space(app.peer_sync.nav.height);
        ui.ctx().request_discard("the sync pages were read for a search");
        ui.ctx().request_repaint();
        return;
    }
    let top = ui.cursor().top();
    draw_shown(app, ui, t, view, now, wide);
    app.peer_sync.nav.height = (ui.cursor().top() - top).max(0.0);
}

/// The chosen page, or the main page and the page beside it.
fn draw_shown(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, view: &View, now: f64, wide: bool) {
    let page = app.peer_sync.nav.page.clone();
    // (folded again each time the page is opened)
    if app.peer_sync.nav.some.as_ref().is_some_and(|d| page != Page::Device(d.clone())) {
        app.peer_sync.nav.some = None;
    }
    if app.peer_sync.nav.drawn != page {
        app.peer_sync.nav.drawn = page.clone();
        ui.scroll_to_cursor_animation(Some(egui::Align::TOP), egui::style::ScrollAnimation::none());
        ui.ctx().request_repaint();
    }
    if !wide {
        in_cards(ui, |ui| draw_page(app, ui, t, view, &page, now, false, false));
        return;
    }
    crate::dialog_frame::group_end(ui);
    let right_page = if page == Page::Main { Page::Sharing } else { page };
    let room = ui.available_width();
    let left_w = (room * 0.38).clamp(230.0, 300.0).floor();
    let right_w = (room - left_w - COLUMN_GAP).floor().max(1.0);
    ui.horizontal_top(|ui| {
        let gap = ui.spacing().item_spacing.x;
        ui.spacing_mut().item_spacing.x = 0.0;
        let column = |ui: &mut egui::Ui, w: f32, add: &mut dyn FnMut(&mut egui::Ui)| {
            ui.allocate_ui_with_layout(egui::vec2(w, 1.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.set_width(w);
                add(ui);
                crate::dialog_frame::group_end(ui);
            })
            .response
            .rect
        };
        let left = column(ui, left_w, &mut |ui| {
            let r = ui.min_rect();
            in_cards(ui, |ui| draw_page(app, ui, t, view, &Page::Main, now, true, false));
            register(ui.ctx(), "panel:syncMain", egui::Rect::from_min_size(r.min, egui::vec2(left_w, ui.min_rect().height())));
        });
        ui.add_space(COLUMN_GAP);
        let right = column(ui, right_w, &mut |ui| {
            let r = ui.min_rect();
            in_cards(ui, |ui| draw_page(app, ui, t, view, &right_page, now, true, false));
            register(ui.ctx(), "panel:syncPage", egui::Rect::from_min_size(r.min, egui::vec2(right_w, ui.min_rect().height())));
        });
        let x = left.left() + left_w + COLUMN_GAP / 2.0;
        ui.painter().vline(x, left.top()..=left.bottom().max(right.bottom()), egui::Stroke::new(1.0, t.divider));
    });
}

/// Starts an untitled card for what follows, in the looks whose headings start the titled ones (the Compact
/// layout's cards are [`in_cards`]).
fn card(ui: &mut egui::Ui) {
    if !crate::look::active(ui.ctx()) {
        crate::dialog_frame::group_begin(ui, None);
    }
}

/// `add` in the Compact layout's cards (each heading starts one), in the other looks as it is.
fn in_cards(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    if crate::look::active(ui.ctx()) && !crate::settings_search::off_screen(ui.ctx()) {
        // (a card sets its own rows beside their labels: these columns are too narrow for that)
        super::settings_cards::single(ui, |ui| crate::dialog_frame::stacked_rows(ui, add));
    } else {
        add(ui);
    }
}

/// One page. `beside`: it stands next to the main page (or is read for the search), so it has no back row.
#[allow(clippy::too_many_arguments)]
fn draw_page(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, view: &View, page: &Page, now: f64, beside: bool, reading: bool) {
    match page {
        Page::Main => main_page(app, ui, t, view, beside, reading),
        Page::Pairing => pairing_page(app, ui, t, view, now, beside),
        Page::Sharing => sharing_page(app, ui, t, view, beside, reading),
        Page::Device(id) => {
            if let Some(o) = view.others.iter().find(|o| o.id == *id) {
                device_page(app, ui, t, view, o, beside, reading);
            }
        }
    }
}

/// A page's title; on a page of its own, after the key that leads back.
fn page_title(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, title: &str, beside: bool) {
    crate::dialog_frame::group_end(ui);
    ui.horizontal(|ui| {
        if !beside {
            let side = if crate::dialog_frame::finger_sized(ui) { 40.0 } else { 28.0 };
            let (r, resp) = ui.allocate_exact_size(egui::vec2(28.0, side), egui::Sense::click());
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tr("Back")));
            register(ui.ctx(), "button:syncBack", r);
            if resp.hovered() || resp.is_pointer_button_down_on() {
                ui.painter().rect_filled(r, t.radius(10.0), t.hover);
            }
            // (the chevron lines up with the page's rows; the rest of the square is room for a finger)
            let at = egui::pos2(r.left() + 9.0, r.center().y);
            crate::icons::paint(ui.painter(), egui::Rect::from_center_size(at, egui::Vec2::splat(18.0)), Icon::ChevronLeft, t.text);
            focus_ring(ui.painter(), t, &resp, r, 10.0);
            if resp.clicked() {
                first_page(app);
                ui.ctx().request_repaint();
            }
        }
        ui.add(egui::Label::new(RichText::new(title).font(t.semibold(16.5)).color(t.text)).truncate());
    });
}

/// Marks the part of the tab the keyboard is on, as Settings' tabs are marked.
fn focus_ring(p: &egui::Painter, t: &Tokens, resp: &egui::Response, r: egui::Rect, radius: f32) {
    if resp.has_focus() {
        p.rect_stroke(r.shrink(1.0), t.radius(radius), egui::Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
    }
}

/// What a tappable row of the tab says.
struct Entry<'a> {
    id: &'a str,
    title: &'a str,
    /// Under the title, each wrapped.
    lines: Vec<(String, egui::Color32)>,
    /// A device's dot ([`dot`]).
    dot: Option<(&'static str, egui::Color32)>,
    selected: bool,
    /// At the row's end: where a press leads.
    chevron: Icon,
}

/// A row that leads to a page, a chevron at its end. Returns the response, and where the title and the first line
/// were drawn.
fn entry_row(ui: &mut egui::Ui, t: &Tokens, e: Entry) -> (egui::Response, egui::Rect, egui::Rect) {
    const PAD: f32 = 6.0;
    let finger = crate::dialog_frame::finger_sized(ui);
    let w = ui.available_width().max(80.0);
    let dot_w = if e.dot.is_some() { 18.0 } else { 0.0 };
    let text_w = (w - 2.0 * PAD - dot_w - 22.0).max(20.0);
    let body = egui::TextStyle::Body.resolve(ui.style());
    let mut job = egui::text::LayoutJob::simple_singleline(e.title.to_string(), body, t.text);
    job.wrap = egui::text::TextWrapping::truncate_at_width(text_w);
    let title = ui.painter().layout_job(job);
    // (on the chosen row's fill the dim ink is too faint)
    let ink = |c: egui::Color32| if e.selected && c == t.text_dim { t.text_label } else { c };
    let lines: Vec<_> = e.lines.iter().map(|(text, c)| (ui.painter().layout(text.clone(), t.font(11.0), ink(*c), text_w), ink(*c))).collect();
    let text_h = title.size().y + lines.iter().map(|(g, _)| g.size().y + 1.0).sum::<f32>();
    let h = (text_h + 2.0 * PAD).max(if finger { 48.0 } else { 32.0 });
    let (r, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click());
    // (a screen reader gets the lines too: a paused device's dot says nothing to it)
    let said = std::iter::once(e.title).chain(e.lines.iter().map(|(text, _)| text.as_str())).collect::<Vec<_>>().join(", ");
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, e.selected, &said));
    register(ui.ctx(), e.id, r);
    let p = ui.painter();
    if e.selected || resp.is_pointer_button_down_on() {
        p.rect_filled(r, t.radius(8.0), t.pressed);
    } else if resp.hovered() {
        p.rect_filled(r, t.radius(8.0), t.hover);
    }
    focus_ring(p, t, &resp, r, 8.0);
    let x = r.left() + PAD + dot_w;
    let mut y = r.center().y - text_h / 2.0;
    let title_rect = egui::Rect::from_min_size(egui::pos2(x, y), title.size());
    if let Some((mark, color)) = e.dot {
        p.text(egui::pos2(r.left() + PAD + 5.0, title_rect.center().y), egui::Align2::CENTER_CENTER, mark, t.font(11.0), color);
    }
    p.galley(title_rect.min, title, t.text);
    y = title_rect.bottom() + 1.0;
    let mut first = title_rect;
    for (i, (galley, color)) in lines.into_iter().enumerate() {
        let rect = egui::Rect::from_min_size(egui::pos2(x, y), galley.size());
        if i == 0 {
            first = rect;
        }
        y = rect.bottom() + 1.0;
        p.galley(rect.min, galley, color);
    }
    let at = egui::pos2(r.right() - PAD - 7.0, r.center().y);
    crate::icons::paint(p, egui::Rect::from_center_size(at, egui::Vec2::splat(14.0)), e.chevron, t.text_dim);
    (resp, title_rect, first)
}

fn tone_color(t: &Tokens, tone: Tone) -> egui::Color32 {
    match tone {
        Tone::Error => t.reject,
        Tone::Caution => t.caution,
        Tone::Quiet | Tone::Paused => t.text_dim,
    }
}

/// A device's dot: orange while its exchange is paused, else filled when it is online and a ring when not.
fn dot(t: &Tokens, online: bool, tone: Tone) -> (&'static str, egui::Color32) {
    match (tone, online) {
        (Tone::Paused, _) => ("●", t.caution),
        (_, true) => ("●", t.accent),
        (_, false) => ("○", t.text_dim),
    }
}

const SHARE_WORDS: [(Grant, &str, &str); 4] = [
    (Grant::None, "None", "Not shared with the other devices."),
    (Grant::Preview, msgid("Previews only"), "Others get previews to develop; only this device adds photos."),
    (Grant::Serve, "Originals", "Others may also fetch the originals; only this device adds photos."),
    (Grant::Sync, msgid("Originals, and others can add photos"), "Every device keeps the originals and can add photos."),
];

fn grant_words(g: Grant) -> &'static str {
    SHARE_WORDS.iter().find(|x| x.0 == g).map_or("None", |x| x.1)
}

/// The level the values all have, if they have one and it shares something.
fn one_level(mut grants: impl Iterator<Item = Grant>) -> Option<Grant> {
    let first = grants.next().filter(|g| *g != Grant::None)?;
    grants.all(|g| g == first).then_some(first)
}

/// "Everything · Originals", "Camera Roll - Phone · Previews only", "2 collections · Mixed", "Nothing yet".
fn sharing_summary(view: &View) -> String {
    if view.group.is_none() {
        return tr("This catalog isn't syncing.").to_string();
    }
    let shared: Vec<&Row> = view.own().filter(|r| r.grant != Grant::None).collect();
    let Some(first) = shared.first() else { return tr("Nothing yet").to_string() };
    let level = one_level(shared.iter().map(|r| r.grant)).map_or_else(|| tr("Mixed"), |g| tr(grant_words(g)));
    let what = if one_level(view.own().map(|r| r.grant)).is_some() {
        tr("Everything").to_string()
    } else if shared.len() == 1 {
        first.name.clone()
    } else {
        tr_format!("{n} collections", n = shared.len())
    };
    format!("{what} · {level}")
}

fn open(app: &mut LccApp, ui: &egui::Ui, page: Page) {
    app.peer_sync.nav.page = page;
    app.peer_sync.nav.some = None;
    app.peer_sync.confirm_remove = None;
    ui.ctx().request_repaint();
}

/// This device, the others, syncing the open catalog, and storage.
fn main_page(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, view: &View, beside: bool, reading: bool) {
    let st = view.st.clone();
    let cat = view.cat.as_ref();
    let chosen = app.peer_sync.nav.page.clone();
    let selected = |p: &Page| beside && !reading && (chosen == *p || (chosen == Page::Main && *p == Page::Sharing));

    if let Some(cat) = cat {
        let unkeyed = cat.field("unkeyed").as_u64().unwrap_or(0);
        if unkeyed > 0 {
            let r = crate::dialog_frame::note(
                ui,
                RichText::new(tr_format!("{n} photos can't sync yet (their files haven't been read).", n = unkeyed)).size(11.0).color(t.caution),
            );
            register(ui.ctx(), "text:syncUnkeyed", r.rect);
        }
        let photos = cat.field("photos").as_u64().unwrap_or(0);
        for o in &arr(&st, "offers") {
            offer_box(app, ui, t, o, photos);
        }
        if view.group.is_none() {
            // (set up, perhaps, but the record that says so can't be read just now)
            match cat.get("error").and_then(Value::as_str) {
                Some(why) => super::settings::hint(ui, t, why),
                None => start_box(app, ui, t, &st, photos),
            }
        }
    }

    let name = s(&st, "name");
    let title = if name.is_empty() { tr("This Device").to_string() } else { tr_format!("This device · {name}", name = name) };
    super::settings::heading_help(ui, t, &title, "sync");
    let summary = vec![(sharing_summary(view), t.text_dim)];
    let entry = Entry {
        id: "button:syncSharing",
        title: tr("Sharing from this device"),
        lines: summary,
        dot: None,
        selected: selected(&Page::Sharing),
        chevron: Icon::ChevronRight,
    };
    if entry_row(ui, t, entry).0.clicked() {
        open(app, ui, Page::Sharing);
    }
    if flag(&st, "nameCollides") && !beside {
        name_collides(ui, t);
    }
    if flag(&st, "pairingsLost") {
        crate::dialog_frame::note(
            ui,
            RichText::new(tr("The saved pairings couldn't be read and were set aside: pair the devices again.")).size(11.0).color(t.caution),
        );
    }

    super::settings::heading(ui, t, msgid("Other devices"));
    if view.others.is_empty() {
        super::settings::hint(ui, t, "No paired devices yet.");
    }
    let now = unix_now();
    for o in &view.others {
        let (line, tone) = device_status(&st, &o.id, now);
        let page = Page::Device(o.id.clone());
        let id = format!("button:syncDevice-{}", o.id);
        let entry = Entry {
            id: &id,
            title: &o.name,
            lines: vec![(line, tone_color(t, tone))],
            dot: Some(dot(t, o.online, tone)),
            selected: selected(&page),
            chevron: Icon::ChevronRight,
        };
        let (resp, name_rect, line_rect) = entry_row(ui, t, entry);
        if o.paired.is_some() {
            register(ui.ctx(), format!("text:syncPaired-{}", o.id), name_rect);
        }
        if o.member {
            register(ui.ctx(), format!("text:syncMember-{}", o.id), name_rect);
        }
        register(ui.ctx(), format!("text:syncStatus-{}", o.id), line_rect);
        if tone == Tone::Error {
            register(ui.ctx(), format!("error:sync-link-{}", o.id), line_rect);
        }
        if resp.clicked() {
            open(app, ui, page);
        }
    }
    if view
        .group
        .as_ref()
        .and_then(|g| g.get("invited"))
        .and_then(Value::as_array)
        // (one that is in the sync has answered, whatever was kept of the invitation)
        .is_some_and(|i| i.iter().any(|id| !view.others.iter().any(|o| o.member && Some(o.id.as_str()) == id.as_str())))
    {
        super::settings::hint(ui, t, "Waiting for the invited devices to answer.");
    }
    // (the button stands between the devices and what concerns syncing with them)
    crate::dialog_frame::group_end(ui);
    ui.add_space(4.0);
    let w = ui.available_width();
    if crate::widgets::text_button_wide(ui, "syncPairDevice", "Pair a device", selected(&Page::Pairing), w).clicked() {
        open(app, ui, Page::Pairing);
    }
    card(ui);
    match (&view.cat, &view.group) {
        (None, _) => super::settings::hint(ui, t, "Open a catalog saved on this computer to sync it."),
        (Some(_), Some(g)) => group_box(app, ui, t, &st, g),
        _ => {}
    }
    immich_group(app, ui, t, view);

    super::settings::heading(ui, t, msgid("Storage & downloads"));
    previews(app, ui, t);
}

fn name_collides(ui: &mut egui::Ui, t: &Tokens) {
    crate::dialog_frame::note(ui, RichText::new(tr("Another device nearby has this name too: give this one another.")).size(11.0).color(t.caution));
}

/// Finding and pairing: the only page that looks busy while nothing is found.
fn pairing_page(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, view: &View, now: f64, beside: bool) {
    let st = view.st.clone();
    page_title(app, ui, t, tr("Pair a device"), beside);
    card(ui);
    let pairing = st.get("pairing").filter(|p| !p.is_null()).cloned();
    match &pairing {
        Some(p) => {
            if pairing_box(app, ui, t, p) {
                app.peer_sync.nav.page = Page::Main;
            }
        }
        None => found_list(app, ui, t, &st, now),
    }
    error_line(app, ui, t, "pair");
    let stage = pairing.as_ref().map_or("", |p| s(p, "stage"));
    if !matches!(stage, "connecting" | "confirm" | "waiting") {
        pair_address_box(app, ui, t);
    }
    // (the other device's side of pairing by address: what to type there)
    addresses_row(ui, t, &st);
}

/// What this device lets the others have, and how they reach it.
fn sharing_page(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, view: &View, beside: bool, reading: bool) {
    let st = view.st.clone();
    page_title(app, ui, t, tr("Sharing from this device"), beside);
    if view.group.is_some() {
        card(ui);
        share_everything(app, ui, t, view, reading);
    } else {
        super::settings::hint(ui, t, "This catalog isn't syncing.");
    }
    super::settings::heading(ui, t, "This Device");
    this_device(app, ui, t, &st);
}

/// The tick that shares all this device has at one level, or else a choice per collection.
fn share_everything(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, view: &View, reading: bool) {
    let level = one_level(view.own().map(|r| r.grant));
    let ticked = level.is_some() && !app.peer_sync.nav.choosing;
    let mut on = ticked;
    let toggled = super::settings::check(ui, "syncShareAll", &mut on, "Share everything on this device");
    super::settings::hint(ui, t, "All its collections, and photos not in one. A new collection still asks.");
    if !ticked && level.is_none() && view.own().any(|r| r.grant == Grant::Sync) {
        super::settings::hint(ui, t, "Ticking this stops others adding photos to the collections that now let them.");
    }
    // the level to set all of them to, on a click only
    let mut set = None;
    if toggled {
        app.peer_sync.nav.choosing = !on;
        if on && level.is_none() {
            set = Some(Grant::Serve);
        }
    }
    if ticked || reading {
        ui.add_space(4.0);
        for (g, label, why) in SHARE_WORDS.iter().skip(1) {
            let r = ui.radio(level == Some(*g), tr(label));
            register(ui.ctx(), format!("radio:syncShare-{}", g.id()), r.rect);
            if r.clicked() && level != Some(*g) {
                set = Some(*g);
            }
            ui.label(RichText::new(tr(why)).size(11.0).color(t.text_dim));
        }
    }
    super::settings::hint(ui, t, "Shared with every synced device.");
    if let Some(to) = set {
        apply(app, share_changes(view.own(), to));
    }
    if !ticked || reading {
        super::settings::heading(ui, t, "Collections");
        let mut picked = Vec::new();
        for r in view.own() {
            picked.extend(collection_row(ui, t, r, None));
            error_line(app, ui, t, &format!("col:{}", r.key));
        }
        if !picked.is_empty() {
            app.peer_sync.nav.choosing = true;
        }
        apply(app, picked);
    } else {
        // (a level that couldn't be set is still said)
        for r in view.own() {
            error_line(app, ui, t, &format!("col:{}", r.key));
        }
    }
}

/// A command to run for one collection, and the level it takes.
type Change = (Row, Value, &'static str);

/// What shares every one of `own` at `to`: nothing for one already there.
fn share_changes<'a>(own: impl Iterator<Item = &'a Row>, to: Grant) -> Vec<Change> {
    own.filter(|r| r.grant != to).map(|r| (r.clone(), json!(to.id()), "sync.allow")).collect()
}

/// The level offered first for a new collection: the one all this device's shared collections have, else previews.
fn offered_level(rows: &[Row]) -> Grant {
    one_level(rows.iter().filter(|r| r.mine && !r.immich && r.grant != Grant::None).map(|r| r.grant)).unwrap_or(Grant::Preview)
}

/// Runs one command per collection; a failed one shows its error in its row, the others still run.
fn apply(app: &mut LccApp, changes: Vec<Change>) {
    for (r, v, cmd) in changes {
        let mut params = r.target.clone();
        if let Some(o) = params.as_object_mut() {
            if v.is_null() {
                o.insert("same".into(), json!(true));
            } else {
                o.insert(if cmd == "sync.allow" { "allow".into() } else { "take".into() }, v);
            }
        }
        run(app, &format!("col:{}", r.key), cmd, params);
    }
}

/// How much everything of a device is kept at: what most of its collections have, one capped at what its owner
/// allows counting as having more; the lower of two levels as common.
fn everything_level(rows: &[&Row]) -> Take {
    let shared = || rows.iter().filter(|r| r.most > Take::None);
    let mut levels: Vec<Take> = shared().map(|r| r.take).collect();
    levels.sort();
    levels.dedup();
    let mut best = (0, Take::None);
    for level in levels {
        let n = shared().filter(|r| same(r, level)).count();
        if n > best.0 {
            best = (n, level);
        }
    }
    best.1
}

/// Another device: its status, its address, what it shares with this one and what to keep of it.
fn device_page(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, view: &View, o: &Other, beside: bool, reading: bool) {
    let st = view.st.clone();
    let id = o.id.as_str();
    page_title(app, ui, t, &o.name, beside);
    card(ui);
    let (line, tone) = device_status(&st, id, unix_now());
    ui.horizontal_top(|ui| {
        let (mark, color) = dot(t, o.online, tone);
        ui.label(RichText::new(mark).color(color));
        let r = ui.add(egui::Label::new(RichText::new(line).color(tone_color(t, tone))).wrap());
        register(ui.ctx(), format!("text:syncPageStatus-{id}"), r.rect);
        if tone == Tone::Error && !beside {
            register(ui.ctx(), format!("error:sync-link-{id}"), r.rect);
        }
    });
    let link = st.field("links").field(id);
    // (after a cut-off a person looks for it here, next to what says so)
    if view.group.is_some() && o.member && flag(link, "interrupted") && text_button(ui, &format!("syncNow-{id}"), "Sync Now", true).clicked() {
        run(app, &format!("dev:{id}"), "sync.now", json!({}));
    }
    let (sent, got, files) = (number(link, "sent"), number(link, "received"), number(link, "files"));
    if sent.saturating_add(got).saturating_add(files) > 0 {
        let line = tr_format!("{sent} sent, {got} received, {files} files", sent = sent, got = got, files = files);
        ui.label(RichText::new(line).size(11.0).color(t.text_dim));
    }
    if let Some(d) = &o.paired {
        address_row(app, ui, t, id, s(d, "address"));
        super::settings::hint(
            ui,
            t,
            "Address: only for a device {app} doesn't find by itself, such as one reached over a VPN like Tailscale. Pairing by address fills it in; change it here if that device's address changes.",
        );
    }

    let theirs: Vec<&Row> = view.rows.iter().filter(|r| !r.mine && !r.immich && r.owner_id == id).collect();
    if view.group.is_some() {
        super::settings::heading(ui, t, msgid("Shares with you"));
        let shared: Vec<&&Row> = theirs.iter().filter(|r| r.most > Take::None).collect();
        // (only a shared catalog lists what isn't shared, so only there is "Everything" known)
        let whole = view.group.as_ref().is_some_and(|g| s(g, "mode") == "catalogue") && shared.len() == theirs.len();
        let what = match shared.as_slice() {
            [] => tr("Nothing yet").to_string(),
            _ if whole => tr("Everything").to_string(),
            [one] => one.name.clone(),
            many => tr_format!("{n} collections", n = many.len()),
        };
        let level = shared.iter().map(|r| r.grant).max_by_key(|g| SHARE_WORDS.iter().position(|w| w.0 == *g));
        let text = match level {
            Some(g) => format!("{what} · {}", tr(grant_words(g))),
            None => what,
        };
        let r = ui.add(egui::Label::new(RichText::new(text).color(t.text)).wrap());
        register(ui.ctx(), format!("text:syncShares-{id}"), r.rect);

        if !theirs.is_empty() {
            super::settings::heading(ui, t, msgid("Keep on this device"));
            if o.member {
                let mut all = above(view, id, &theirs);
                // (one collection is all of it: with no level stored, the drop-down says what that one has)
                if !all.stored
                    && let [one] = theirs.as_slice()
                {
                    all.level = one.take;
                }
                keep_everything(app, ui, t, o, &theirs, all.level);
                if !all.stored {
                    super::settings::hint(ui, t, "New collections aren't kept here until you choose a level.");
                }
                some_collections(app, ui, t, id, &theirs, all, reading);
            } else {
                // (it left the sync: nothing new comes, so each is set by itself)
                let mut picked = Vec::new();
                for r in &theirs {
                    picked.extend(collection_row(ui, t, r, None));
                    error_line(app, ui, t, &format!("col:{}", r.key));
                }
                apply(app, picked);
            }
        }
    }

    crate::dialog_frame::group_end(ui);
    // (off screen nothing is asked: the question's words are read for the search)
    if o.paired.is_some() {
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            if reading || app.peer_sync.confirm_remove.as_deref() == Some(id) {
                ui.label(RichText::new(tr("Remove this device? It also stops syncing this catalog with it.")).size(11.0).color(t.text));
            }
            if app.peer_sync.confirm_remove.as_deref() == Some(id) {
                if text_button(ui, &format!("syncUnpairYes-{id}"), "Remove", true).clicked() {
                    app.peer_sync.confirm_remove = None;
                    run(app, &format!("dev:{id}"), "sync.unpair", json!({"device": id}));
                }
                if text_button(ui, &format!("syncUnpairNo-{id}"), "Cancel", false).clicked() {
                    app.peer_sync.confirm_remove = None;
                }
            } else if text_button(ui, &format!("syncUnpair-{id}"), "Remove…", false).clicked() {
                app.peer_sync.confirm_remove = Some(id.to_string());
            }
        });
    }
    error_line(app, ui, t, &format!("dev:{id}"));
}

/// What is kept of this collection when it is set the same as everything at `level`.
fn same(r: &Row, level: Take) -> bool {
    r.take == level.min(r.most)
}

/// What a device's collections are measured against: the level for everything from it.
#[derive(Clone, Copy)]
struct Above {
    level: Take,
    /// The person picked it (`everythingChosen`): collections not set one by one follow it.
    stored: bool,
}

fn above(view: &View, id: &str, theirs: &[&Row]) -> Above {
    let cat = view.cat.as_ref();
    let stored = cat.is_some_and(|c| arr(c, "everythingChosen").iter().any(|d| d.as_str() == Some(id)));
    let chosen = cat.filter(|_| stored).and_then(|c| parse(c.field("everything").field(id)));
    Above { level: chosen.unwrap_or_else(|| everything_level(theirs)), stored }
}

/// Whether this collection is kept "Same as above". Before a level is stored, one that happens to be.
fn follows(r: &Row, above: Above) -> bool {
    !r.by_hand && (above.stored || same(r, above.level))
}

/// Whether a device's page has "Change for some collections": there is more than one, or the only one isn't kept
/// as everything is.
fn folds(theirs: &[&Row], all: Above) -> bool {
    theirs.len() > 1 || theirs.iter().any(|r| !follows(r, all))
}

fn take_words(level: Take) -> &'static str {
    TAKES.iter().find(|x| x.0 == level).map_or("None", |x| x.1)
}

/// "Everything from a device": sets how much is kept of its collections, and of those it shares later, on a click
/// only. The engine leaves those set differently as they are.
fn keep_everything(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, o: &Other, theirs: &[&Row], level: Take) {
    let id = o.id.as_str();
    // (the level in force stays listed, also when it is more than is allowed just now)
    let most = theirs.iter().map(|r| r.most).max().unwrap_or(Take::None).max(level);
    let mut chosen = None;
    let side_by_side = ui.available_width() >= PICK_W + 110.0;
    let text_w = if side_by_side { ui.available_width() - PICK_W - ui.spacing().item_spacing.x } else { ui.available_width() };
    let mut body = |ui: &mut egui::Ui| {
        ui.vertical(|ui| {
            ui.set_width(text_w);
            // (in line with the folding row's words below)
            ui.horizontal(|ui| {
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(tr_format!("Everything from {name}", name = o.name)).color(t.text)).wrap());
            });
        });
        let current = tr(take_words(level));
        let resp = egui::ComboBox::from_id_salt(format!("syncEverything-{id}")).selected_text(current).width(PICK_W).show_ui(ui, |ui| {
            for (k, label, why) in TAKES.iter().filter(|x| x.0 <= most) {
                let r = ui.pick_label(level == *k, tr(label));
                register(ui.ctx(), format!("option:syncEverything-{}", k.id()), r.rect);
                if r.clicked() {
                    chosen = Some(*k);
                }
                ui.label(RichText::new(tr(why)).size(10.5).color(t.text_dim));
            }
        });
        register(ui.ctx(), format!("combo:syncEverything-{id}"), resp.response.rect);
    };
    if side_by_side {
        ui.horizontal(|ui| body(ui));
    } else {
        ui.vertical(|ui| body(ui));
    }
    if let Some(to) = chosen {
        run(app, &format!("dev:{id}"), "sync.take", json!({"from": id, "take": to.id()}));
        // (with one collection the drop-down is that collection's too, also when it was set by itself)
        if let [one] = theirs {
            apply(app, vec![((*one).clone(), Value::Null, "sync.take")]);
        }
    }
}

/// "Change for some collections", folded until asked for: each of a device's collections, kept as everything
/// is or otherwise. A device with one collection kept as everything is has no such row.
fn some_collections(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, id: &str, theirs: &[&Row], all: Above, reading: bool) {
    let folds = folds(theirs, all);
    // (off screen it is open, so a search of Settings finds what is in it)
    let open = folds && (app.peer_sync.nav.some.as_deref() == Some(id) || (reading && !app.peer_sync.nav.read_closed));
    if folds {
        let different = theirs.iter().filter(|r| !follows(r, all)).count();
        let line = if different == 0 {
            tr_format!("Optional. All use {level} now.", level = tr(take_words(all.level)))
        } else {
            tr_format!("Set differently: {n}", n = different)
        };
        let button = format!("button:syncSome-{id}");
        let entry = Entry {
            id: &button,
            title: tr("Change for some collections"),
            lines: vec![(line, t.text_dim)],
            dot: None,
            selected: false,
            chevron: if open { Icon::ChevronDown } else { Icon::ChevronRight },
        };
        if entry_row(ui, t, entry).0.clicked() {
            app.peer_sync.nav.some = (!open).then(|| id.to_string());
            ui.ctx().request_repaint();
        }
    }
    if open {
        let picked = fold_rows(app, ui, t, theirs, all);
        apply(app, picked);
    } else {
        // (a command that failed is still said)
        for r in theirs {
            error_line(app, ui, t, &format!("col:{}", r.key));
        }
    }
}

/// The collections under "Change for some collections".
fn fold_rows(app: &LccApp, ui: &mut egui::Ui, t: &Tokens, theirs: &[&Row], all: Above) -> Vec<Change> {
    let mut picked = Vec::new();
    for r in theirs {
        ui.horizontal_top(|ui| {
            ui.add_space(12.0);
            ui.vertical(|ui| {
                picked.extend(collection_row(ui, t, r, Some(all)));
                error_line(app, ui, t, &format!("col:{}", r.key));
            });
        });
    }
    picked
}

/// Previews from other devices: how long a photo that holds only its thumbnail is on screen before its full
/// preview is downloaded, and how much the previews downloaded that way may take here (Automatic: a share
/// of this device's storage), with what they take now.
fn previews(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    super::settings::row(ui, t, "Download full preview after", |ui| {
        let opts: Vec<(u32, String)> =
            crate::state::SYNC_PREVIEW_AFTER.iter().map(|s| (*s, if *s == 0 { tr("Immediately").to_string() } else { format!("{s} s") })).collect();
        let opts: Vec<(u32, &str)> = opts.iter().map(|(v, l)| (*v, l.as_str())).collect();
        super::settings::choices(ui, "settingsSyncPreviewAfter", &opts, &mut app.ui.settings.sync_preview_after_s);
    });
    super::settings::hint(
        ui,
        t,
        "A photo that holds only its thumbnail downloads its full preview once it has been on screen this long, or at once when you zoom in. Photos you swipe past are not downloaded.",
    );
    // (read off screen for the Settings search: nothing is counted then)
    let kept = if app.example_machine.is_some() {
        Some(crate::example_machine::PREVIEWS_KEPT)
    } else if crate::settings_search::off_screen(ui.ctx()) {
        None
    } else {
        app.session.sync_previews_kept()
    };
    super::settings::row(ui, t, "Previews kept on this device", |ui| {
        let size = |b: u64| super::settings::memory_size(b >> 20);
        let auto = match kept {
            Some((_, _, auto)) => format!("{} ({})", tr("Automatic"), size(auto)),
            None => tr("Automatic").to_string(),
        };
        let opts: Vec<(u32, String)> = crate::state::SYNC_PREVIEW_KEEP
            .iter()
            .map(|mb| (*mb, if *mb == 0 { auto.clone() } else { super::settings::memory_size(u64::from(*mb)) }))
            .collect();
        let opts: Vec<(u32, &str)> = opts.iter().map(|(v, l)| (*v, l.as_str())).collect();
        if super::settings::choices(ui, "settingsSyncPreviewKeep", &opts, &mut app.ui.settings.sync_preview_keep_mb) {
            app.session.set_sync_preview_keep_mb(app.ui.settings.sync_preview_keep_mb);
        }
    });
    if let Some((used, budget, _)) = kept {
        super::settings::row(ui, t, "In use", |ui| {
            let r = ui.label(
                RichText::new(format!("{} / {}", super::settings::memory_size(used >> 20), super::settings::memory_size(budget >> 20))).color(t.text),
            );
            register(ui.ctx(), "text:syncPreviewsInUse", r.rect);
        });
    }
    super::settings::hint(
        ui,
        t,
        "Previews downloaded for photos you opened are kept up to this size; the least recently viewed go first. Previews a collection takes are always kept.",
    );
}

fn this_device(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, st: &Value) {
    let mut rename = false;
    super::settings::row(ui, t, "Name", |ui| {
        let r = crate::text_field::TextField::singleline("field:syncDeviceName", &mut app.peer_sync.name)
            .width(super::settings::combo_w(ui, 240.0))
            .show(ui);
        rename = r.committed();
    });
    super::settings::hint(ui, t, "Other devices see this name. Every device needs its own.");
    if rename && app.peer_sync.name.trim() != s(st, "name") {
        let name = app.peer_sync.name.clone();
        if let Some(v) = run(app, "name", "sync.rename", json!({"name": name})) {
            app.peer_sync.name = s(&v, "name").to_string();
        }
    }
    error_line(app, ui, t, "name");
    if flag(st, "nameCollides") {
        name_collides(ui, t);
    }
    camera_roll_row(app, ui, t, st);
    addresses_row(ui, t, st);
}

/// What is wrong with a typed address or port, in the user's language.
fn problem_text(p: lcc_engine::device_sync::AddressProblem) -> String {
    use lcc_engine::device_sync::AddressProblem as P;
    match p {
        P::Shape => tr("The address must look like host:port."),
        P::Host => tr("The host must be a name or an IP address."),
        P::Port => tr("The port must be a number from 1 to 65535."),
    }
    .to_string()
}

/// "Address for other devices:" and one line per address of this machine (`ip:port`), each with a Copy button:
/// what to type on another device that can't find this one by itself, to pair with it or into its Address field.
fn addresses_row(ui: &mut egui::Ui, t: &Tokens, st: &Value) {
    let addresses: Vec<String> = arr(st, "addresses").iter().filter_map(|a| a.as_str().map(str::to_string)).collect();
    if addresses.is_empty() {
        return;
    }
    ui.label(RichText::new(tr("Address for other devices:")).color(t.text_label));
    for a in addresses {
        crate::dialog_frame::control_row(ui, |ui| {
            ui.label(RichText::new(&a).monospace().color(t.text));
            if text_button(ui, &format!("syncCopyAddress-{a}"), "Copy", false).clicked() {
                ui.ctx().copy_text(a.clone());
            }
        });
    }
    super::settings::hint(ui, t, "To pair another device that doesn't list this one, type one of these there, under Pair a device.");
}

/// "Device not listed? Enter its address:", a field and Pair: for a device this one doesn't find, on another network
/// (a VPN such as Tailscale). The text stays until a pairing with it succeeded.
fn pair_address_box(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    const KEY: &str = "pairAddress";
    let label = tr("Device not listed? Enter its address:");
    crate::dialog_frame::note(ui, RichText::new(label).color(t.text_label));
    let text = &mut app.peer_sync.pair_address;
    let mut go = false;
    crate::dialog_frame::control_row(ui, |ui| {
        // (room for the button beside it, also on a phone)
        let w = (ui.available_width() - 110.0).clamp(120.0, 260.0);
        let r = crate::text_field::TextField::singleline("field:syncPairAddress", text).label(label).hint(tr("host:port")).width(w).show(ui);
        go = r.ending == Some(crate::text_field::Ending::Return);
        let typed = !text.trim().is_empty();
        go |= ui.add_enabled_ui(typed, |ui| text_button(ui, "syncPairAddress", "Pair", false)).inner.clicked();
    });
    if go {
        let typed = app.peer_sync.pair_address.clone();
        match lcc_engine::device_sync::parse_address(&typed) {
            Ok(Some(address)) => app.peer_sync.pair_address_sent = run(app, KEY, "sync.pairAddress", json!({"address": address})).is_some(),
            Ok(None) => {
                app.peer_sync.errors.remove(KEY);
            }
            Err(p) => {
                app.peer_sync.errors.insert(KEY.to_string(), problem_text(p));
            }
        }
    }
    error_line(app, ui, t, KEY);
}

/// A paired device's "Address" field: where to reach it when it isn't found on the network (another network,
/// a VPN such as Tailscale). Saved at once when valid, else a short error and nothing saved.
fn address_row(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, id: &str, saved: &str) {
    let key = format!("address:{id}");
    let text = app.peer_sync.address_text(id, saved);
    let mut committed = false;
    crate::dialog_frame::in_control_column(ui, |ui| {
        super::settings::row(ui, t, "Address", |ui| {
            let hint = tr("host:port, for a device on another network");
            let r = crate::text_field::TextField::singleline(&format!("field:syncAddress-{id}"), text).hint(hint).width(260.0).show(ui);
            committed = r.committed();
        });
    });
    if committed && text.trim() != saved {
        match lcc_engine::device_sync::parse_address(text) {
            Ok(address) => {
                let typed = address.unwrap_or_default();
                if run(app, &key, "sync.setAddress", json!({"device": id, "address": typed})).is_some() {
                    app.peer_sync.addresses.insert(id.to_string(), (typed.clone(), typed));
                }
            }
            Err(p) => {
                app.peer_sync.errors.insert(key.clone(), problem_text(p));
            }
        }
    } else if committed {
        app.peer_sync.errors.remove(&key);
    }
    error_line(app, ui, t, &key);
}

fn camera_roll_row(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, st: &Value) {
    let cat = &st["catalogue"];
    if cat["group"].is_null() {
        return;
    }
    let mut on = !cat["cameraRoll"].is_null();
    let c = ui.checkbox(&mut on, tr("Sync this device's camera roll"));
    register(ui.ctx(), "check:syncCameraRoll", c.rect);
    if c.changed() {
        if !on {
            run(app, "roll", "sync.cameraRoll", json!({"on": false}));
        } else if app.services.camera_roll.is_some() {
            crate::camera_roll::set_watch(app, true);
            run(app, "roll", "sync.cameraRoll", json!({"on": true}));
        } else {
            choose_camera_roll_folder(app, ui.ctx());
        }
        if let Ok(v) = app.session.execute("sync.status", &json!({})) {
            app.peer_sync.status = Arc::new(v);
        }
    }
    let folder = cat["cameraRoll"].as_str().unwrap_or_default();
    let line = if folder.is_empty() {
        tr("Photos in the camera roll go into the collection “Camera Roll - this device's name”.").to_string()
    } else {
        tr_format!("Photos in {folder} go into the collection “Camera Roll - this device's name”.", folder = folder)
    };
    super::settings::hint(ui, t, &line);
    error_line(app, ui, t, "roll");
}

fn found_list(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, st: &Value, now: f64) {
    crate::dialog_frame::in_control_column(ui, |ui| {
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new().size(12.0));
            ui.add(egui::Label::new(RichText::new(tr("Looking for devices on this network…")).color(t.text_label)).wrap());
        });
    });
    super::settings::hint(ui, t, "Open the Sync tab of Settings on the other device too.");
    let found = arr(st, "found");
    let since = app.peer_sync.finding.unwrap_or(now);
    if found.is_empty() && now - since > HINT_AFTER {
        // a paired device with an address is tried every minute, VPN or not
        let with_address = arr(st, "paired").iter().any(|d| !s(d, "address").is_empty());
        let text = if with_address {
            tr(
                "Nothing found yet. Check that both devices are on the same network (not a guest Wi-Fi) and that a firewall lets the app through (UDP port 5353 for finding devices). Devices with an address are tried every minute.",
            )
        } else {
            tr(
                "Nothing found yet. Check that both devices are on the same network (not a guest Wi-Fi), that a firewall lets the app through (UDP port 5353 for finding devices), and that no VPN is on.",
            )
        };
        let text = format!("{text} {}", tr("A device on another network, such as over a VPN, is never listed: enter its address below."));
        let r = crate::dialog_frame::note(ui, RichText::new(text).size(11.0).color(t.text_dim));
        register(ui.ctx(), "text:syncNothingFound", r.rect);
    }
    for d in &found {
        let id = s(d, "deviceId").to_string();
        let compatible = d.get("compatible").and_then(Value::as_bool).unwrap_or(true);
        crate::dialog_frame::control_row(ui, |ui| {
            ui.label(RichText::new(s(d, "name")).color(t.text));
            let label = if flag(d, "paired") { lcc_brand::msgid("Pair Again") } else { "Pair" };
            let b = ui.add_enabled_ui(compatible, |ui| text_button(ui, &format!("syncPair-{id}"), label, false)).inner;
            if b.clicked() {
                run(app, "pair", "sync.pair", json!({"device": id}));
            }
            if !compatible {
                ui.label(RichText::new(tr("Needs the same version of the app on both devices")).size(11.0).color(t.caution));
            } else if flag(d, "paired") {
                ui.label(RichText::new(tr("It no longer has this device paired")).size(11.0).color(t.text_dim));
            }
        });
    }
}

/// Why a pairing failed: what to do about it where that is known, in the user's language, else the engine's message.
pub(crate) fn failure_text(pairing: &Value) -> &str {
    match s(pairing, "problem") {
        "unreachable" => tr(
            "No answer at that address. Check the address, that both devices are on the same network or VPN, and that {app} is open there on the Sync tab of Settings.",
        ),
        "notLooking" => tr("The other device answered, but it isn't looking for devices. Open the Sync tab of Settings there, then pair again."),
        "itself" => tr("That is this device's own address. Enter one the other device shows under Address for other devices."),
        _ => s(pairing, "message"),
    }
}

/// The pairing in progress or just ended; true once its "OK" was clicked.
fn pairing_box(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, p: &Value) -> bool {
    let mut done = false;
    let stage = s(p, "stage");
    crate::dialog_frame::control_row(ui, |ui| {
        let what = if flag(p, "incoming") { tr("Pairing asked by") } else { tr("Pairing with") };
        ui.label(RichText::new(what).color(t.text_label));
        ui.label(RichText::new(s(p, "name")).color(t.text));
    });
    crate::dialog_frame::in_control_column(ui, |ui| match stage {
        "connecting" | "confirm" | "waiting" => {
            if stage == "connecting" {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(12.0));
                    ui.label(tr("Connecting…"));
                });
            } else {
                ui.label(tr("Check that both screens show this code:"));
                let code = s(p, "code");
                let shown = match (code.get(..3), code.get(3..)) {
                    (Some(a), Some(b)) if code.len() == 6 => format!("{a} {b}"),
                    _ => code.to_string(),
                };
                let r = ui.label(RichText::new(shown).font(t.semibold(28.0)).color(t.text));
                register(ui.ctx(), "syncCode", r.rect);
            }
            ui.horizontal(|ui| {
                if stage == "confirm" && text_button(ui, "syncCodesMatch", "Codes Match", true).clicked() {
                    run(app, "pair", "sync.confirm", json!({"accept": true}));
                }
                if stage == "waiting" {
                    ui.add(egui::Spinner::new().size(12.0));
                    ui.label(tr("Waiting for the other device…"));
                }
                if text_button(ui, "syncCancelPairing", "Cancel", false).clicked() {
                    run(app, "pair", "sync.cancelPairing", json!({}));
                }
            });
        }
        "paired" | "failed" => {
            if stage == "paired" {
                ui.label(RichText::new(tr("Paired.")).color(t.accent));
            } else {
                ui.label(RichText::new(tr("Pairing failed.")).color(t.reject));
                let why = failure_text(p);
                if !why.is_empty() {
                    let r = ui.label(RichText::new(why).size(11.0).color(t.text_dim));
                    register(ui.ctx(), "text:syncPairingFailed", r.rect);
                }
            }
            if text_button(ui, "syncPairingDone", "OK", false).clicked() {
                done = run(app, "pair", "sync.clearPairing", json!({})).is_some() && stage == "paired";
            }
        }
        _ => {}
    });
    done
}

fn mode_words(mode: &str) -> &'static str {
    if mode == "catalogue" { tr("the whole catalog") } else { tr("collections only") }
}

fn needs_empty(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, key: &str) {
    crate::dialog_frame::note(
        ui,
        RichText::new(tr("The catalog is shared from the other device, so this device starts from a new, empty catalog. This one has photos."))
            .size(11.0)
            .color(t.caution),
    );
    crate::dialog_frame::control_row(ui, |ui| {
        if text_button(ui, &format!("syncNewCatalog-{key}"), "New Catalog…", false).clicked()
            && let Err(e) = app.run("catalog.new", json!({}))
        {
            app.peer_sync.errors.insert(key.to_string(), e.to_string());
        }
    });
}

fn offer_box(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, o: &Value, photos: u64) {
    let id = s(o, "deviceId").to_string();
    let key = format!("offer:{id}");
    crate::dialog_frame::note(
        ui,
        RichText::new(tr_format!(
            "{name} asks this catalog to sync with its catalog “{catalog}”: {what}.",
            name = s(o, "name"),
            catalog = s(o, "catalogue"),
            what = mode_words(s(o, "mode"))
        ))
        .color(t.text),
    );
    let blocked = flag(o, "needsEmptyCatalogue") && photos > 0;
    if blocked {
        needs_empty(app, ui, t, &key);
    }
    crate::dialog_frame::control_row(ui, |ui| {
        let join = ui.add_enabled_ui(!blocked, |ui| text_button(ui, &format!("syncOfferJoin-{id}"), "Join", true)).inner;
        if join.clicked() {
            run(app, &key, "sync.answer", json!({"device": id, "accept": true}));
        }
        if text_button(ui, &format!("syncOfferDecline-{id}"), "Decline", false).clicked() {
            run(app, &key, "sync.answer", json!({"device": id, "accept": false}));
        }
    });
    error_line(app, ui, t, &key);
}

fn start_box(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, st: &Value, photos: u64) {
    let paired = arr(st, "paired");
    if paired.is_empty() {
        super::settings::hint(ui, t, "Pair a device to sync this catalog with it.");
        return;
    }
    super::settings::hint(ui, t, "This catalog isn't syncing.");
    if app.peer_sync.setup.is_none() {
        crate::dialog_frame::control_row(ui, |ui| {
            for d in &paired {
                let id = s(d, "deviceId").to_string();
                let name = s(d, "name").to_string();
                if text_button(ui, &format!("syncWith-{id}"), &tr_format!("Sync with {name}…", name = name), false).clicked() {
                    app.peer_sync.setup = Some(Setup { device: id, name, catalogue: false, keep_mine: true });
                }
            }
        });
        return;
    }
    let Some(mut setup) = app.peer_sync.setup.clone() else { return };
    crate::dialog_frame::in_control_column(ui, |ui| {
        ui.label(RichText::new(tr_format!("Sync this catalog with {name}:", name = setup.name)).color(t.text));
        let r = ui.radio_value(&mut setup.catalogue, true, tr("The whole catalog"));
        register(ui.ctx(), "radio:syncModeCatalogue", r.rect);
        ui.label(
            RichText::new(tr("One catalog on both devices: every collection is listed everywhere, and you choose which ones bring their photos."))
                .size(11.0)
                .color(t.text_dim),
        );
        let r = ui.radio_value(&mut setup.catalogue, false, tr("Collections only"));
        register(ui.ctx(), "radio:syncModeCollections", r.rect);
        ui.label(
            RichText::new(tr("Each device keeps its own catalog and sees only the collections it is allowed and chooses to take."))
                .size(11.0)
                .color(t.text_dim),
        );
        if setup.catalogue {
            ui.add_space(4.0);
            ui.label(RichText::new(tr("Which catalog is kept?")).color(t.text));
            let r = ui.radio_value(&mut setup.keep_mine, true, tr("This one: the other device starts from a new, empty catalog"));
            register(ui.ctx(), "radio:syncKeepThis", r.rect);
            let r =
                ui.radio_value(&mut setup.keep_mine, false, tr_format!("{name}'s: this device starts from a new, empty catalog", name = setup.name));
            register(ui.ctx(), "radio:syncKeepOther", r.rect);
        }
    });
    let blocked = setup.catalogue && !setup.keep_mine && photos > 0;
    if blocked {
        needs_empty(app, ui, t, "setup");
    }
    let mut close = false;
    crate::dialog_frame::control_row(ui, |ui| {
        let go = ui.add_enabled_ui(!blocked, |ui| text_button(ui, "syncStart", "Start Syncing", true)).inner;
        if go.clicked() {
            let mode = if setup.catalogue { "catalogue" } else { "collections" };
            let keep = if setup.keep_mine { "this" } else { "other" };
            close = run(app, "setup", "sync.setup", json!({"device": setup.device, "mode": mode, "keep": keep})).is_some();
        }
        if text_button(ui, "syncStartCancel", "Cancel", false).clicked() {
            close = true;
        }
    });
    error_line(app, ui, t, "setup");
    app.peer_sync.setup = if close { None } else { Some(setup) };
}

/// The mode, what is held of what is taken, Sync Now, inviting and stopping.
fn group_box(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, st: &Value, g: &Value) {
    let mode = s(g, "mode").to_string();
    let r = crate::dialog_frame::note(ui, RichText::new(tr_format!("Syncing: {what}.", what = mode_words(&mode))).color(t.text));
    register(ui.ctx(), "text:syncMode", r.rect);
    let progress = progress_text(st.field("catalogue").field("progress"));
    if !progress.is_empty() {
        let r = crate::dialog_frame::note(ui, RichText::new(progress).size(11.0).color(t.text_dim));
        register(ui.ctx(), "text:syncProgress", r.rect);
    }
    let members = arr(g, "devices");
    let inside: BTreeSet<String> = members.iter().filter(|d| !flag(d, "left")).map(|d| s(d, "deviceId").to_string()).collect();
    let others: Vec<Value> = arr(st, "paired").into_iter().filter(|p| !inside.contains(s(p, "deviceId"))).collect();
    crate::dialog_frame::control_row(ui, |ui| {
        if text_button(ui, "syncNow", "Sync Now", true).clicked() {
            run(app, "now", "sync.now", json!({}));
        }
        for p in &others {
            let id = s(p, "deviceId").to_string();
            if text_button(ui, &format!("syncInvite-{id}"), &tr_format!("Invite {name}", name = s(p, "name")), false).clicked() {
                run(app, "now", "sync.setup", json!({"device": id, "mode": mode, "keep": "this"}));
            }
        }
        if app.peer_sync.confirm_leave {
            ui.label(RichText::new(tr("Stop syncing? Nothing is deleted on any device.")).size(11.0).color(t.text));
            if text_button(ui, "syncLeaveYes", "Stop Syncing", true).clicked() {
                app.peer_sync.confirm_leave = false;
                run(app, "leave", "sync.leave", json!({}));
            }
            if text_button(ui, "syncLeaveNo", "Cancel", false).clicked() {
                app.peer_sync.confirm_leave = false;
            }
        } else if text_button(ui, "syncLeave", "Stop Syncing This Catalog…", false).clicked() {
            app.peer_sync.confirm_leave = true;
        }
    });
    error_line(app, ui, t, "now");
    error_line(app, ui, t, "leave");
}

#[derive(Clone, Debug)]
struct Row {
    key: String,
    name: String,
    owner: String,
    owner_id: String,
    mine: bool,
    grant: Grant,
    take: Take,
    most: Take,
    letters: String,
    pill: Option<Pill>,
    photos: u64,
    /// What this device holds of what it takes of it ([`progress_text`]; empty: nothing taken).
    progress: String,
    immich: bool,
    /// Its level was picked here ([`follows`]).
    by_hand: bool,
    target: Value,
}

const TAKES: [(Take, &str, &str); 5] = [
    (Take::None, "None", "Nothing of it is kept on this device."),
    (Take::Thumbnails, "Thumbnails", "Small previews to browse and develop here; edits go back."),
    (Take::Previews, "Previews", "Previews to develop here; edits go back."),
    (Take::FullQuality, "Full Quality", "The originals come here; edits go back."),
    (Take::FullSync, "Full Sync", "The originals, and photos added here go to the other devices."),
];

fn parse<T: serde::de::DeserializeOwned>(v: &Value) -> Option<T> {
    serde_json::from_value(v.clone()).ok()
}

fn rows(app: &LccApp, cat: &Value, g: &Value) -> Vec<Row> {
    let me_name = arr(g, "devices").iter().find(|d| flag(d, "me")).map(|d| s(d, "name").to_string()).unwrap_or_default();
    let busy = exchanging(&app.peer_sync.status);
    let mut out = Vec::new();
    let mut listed: BTreeSet<u64> = BTreeSet::new();
    let mut unfiled = false;
    for c in arr(cat, "collections") {
        if s(&c, "kind") == "set" {
            continue;
        }
        if let Some(a) = c.get("album").and_then(Value::as_u64) {
            listed.insert(a);
        }
        let mine = flag(&c, "mine");
        let id = s(&c, "id").to_string();
        if s(&c, "kind") == "unfiled" && mine {
            unfiled = true;
        }
        let owner = if flag(&c, "immich") { "Immich".to_string() } else { s(&c, "ownerName").to_string() };
        let name = if s(&c, "kind") == "unfiled" { unfiled_name(&owner) } else { s(&c, "name").to_string() };
        out.push(Row {
            key: id.clone(),
            name,
            owner,
            owner_id: s(&c, "owner").to_string(),
            mine,
            grant: parse(c.field("grant")).unwrap_or_default(),
            take: parse(c.field("take")).unwrap_or_default(),
            most: parse(c.field("most")).unwrap_or_default(),
            letters: s(&c, "letters").to_string(),
            pill: parse(c.field("pill")),
            photos: c.field("photos").as_u64().unwrap_or(0),
            progress: progress_line(c.field("progress"), busy),
            immich: flag(&c, "immich"),
            by_hand: flag(&c, "byHand"),
            target: json!({"collection": id}),
        });
    }
    if !unfiled {
        out.push(Row {
            key: "unfiled".into(),
            name: unfiled_name(&me_name),
            owner: me_name.clone(),
            owner_id: String::new(),
            mine: true,
            grant: Grant::None,
            take: Take::None,
            most: Take::None,
            letters: "LN".into(),
            pill: None,
            photos: 0,
            progress: String::new(),
            immich: false,
            by_hand: false,
            target: json!({"unfiled": true}),
        });
    }
    let mut own: Vec<&lcc_catalog::Album> =
        app.session.catalog.albums().filter(|a| a.smart.is_none() && !a.quick && !a.folder && !listed.contains(&a.id.0)).collect();
    own.sort_by_cached_key(|a| lcc_catalog::names::name_key(&a.name));
    for a in own {
        out.push(Row {
            key: format!("album{}", a.id.0),
            name: a.name.clone(),
            owner: me_name.clone(),
            owner_id: String::new(),
            mine: true,
            grant: Grant::None,
            take: Take::None,
            most: Take::None,
            letters: "LN".into(),
            pill: None,
            photos: app.session.catalog.album_count(a.id) as u64,
            progress: String::new(),
            immich: false,
            by_hand: false,
            target: json!({"album": a.id.0}),
        });
    }
    out.sort_by_key(|r| r.immich);
    out
}

pub(crate) fn unfiled_name(device: &str) -> String {
    tr_format!("Not in a collection on {device}", device = device)
}

/// The Immich albums, folded: there can be many, and they are no device's.
fn immich_group(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, view: &View) {
    let immich: Vec<&Row> = view.rows.iter().filter(|r| r.immich).collect();
    if immich.is_empty() {
        return;
    }
    let mut picked = Vec::new();
    let kept = immich.iter().filter(|r| r.take != Take::None).count();
    ui.add_space(6.0);
    let title = tr_format!("Immich albums: {n}, {kept} kept on this device", n = immich.len(), kept = kept);
    let h = egui::CollapsingHeader::new(RichText::new(title).strong().color(t.text)).id_salt("syncImmichAlbums").default_open(false).show(ui, |ui| {
        super::settings::hint(ui, t, "Previews or Full Quality keeps an album in step with Immich on this device: photos added to it on any device go to the album, and the album's photos come here.");
        for r in &immich {
            picked.extend(collection_row(ui, t, r, None));
            error_line(app, ui, t, &format!("col:{}", r.key));
        }
    });
    register(ui.ctx(), "text:syncImmichGroup", h.header_response.rect);
    apply(app, picked);
}

const PICK_W: f32 = 140.0;

/// One collection and its choice. `everything`: under "Change for some collections", where one kept as everything
/// is says so, and the owner is the page's.
fn collection_row(ui: &mut egui::Ui, t: &Tokens, r: &Row, everything: Option<Above>) -> Option<Change> {
    // (a long choice widens its drop-down: then it goes under the name)
    let words = if everything.is_some_and(|a| follows(r, a)) { "Same as above" } else { choice_words(r) };
    let chosen = ui.painter().layout_no_wrap(tr(words).to_string(), egui::TextStyle::Button.resolve(ui.style()), t.text).size().x;
    let mut pick_w = PICK_W.max(chosen + 40.0);
    // (under "Change for some collections" every drop-down is as wide as the longest they usually say)
    if everything.is_some() {
        let same = ui.painter().layout_no_wrap(tr("Same as above").to_string(), egui::TextStyle::Button.resolve(ui.style()), t.text).size().x;
        pick_w = pick_w.max(same + 60.0);
    }
    let narrow = ui.available_width() < pick_w + 160.0;
    let text_w = if narrow { ui.available_width() } else { ui.available_width() - pick_w - 12.0 };
    let mut out = None;
    let mut body = |ui: &mut egui::Ui| {
        ui.vertical(|ui| {
            ui.set_width(text_w);
            ui.spacing_mut().item_spacing.y = 1.0;
            let n = ui.add(egui::Label::new(RichText::new(&r.name).color(t.text)).truncate());
            register(ui.ctx(), format!("text:syncCollection-{}", r.key), n.rect);
            let pill = r.pill.map(|p| p.text()).unwrap_or_else(|| r.letters.clone());
            let photos = tr_format!("{n} photos", n = group_of(r.photos));
            let said = if everything.is_some() { format!("{photos} · {pill}") } else { format!("{} · {photos} · {pill}", r.owner) };
            let line = ui.add(egui::Label::new(RichText::new(said).size(11.0).color(t.text_dim)).truncate());
            if let Some(p) = &r.pill {
                line.on_hover_text(super::sync_pill::tooltip(p));
            }
            if !r.progress.is_empty() {
                let l = ui.add(egui::Label::new(RichText::new(&r.progress).size(11.0).color(t.text_dim)).truncate());
                register(ui.ctx(), format!("text:syncProgress-{}", r.key), l.rect);
            }
        });
        let mut choose = |ui: &mut egui::Ui| {
            if let Some((v, cmd)) = picker(ui, r, everything, pick_w) {
                out = Some((r.clone(), v, cmd));
            }
        };
        if narrow {
            choose(ui);
        } else {
            // (at the row's end, however wide its words make it)
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), choose);
        }
    };
    if narrow {
        ui.vertical(|ui| body(ui));
    } else {
        ui.horizontal(|ui| body(ui));
    }
    ui.add_space(4.0);
    out
}

/// What a collection's drop-down says: what this device allows of its own, or keeps of another's.
fn choice_words(r: &Row) -> &'static str {
    if r.mine { grant_words(r.grant) } else { TAKES.iter().find(|(k, _, _)| *k == r.take).map_or("None", |x| x.1) }
}

fn picker(ui: &mut egui::Ui, r: &Row, everything: Option<Above>, width: f32) -> Option<(Value, &'static str)> {
    let mut out = None;
    let follows = everything.is_some_and(|a| follows(r, a));
    let current = if follows { RichText::new(tr("Same as above")).color(Tokens::get(ui.ctx()).text_dim) } else { RichText::new(tr(choice_words(r))) };
    let resp = egui::ComboBox::from_id_salt(format!("syncPick-{}", r.key)).selected_text(current).width(width).show_ui(ui, |ui| {
        let small = |ui: &mut egui::Ui, text: &str| {
            let t = Tokens::get(ui.ctx());
            ui.label(RichText::new(tr(text)).size(10.5).color(t.text_dim));
        };
        if r.mine {
            for (g, label, why) in SHARE_WORDS {
                if ui.pick_label(g == r.grant, tr(label)).clicked() && g != r.grant {
                    out = Some((json!(g.id()), "sync.allow"));
                }
                small(ui, why);
            }
        } else {
            if everything.is_some() {
                let res = ui.pick_label(follows, tr("Same as above"));
                register(ui.ctx(), format!("option:syncSame-{}", r.key), res.rect);
                if res.clicked() && !follows {
                    out = Some((Value::Null, "sync.take"));
                }
            }
            // (Immich has previews and originals, no thumbnails: `Replica::set_take` refuses them)
            for (k, label, why) in TAKES.iter().filter(|(k, _, _)| *k <= r.most && !(r.immich && *k == Take::Thumbnails)) {
                let why = match (r.immich, k) {
                    (true, Take::Previews) => "Previews from Immich to develop here; edits go to your other devices.",
                    (true, Take::FullQuality) => "The originals come from Immich; edits go to your other devices.",
                    _ => why,
                };
                // (also the level it has: picked here, it stays)
                let res = ui.pick_label(!follows && *k == r.take, tr(label));
                register(ui.ctx(), format!("option:syncTake-{}-{}", r.key, k.id()), res.rect);
                if res.clicked() {
                    out = Some((json!(k.id()), "sync.take"));
                }
                small(ui, why);
            }
        }
    });
    register(ui.ctx(), format!("combo:syncPick-{}", r.key), resp.response.rect);
    out
}

pub(crate) fn question_open(app: &LccApp) -> bool {
    app.ui.dialog.is_none() && !undecided(app).is_empty()
}

pub fn dialogs(app: &mut LccApp, ctx: &egui::Context) {
    if app.ui.dialog.is_some() {
        return;
    }
    let Some((album, name)) = undecided(app).into_iter().next() else { return };
    if crate::dialog_frame::esc_closes_in(false, app.text_focus, ctx, egui::Id::new("syncUndecided")) {
        app.peer_sync.later.insert(album);
        return;
    }
    let t = Tokens::get(ctx);
    // the level this device's shared collections all have is the one offered first
    let status = app.peer_sync.status.clone();
    let cat = status.field("catalogue");
    let offered = offered_level(&rows(app, cat, cat.field("group")));
    let shown = egui::Window::new(tr("Share the New Collection?"))
        .collapsible(false)
        .held(crate::dialog_window::Kind::Question, egui::Id::new("syncUndecided"), 420.0)
        .page(album)
        .show(ctx, |ui| {
            ui.label(
                RichText::new(tr_format!("“{name}” is new. What may the other devices syncing this catalog have of it?", name = name)).color(t.text),
            );
            ui.add_space(6.0);
            for (g, label, why) in SHARE_WORDS {
                let label = if g == Grant::None { "Keep on This Device" } else { label };
                if text_button(ui, &format!("syncUndecided-{}", g.id()), label, g == offered).clicked() {
                    let res = if g == Grant::None {
                        app.session.execute("sync.skip", &json!({"album": album}))
                    } else {
                        app.session.execute("sync.allow", &json!({"album": album, "allow": g.id()}))
                    };
                    match res {
                        Ok(v) => app.peer_sync.status = Arc::new(v),
                        Err(e) => {
                            let id = if g == Grant::None { "sync.skip" } else { "sync.allow" };
                            app.command_failed(id, e.to_string());
                            app.toast_error(ui.ctx(), e.to_string());
                            app.peer_sync.later.insert(album);
                        }
                    }
                }
                ui.label(RichText::new(tr(why)).size(11.0).color(t.text_dim));
                ui.add_space(2.0);
            }
            ui.add_space(4.0);
            if text_button(ui, "syncUndecidedLater", "Decide Later", false).clicked() {
                app.peer_sync.later.insert(album);
            }
        });
    if let Some(w) = &shown {
        register(ctx, "dialog:syncUndecided", w.response.rect);
        ctx.memory_mut(|m| m.set_modal_layer(w.response.layer_id));
    }
}

/// Sync this device's camera roll, where the device has no camera roll: the folder to sync comes back as
/// `sync.cameraRoll`.
pub(crate) fn choose_camera_roll_folder(app: &mut LccApp, ctx: &egui::Context) {
    // the folder comes back once the chooser closes: then the sync starts, and its status is read again
    let req = crate::pick::PickRequest::folder(tr("Sync this device's camera roll"));
    let answer: crate::pick::Answer = |app, _, id, p| {
        run(app, "roll", id, p);
        if let Ok(v) = app.session.execute("sync.status", &json!({})) {
            app.peer_sync.status = Arc::new(v);
        }
    };
    crate::pick::choose(app, ctx, "sync.cameraRoll", &json!({"on": true}), "folder", req, crate::pick::folder_now, Some(answer));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_field_shows_an_address_saved_elsewhere_and_else_what_is_typed() {
        let mut ui = PeerSyncUi::default();
        assert_eq!(ui.address_text("aa", "desk:1"), "desk:1");
        ui.address_text("aa", "desk:1").push_str("23");
        assert_eq!(ui.address_text("aa", "desk:1"), "desk:123", "typing, nothing saved yet");
        assert_eq!(ui.address_text("aa", "100.64.0.7:4711"), "100.64.0.7:4711", "a pairing by address saved another");
        assert_eq!(ui.address_text("aa", ""), "", "removed elsewhere");
    }

    /// Only a picture's made-up computer hides this machine's addresses: a person sees their own.
    #[test]
    fn a_person_sees_the_addresses_of_their_own_computer() {
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        // as after a poll that found the service running, with nothing to poll or start again
        app.peer_sync.status = Arc::new(json!({"name": "Desk", "available": true, "running": true, "addresses": ["10.1.2.3:4711"]}));
        app.peer_sync.started = true;
        app.peer_sync.finding = Some(0.0);
        app.peer_sync.polled = f64::MAX;
        app.run("app.settings", json!({"tab": "sync"})).unwrap();
        let mut h = crate::headless::Headless::new(app, [1600.0, 1000.0], 1.0);
        for _ in 0..3 {
            h.step();
        }
        let text = h.painted_text().join("\n");
        assert!(text.contains("10.1.2.3:4711") && !text.contains(crate::example_machine::ADDRESS), "{text}");
    }

    /// Typed address text belongs to a paired device only: an unpaired one's is dropped, the others keep theirs.
    #[test]
    fn typed_addresses_of_unpaired_devices_are_forgotten() {
        let mut ui = PeerSyncUi::default();
        ui.addresses.insert("aa".into(), ("a.example:1".into(), String::new()));
        ui.addresses.insert("bb".into(), ("b.example:2".into(), String::new()));
        ui.forget_unpaired(&[json!({"deviceId": "bb"})]);
        assert_eq!(ui.addresses.keys().collect::<Vec<_>>(), ["bb"]);
        assert_eq!(ui.addresses["bb"].0, "b.example:2");
        ui.forget_unpaired(&[]);
        assert!(ui.addresses.is_empty());
    }

    /// Fast ticks follow the status's `running`; idle stays slow.
    #[test]
    fn an_exchange_in_the_status_is_seen_and_an_idle_one_is_not() {
        assert!(!exchanging(&json!({"running": true})));
        assert!(!exchanging(&json!({"running": true, "links": {"d1": {"running": false}, "d2": {}}})));
        assert!(exchanging(&json!({"running": true, "links": {"d1": {"running": false}, "d2": {"running": true}}})));
    }

    /// A queued job ticks next frame regardless of interval; otherwise the interval rules.
    #[test]
    fn a_waiting_job_ticks_at_once_and_otherwise_the_interval_rules() {
        assert!(!tick_due(10.0, 9.9, TICK_EVERY, false), "idle: not before the interval");
        assert!(!tick_due(10.0, 9.9, TICK_BUSY, false), "busy: not before its shorter interval");
        assert!(tick_due(10.0 + TICK_EVERY, 10.0, TICK_EVERY, false), "the interval passed");
        assert!(tick_due(10.0, 10.0, TICK_EVERY, true), "a job is waiting: tick now");
        assert!(tick_due(10.0, f64::NEG_INFINITY, TICK_EVERY, false), "first tick after start");
    }

    const NOW: i64 = 1_800_000_000;

    /// A status with device `d` paired and online, its link `link`, and one collection of its with `extra` on it.
    fn with_link(link: Value, collection: Value) -> Value {
        let mut c = json!({"id": "c", "owner": "d", "mine": false});
        for (k, v) in collection.as_object().into_iter().flatten() {
            c[k.as_str()] = v.clone();
        }
        json!({"paired": [{"deviceId": "d", "name": "Desktop PC", "online": true}], "links": {"d": link},
            "catalogue": {"group": {"devices": [{"deviceId": "d", "name": "Desktop PC", "paired": true}]}, "collections": [c]}})
    }

    fn line(status: &Value) -> (String, Tone) {
        device_status(status, "d", NOW)
    }

    #[test]
    fn a_status_line_puts_what_needs_a_person_first() {
        let mut st = with_link(json!({"running": true, "error": "the clocks differ", "interrupted": true}), json!({}));
        assert_eq!(line(&st), ("the clocks differ".to_string(), Tone::Error));
        st["paired"][0]["notPairedThere"] = json!(true);
        assert_eq!(line(&st), ("Not paired on the other device: pair again".to_string(), Tone::Caution), "before the error");
        st["paired"] = json!([]);
        st["catalogue"]["group"]["devices"][0]["paired"] = json!(false);
        assert_eq!(line(&st), ("Not paired with this device".to_string(), Tone::Caution));
    }

    #[test]
    fn a_status_line_counts_the_list_then_the_details_then_the_files() {
        let run = json!({"running": true, "error": null});
        let st = |c: Value| line(&with_link(run.clone(), c)).0;
        assert_eq!(st(json!({"details": {"have": 0, "want": 62_400}})), "Getting the list of photos: 62,400 so far");
        assert_eq!(st(json!({"details": {"have": 5_711, "want": 87_489}})), "Getting photo details: 5,711 of 87,489");
        let files = json!([{"depth": "thumb", "have": 1_234, "want": 87_489}]);
        assert_eq!(st(json!({"details": {"have": 9, "want": 9}, "progress": files})), "Thumbnails 1,234 of 87,489");
        // the deepest level still missing something
        let two =
            json!([{"depth": "thumb", "have": 1, "want": 5}, {"depth": "full", "have": 2, "want": 4}, {"depth": "preview", "have": 5, "want": 5}]);
        assert_eq!(st(json!({"progress": two})), "Originals 2 of 4");
        // nothing missing, more held than wanted, nothing wanted, and a status without the new fields
        assert_eq!(st(json!({"details": {"have": 7, "want": 3}, "progress": [{"depth": "thumb", "have": 7, "want": 3}]})), "Syncing…");
        assert_eq!(st(json!({"details": {"have": 0, "want": 0}, "progress": [{"depth": "thumb", "have": 0, "want": 0}]})), "Syncing…");
        assert_eq!(st(json!({})), "Syncing…");
    }

    #[test]
    fn what_cant_be_had_is_said_once_nothing_more_can_come() {
        let thumbs = |have: u64, gone: u64| json!({"details": {"have": 9, "want": 9}, "progress": [{"depth": "thumb", "have": have, "want": 87_489, "gone": gone}]});
        let st = |running: bool, c: Value, lacks: Value| {
            let mut st = with_link(json!({"running": running, "last": NOW - 10, "error": null}), c);
            st["catalogue"]["lacks"] = json!({"d": lacks});
            line(&st).0
        };
        let only = "Live · 37 have no thumbnail on Desktop PC";
        assert_eq!(st(true, thumbs(87_452, 37), json!({"thumb": 37})), only);
        assert_eq!(st(false, thumbs(87_452, 37), json!({"thumb": 37})), only);
        assert_eq!(st(true, thumbs(87_000, 37), json!({"thumb": 37})), "Thumbnails 87,000 of 87,489", "more is to come");
        assert_eq!(st(false, thumbs(87_000, 37), json!({"thumb": 37})), "Live · synced just now");
        assert_eq!(st(false, thumbs(87_488, 1), json!({"thumb": 1})), "Live · 1 has no thumbnail on Desktop PC");
        assert_eq!(st(false, thumbs(87_452, 37), json!({"preview": 37})), "Live · 37 have no preview on Desktop PC");
        assert_eq!(st(false, thumbs(87_452, 37), json!({"full": 37})), "Live · 37 have no original on Desktop PC");
        assert_eq!(st(false, thumbs(87_452, 37), json!({"thumb": 30, "full": 7})), "Live · 37 can't be had from Desktop PC");
        let p = json!([{"depth": "thumb", "have": 87_452, "want": 87_489, "gone": 37}]);
        assert_eq!(progress_line(&p, true), "Thumbnails 87,452 · 37 not available");
        let p = json!([{"depth": "thumb", "have": 87_000, "want": 87_489, "gone": 37}]);
        assert_eq!(progress_line(&p, true), "Thumbnails 87,000 / 87,489 · Syncing…");
    }

    #[test]
    fn the_catalogs_totals_count_while_everything_taken_is_one_devices() {
        let mut st = with_link(json!({"running": true}), json!({"progress": [{"depth": "thumb", "have": 3, "want": 10}]}));
        st["catalogue"]["details"] = json!({"have": 4, "want": 8});
        assert_eq!(line(&st).0, "Getting photo details: 4 of 8");
        let other = json!({"id": "o", "owner": "e", "mine": false, "progress": [{"depth": "thumb", "have": 0, "want": 2}]});
        st["catalogue"]["collections"].as_array_mut().unwrap().push(other);
        assert_eq!(line(&st).0, "Thumbnails 3 of 10", "with a second device only this one's collections count");
    }

    #[test]
    fn a_status_line_says_paused_when_cut_off_and_else_when_it_last_synced() {
        let paused = line(&with_link(json!({"running": false, "interrupted": true, "error": null}), json!({})));
        assert_eq!(paused, ("Reconnecting…".to_string(), Tone::Quiet));
        let trying = line(&with_link(json!({"running": true, "interrupted": true, "unheard": 3, "error": null}), json!({})));
        assert_eq!(trying, ("Reconnecting…".to_string(), Tone::Quiet));
        let gone = line(&with_link(json!({"running": false, "interrupted": true, "unheard": 1, "error": null}), json!({})));
        assert_eq!(gone, ("Paused: Desktop PC can't be reached. Carries on by itself.".to_string(), Tone::Paused));
        // away, it is offline with its last exchange
        let mut away = with_link(json!({"running": false, "interrupted": true, "last": NOW - 60, "error": null}), json!({}));
        away["paired"][0]["online"] = json!(false);
        assert_eq!(line(&away), ("Offline · last synced 1 min ago".to_string(), Tone::Quiet));
        let mut st = with_link(json!({"running": false, "last": NOW - 10}), json!({}));
        assert_eq!(line(&st), ("Live · synced just now".to_string(), Tone::Quiet));
        st["links"]["d"]["last"] = json!(NOW - 7200);
        st["paired"][0]["online"] = json!(false);
        assert_eq!(line(&st).0, "Offline · last synced 2 h ago");
        st["links"] = json!({});
        assert_eq!(line(&st).0, "Offline", "never synced");
    }

    fn row(key: &str, mine: bool, grant: Grant, take: Take, most: Take) -> Row {
        Row {
            key: key.into(),
            name: key.into(),
            owner: String::new(),
            owner_id: String::new(),
            mine,
            grant,
            take,
            most,
            letters: String::new(),
            pill: None,
            photos: 0,
            progress: String::new(),
            immich: false,
            by_hand: false,
            target: json!({"collection": key}),
        }
    }

    fn sent(changes: &[Change]) -> Vec<(String, Value, &'static str)> {
        changes.iter().map(|(r, v, c)| (r.key.clone(), v.clone(), *c)).collect()
    }

    #[test]
    fn sharing_everything_sends_one_command_for_each_collection_not_already_there() {
        let rows = [
            row("a", true, Grant::Serve, Take::None, Take::None),
            row("b", true, Grant::None, Take::None, Take::None),
            row("c", true, Grant::Sync, Take::None, Take::None),
        ];
        assert_eq!(
            sent(&share_changes(rows.iter(), Grant::Serve)),
            [("b".to_string(), json!("serve"), "sync.allow"), ("c".to_string(), json!("serve"), "sync.allow")]
        );
        assert_eq!(offered_level(&rows), Grant::Preview, "shared at different levels");
        assert_eq!(offered_level(&rows[..2]), Grant::Serve, "what the shared ones have; an unshared one doesn't count");
        assert_eq!(offered_level(&rows[1..2]), Grant::Preview, "nothing shared");
    }

    #[test]
    fn a_paused_devices_dot_is_orange_online_or_not() {
        let t = Tokens::get(&egui::Context::default());
        for online in [true, false] {
            assert_eq!(dot(&t, online, Tone::Paused), ("●", t.caution));
        }
        assert_eq!(dot(&t, true, Tone::Quiet), ("●", t.accent));
        assert_eq!(dot(&t, false, Tone::Quiet), ("○", t.text_dim));
    }

    #[test]
    fn everything_is_at_the_level_most_have_a_capped_one_counting_as_more() {
        let rows = [
            row("a", false, Grant::Serve, Take::FullQuality, Take::FullQuality),
            row("b", false, Grant::Preview, Take::Previews, Take::Previews),
            row("c", false, Grant::Sync, Take::None, Take::FullSync),
        ];
        let rows: Vec<&Row> = rows.iter().collect();
        assert_eq!(everything_level(&rows), Take::FullQuality);
        assert_eq!(everything_level(&rows[1..]), Take::None, "as common: the lower");
        assert_eq!(everything_level(&[]), Take::None);
    }

    #[test]
    fn progress_reads_as_held_over_wanted_per_depth_with_syncing_only_while_behind() {
        let p = json!([{"depth": "preview", "have": 1234, "want": 2950}, {"depth": "full", "have": 0, "want": 12}]);
        assert_eq!(progress_text(&p), "Previews 1,234 / 2,950 · Originals 0 / 12");
        assert_eq!(progress_text(&json!([])), "");
        assert_eq!(progress_text(&Value::Null), "");
        assert_eq!(progress_line(&p, false), "Previews 1,234 / 2,950 · Originals 0 / 12");
        assert_eq!(progress_line(&p, true), "Previews 1,234 / 2,950 · Originals 0 / 12 · Syncing…");
        let done = json!([{"depth": "preview", "have": 5, "want": 5}]);
        assert_eq!(progress_line(&done, true), "Previews 5 / 5", "nothing missing: nothing is syncing");
        let thumbs = json!([{"depth": "thumb", "have": 900, "want": 5000}, {"depth": "preview", "have": 10, "want": 20}]);
        assert_eq!(progress_text(&thumbs), "Thumbnails 900 / 5,000 · Previews 10 / 20");
        // a depth added later still shows, by its own name until it gets one
        assert_eq!(progress_text(&json!([{"depth": "tiny", "have": 1, "want": 2}])), "tiny 1 / 2");
    }
}
