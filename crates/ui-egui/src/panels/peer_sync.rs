//! Settings ▸ Sync: device name, paired devices (find, pair with a code both people confirm, remove), syncing the
//! open catalog (whole or collections only, invitations, Sync Now, stop) and per-collection allow/take. All via the
//! engine's `sync.*` commands ([`lcc_engine::device_sync`]); no network or disk access here.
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
use lcc_sync::model::{Grant, Take};
use lcc_sync::pill::Pill;
use serde_json::{Value, json};

use crate::LccApp;
use crate::i18n::{tr, tr_format};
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
    let parts: Vec<String> = levels
        .iter()
        .map(|l| {
            let name = match s(l, "depth") {
                "thumb" => tr("Thumbnails").to_string(),
                "preview" => tr("Previews").to_string(),
                "full" => tr("Originals").to_string(),
                other => other.to_string(),
            };
            let n = |k: &str| super::grid::group_digits(l.field(k).as_u64().unwrap_or(0) as usize);
            format!("{name} {} / {}", n("have"), n("want"))
        })
        .collect();
    parts.join(" · ")
}

/// [`progress_text`], and "Syncing…" after it while an exchange runs and something is still missing.
fn progress_line(progress: &Value, busy: bool) -> String {
    let text = progress_text(progress);
    let behind = progress.as_array().is_some_and(|a| a.iter().any(|l| l.field("have").as_u64() < l.field("want").as_u64()));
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

fn last_synced(last: i64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let ago = now.saturating_sub(last).max(0);
    if ago < 60 {
        tr("Last synced just now").to_string()
    } else if ago < 3600 {
        tr_format!("Last synced {n} min ago", n = ago / 60)
    } else if ago < 86_400 {
        tr_format!("Last synced {n} h ago", n = ago / 3600)
    } else {
        let stamp = lcc_catalog::dates::local(last).unwrap_or_else(|| lcc_catalog::dates::civil(last));
        let date = stamp.get(..10).unwrap_or(&stamp).to_string();
        tr_format!("Last synced on {date}", date = date)
    }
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

    this_device(app, ui, t, &st);
    devices(app, ui, t, &st, now);
    catalogue(app, ui, t, &st);
    previews(app, ui, t);
}

/// Previews from other devices: how long a photo that holds only its thumbnail is on screen before its full
/// preview is downloaded, and how much the previews downloaded that way may take here (Automatic: a share
/// of this device's storage), with what they take now.
fn previews(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    super::settings::heading(ui, t, "Previews from other devices");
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
    super::settings::heading_help(ui, t, "This Device", "sync");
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
        crate::dialog_frame::note(
            ui,
            RichText::new(tr("Another device nearby has this name too: give this one another.")).size(11.0).color(t.caution),
        );
    }
    camera_roll_row(app, ui, t, st);
    addresses_row(ui, t, st);
    if flag(st, "pairingsLost") {
        crate::dialog_frame::note(
            ui,
            RichText::new(tr("The saved pairings couldn't be read and were set aside: pair the devices again.")).size(11.0).color(t.caution),
        );
    }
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
    super::settings::hint(ui, t, "To pair another device that doesn't list this one, type one of these there, under Devices.");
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

fn devices(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, st: &Value, now: f64) {
    super::settings::heading(ui, t, "Devices");
    let pairing = st.get("pairing").filter(|p| !p.is_null()).cloned();
    match &pairing {
        Some(p) => pairing_box(app, ui, t, p),
        None => found_list(app, ui, t, st, now),
    }
    error_line(app, ui, t, "pair");
    let stage = pairing.as_ref().map_or("", |p| s(p, "stage"));
    if !matches!(stage, "connecting" | "confirm" | "waiting") {
        let sent = std::mem::take(&mut app.peer_sync.pair_address_sent);
        if sent && stage == "paired" && !pairing.as_ref().is_some_and(|p| flag(p, "incoming")) {
            app.peer_sync.pair_address.clear();
        }
        pair_address_box(app, ui, t);
    }

    let paired = arr(st, "paired");
    app.peer_sync.forget_unpaired(&paired);
    if paired.is_empty() {
        super::settings::hint(ui, t, "No paired devices yet.");
        return;
    }
    let links = st.get("links").cloned().unwrap_or(Value::Null);
    for d in &paired {
        let id = s(d, "deviceId").to_string();
        let name = s(d, "name").to_string();
        crate::dialog_frame::control_row(ui, |ui| {
            let online = flag(d, "online");
            ui.label(RichText::new(if online { "●" } else { "○" }).color(if online { t.accent } else { t.text_dim }));
            let r = ui.label(RichText::new(&name).color(t.text));
            register(ui.ctx(), format!("text:syncPaired-{id}"), r.rect);
            let state = if flag(d, "notPairedThere") {
                tr("Not paired on the other device: pair again")
            } else if online {
                tr("Online")
            } else {
                tr("Offline")
            };
            ui.label(RichText::new(state).size(11.0).color(if flag(d, "notPairedThere") { t.caution } else { t.text_dim }));
            if app.peer_sync.confirm_remove.as_deref() == Some(id.as_str()) {
                ui.label(RichText::new(tr("Remove this device? It also stops syncing this catalog with it.")).size(11.0).color(t.text));
                if text_button(ui, &format!("syncUnpairYes-{id}"), "Remove", true).clicked() {
                    app.peer_sync.confirm_remove = None;
                    run(app, &format!("dev:{id}"), "sync.unpair", json!({"device": id}));
                }
                if text_button(ui, &format!("syncUnpairNo-{id}"), "Cancel", false).clicked() {
                    app.peer_sync.confirm_remove = None;
                }
            } else if text_button(ui, &format!("syncUnpair-{id}"), "Remove…", false).clicked() {
                app.peer_sync.confirm_remove = Some(id.clone());
            }
        });
        link_line(app, ui, t, &links, &id);
        address_row(app, ui, t, &id, s(d, "address"));
    }
    super::settings::hint(
        ui,
        t,
        "Address: only for a device {app} doesn't find by itself, such as one reached over a VPN like Tailscale. Pairing by address fills it in; change it here if that device's address changes.",
    );
}

fn link_line(app: &LccApp, ui: &mut egui::Ui, t: &Tokens, links: &Value, id: &str) {
    if let Some(x) = links.get(id) {
        crate::dialog_frame::in_control_column(ui, |ui| {
            ui.indent(format!("syncLink-{id}"), |ui| {
                if flag(x, "running") {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(10.0));
                        ui.label(RichText::new(tr("Syncing…")).size(11.0).color(t.text_dim));
                    });
                } else if let Some(last) = x.get("last").and_then(Value::as_i64).filter(|l| *l > 0) {
                    let mut line = last_synced(last);
                    let (sent, got, files) = (x["sent"].as_u64().unwrap_or(0), x["received"].as_u64().unwrap_or(0), x["files"].as_u64().unwrap_or(0));
                    if sent + got + files > 0 {
                        line.push_str(" · ");
                        line.push_str(&tr_format!("{sent} sent, {got} received, {files} files", sent = sent, got = got, files = files));
                    }
                    ui.label(RichText::new(line).size(11.0).color(t.text_dim));
                }
                let err = s(x, "error");
                if !err.is_empty() {
                    let r = ui.label(RichText::new(err).size(11.0).color(t.reject));
                    register(ui.ctx(), format!("error:sync-link-{id}"), r.rect);
                }
            });
        });
    }
    error_line(app, ui, t, &format!("dev:{id}"));
}

fn found_list(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, st: &Value, now: f64) {
    crate::dialog_frame::control_row(ui, |ui| {
        ui.add(egui::Spinner::new().size(12.0));
        ui.label(RichText::new(tr("Looking for devices on this network…")).color(t.text_label));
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

fn pairing_box(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, p: &Value) {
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
                run(app, "pair", "sync.clearPairing", json!({}));
            }
        }
        _ => {}
    });
}

fn catalogue(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, st: &Value) {
    super::settings::heading(ui, t, "This Catalog");
    let cat = st.get("catalogue").filter(|c| !c.is_null()).cloned();
    if cat.as_ref().is_some_and(|c| c.field("opening") == true) && !crate::settings_search::off_screen(ui.ctx()) {
        // (whether this catalog syncs, and with what, isn't read yet)
        ui.label(tr("Opening your catalog"));
        return;
    }
    let Some(cat) = cat else {
        super::settings::hint(ui, t, "Open a catalog saved on this computer to sync it.");
        return;
    };
    let unkeyed = cat.field("unkeyed").as_u64().unwrap_or(0);
    if unkeyed > 0 {
        let r = crate::dialog_frame::note(
            ui,
            RichText::new(tr_format!("{n} photos can't sync yet (their files haven't been read).", n = unkeyed)).size(11.0).color(t.caution),
        );
        register(ui.ctx(), "text:syncUnkeyed", r.rect);
    }
    let offers = arr(st, "offers");
    let photos = cat.field("photos").as_u64().unwrap_or(0);
    for o in &offers {
        offer_box(app, ui, t, o, photos);
    }
    match cat.get("group").filter(|g| !g.is_null()).cloned() {
        Some(g) => {
            group_box(app, ui, t, st, &g);
            collections(app, ui, t, &cat, &g);
        }
        // (set up, perhaps, but the record that says so can't be read just now)
        None => match cat.get("error").and_then(Value::as_str) {
            Some(why) => super::settings::hint(ui, t, why),
            None => start_box(app, ui, t, st, photos),
        },
    }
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
        super::settings::hint(ui, t, "Pair a device above to sync this catalog with it.");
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

fn group_box(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, st: &Value, g: &Value) {
    let mode = s(g, "mode").to_string();
    let r = crate::dialog_frame::note(ui, RichText::new(tr_format!("Syncing: {what}.", what = mode_words(&mode))).color(t.text));
    register(ui.ctx(), "text:syncMode", r.rect);
    let progress = progress_line(st.field("catalogue").field("progress"), exchanging(st));
    if !progress.is_empty() {
        let r = crate::dialog_frame::note(ui, RichText::new(progress).size(11.0).color(t.text_dim));
        register(ui.ctx(), "text:syncProgress", r.rect);
    }
    let links = st.get("links").cloned().unwrap_or(Value::Null);
    let members = arr(g, "devices");
    for d in members.iter().filter(|d| !flag(d, "me") && !flag(d, "left")) {
        let id = s(d, "deviceId").to_string();
        crate::dialog_frame::control_row(ui, |ui| {
            let online = flag(d, "online");
            ui.label(RichText::new(if online { "●" } else { "○" }).color(if online { t.accent } else { t.text_dim }));
            let r = ui.label(RichText::new(s(d, "name")).color(t.text));
            register(ui.ctx(), format!("text:syncMember-{id}"), r.rect);
            if !flag(d, "paired") {
                ui.label(RichText::new(tr("Not paired with this device")).size(11.0).color(t.caution));
            }
        });
        link_line(app, ui, t, &links, &id);
    }
    if g.get("invited").is_some_and(|i| i.as_array().is_some_and(|a| !a.is_empty()) || i.as_object().is_some_and(|o| !o.is_empty())) {
        super::settings::hint(ui, t, "Waiting for the invited devices to answer.");
    }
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
    target: Value,
}

const GRANTS: [(Grant, &str, &str); 4] = [
    (Grant::None, "None", "Not shared with the other devices."),
    (Grant::Preview, "Allow Preview", "Others get previews to develop; only this device adds photos."),
    (Grant::Serve, "Allow Serve", "Others may also fetch the originals; only this device adds photos."),
    (Grant::Sync, "Allow Sync", "Every device keeps the originals and can add photos."),
];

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
            mine,
            grant: parse(c.field("grant")).unwrap_or_default(),
            take: parse(c.field("take")).unwrap_or_default(),
            most: parse(c.field("most")).unwrap_or_default(),
            letters: s(&c, "letters").to_string(),
            pill: parse(c.field("pill")),
            photos: c.field("photos").as_u64().unwrap_or(0),
            progress: progress_line(c.field("progress"), busy),
            immich: flag(&c, "immich"),
            target: json!({"collection": id}),
        });
    }
    if !unfiled {
        out.push(Row {
            key: "unfiled".into(),
            name: unfiled_name(&me_name),
            owner: me_name.clone(),
            mine: true,
            grant: Grant::None,
            take: Take::None,
            most: Take::None,
            letters: "LN".into(),
            pill: None,
            photos: 0,
            progress: String::new(),
            immich: false,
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
            mine: true,
            grant: Grant::None,
            take: Take::None,
            most: Take::None,
            letters: "LN".into(),
            pill: None,
            photos: app.session.catalog.album_count(a.id) as u64,
            progress: String::new(),
            immich: false,
            target: json!({"album": a.id.0}),
        });
    }
    out.sort_by_key(|r| r.immich);
    out
}

pub(crate) fn unfiled_name(device: &str) -> String {
    tr_format!("Not in a collection on {device}", device = device)
}

fn collections(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, cat: &Value, g: &Value) {
    super::settings::heading(ui, t, "Collections");
    super::settings::hint(ui, t, "Your collections: choose what the other devices may have. Theirs: choose what this device keeps.");
    let rows = rows(app, cat, g);
    let mut picked: Option<(Row, Value, &'static str)> = None;
    for r in rows.iter().filter(|r| !r.immich) {
        if let Some(p) = collection_row(ui, t, r) {
            picked = Some(p);
        }
    }
    let immich: Vec<&Row> = rows.iter().filter(|r| r.immich).collect();
    if !immich.is_empty() {
        let kept = immich.iter().filter(|r| r.take != Take::None).count();
        ui.add_space(6.0);
        let title = tr_format!("Immich albums: {n}, {kept} kept on this device", n = immich.len(), kept = kept);
        let h = egui::CollapsingHeader::new(RichText::new(title).strong().color(t.text)).id_salt("syncImmichAlbums").default_open(false).show(ui, |ui| {
            super::settings::hint(ui, t, "Previews or Full Quality keeps an album in step with Immich on this device: photos added to it on any device go to the album, and the album's photos come here.");
            for r in &immich {
                if let Some(p) = collection_row(ui, t, r) {
                    picked = Some(p);
                }
            }
        });
        register(ui.ctx(), "text:syncImmichGroup", h.header_response.rect);
    }
    if let Some((r, v, cmd)) = picked {
        let mut params = r.target.clone();
        if let Some(o) = params.as_object_mut() {
            o.insert(if cmd == "sync.allow" { "allow".into() } else { "take".into() }, v);
        }
        run(app, &format!("col:{}", r.key), cmd, params);
    }
    for r in &rows {
        error_line(app, ui, t, &format!("col:{}", r.key));
    }
}

const PICK_W: f32 = 140.0;

fn collection_row(ui: &mut egui::Ui, t: &Tokens, r: &Row) -> Option<(Row, Value, &'static str)> {
    let narrow = ui.available_width() < PICK_W + 160.0;
    let text_w = if narrow { ui.available_width() } else { ui.available_width() - PICK_W - 12.0 };
    let mut out = None;
    let mut body = |ui: &mut egui::Ui| {
        ui.vertical(|ui| {
            ui.set_width(text_w);
            ui.spacing_mut().item_spacing.y = 1.0;
            let n = ui.add(egui::Label::new(RichText::new(&r.name).color(t.text)).truncate());
            register(ui.ctx(), format!("text:syncCollection-{}", r.key), n.rect);
            let pill = r.pill.map(|p| p.text()).unwrap_or_else(|| r.letters.clone());
            let photos = tr_format!("{n} photos", n = r.photos);
            let line = ui.add(egui::Label::new(RichText::new(format!("{} · {photos} · {pill}", r.owner)).size(11.0).color(t.text_dim)).truncate());
            if let Some(p) = &r.pill {
                line.on_hover_text(super::sync_pill::tooltip(p));
            }
            if !r.progress.is_empty() {
                let l = ui.add(egui::Label::new(RichText::new(&r.progress).size(11.0).color(t.text_dim)).truncate());
                register(ui.ctx(), format!("text:syncProgress-{}", r.key), l.rect);
            }
        });
        if let Some((v, cmd)) = picker(ui, r) {
            out = Some((r.clone(), v, cmd));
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

fn picker(ui: &mut egui::Ui, r: &Row) -> Option<(Value, &'static str)> {
    let mut out = None;
    let current = if r.mine {
        GRANTS.iter().find(|(g, _, _)| *g == r.grant).map_or("None", |x| x.1)
    } else {
        TAKES.iter().find(|(k, _, _)| *k == r.take).map_or("None", |x| x.1)
    };
    let resp = egui::ComboBox::from_id_salt(format!("syncPick-{}", r.key)).selected_text(tr(current)).width(PICK_W).show_ui(ui, |ui| {
        let small = |ui: &mut egui::Ui, text: &str| {
            let t = Tokens::get(ui.ctx());
            ui.label(RichText::new(tr(text)).size(10.5).color(t.text_dim));
        };
        if r.mine {
            for (g, label, why) in GRANTS {
                if ui.pick_label(g == r.grant, tr(label)).clicked() && g != r.grant {
                    out = Some((json!(g.id()), "sync.allow"));
                }
                small(ui, why);
            }
        } else {
            // (Immich has previews and originals, no thumbnails: `Replica::set_take` refuses them)
            for (k, label, why) in TAKES.iter().filter(|(k, _, _)| *k <= r.most && !(r.immich && *k == Take::Thumbnails)) {
                let why = match (r.immich, k) {
                    (true, Take::Previews) => "Previews from Immich to develop here; edits go to your other devices.",
                    (true, Take::FullQuality) => "The originals come from Immich; edits go to your other devices.",
                    _ => why,
                };
                if ui.pick_label(*k == r.take, tr(label)).clicked() && *k != r.take {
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
    let shown = egui::Window::new(tr("Share the New Collection?"))
        .collapsible(false)
        .held(crate::dialog_window::Kind::Question, egui::Id::new("syncUndecided"), 420.0)
        .page(album)
        .show(ctx, |ui| {
            ui.label(
                RichText::new(tr_format!("“{name}” is new. What may the other devices syncing this catalog have of it?", name = name)).color(t.text),
            );
            ui.add_space(6.0);
            for (g, label, why) in GRANTS {
                ui.horizontal(|ui| {
                    let label = if g == Grant::None { "Keep on This Device" } else { label };
                    if text_button(ui, &format!("syncUndecided-{}", g.id()), label, g == Grant::Preview).clicked() {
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
                    // (a column of its own, in which the words wrap)
                    ui.vertical(|ui| ui.label(RichText::new(tr(why)).size(11.0).color(t.text_dim)));
                });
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
