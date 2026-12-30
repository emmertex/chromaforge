//! Portions © RAD Films - Roman Alurkoff (from TactileBridge), MIT.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use lcc_catalog::PhotoId;
use lcc_surface as ls;
use ls::layout::Host;
use ls::{Binding, Effect, TargetKind};
use serde_json::{Value, json};

use crate::LccApp;
use crate::control::{ControlRequest, Outcome};
use crate::state::{BeforeAfter, RightPanel, ViewMode, Zoom};

#[derive(Clone)]
pub struct EventSink {
    pub tx: Sender<Value>,
    pub open: Arc<AtomicBool>,
}

impl EventSink {
    fn is_open(&self) -> bool {
        self.open.load(Ordering::SeqCst)
    }
}

pub trait SurfaceStore {
    fn load(&self) -> Result<Option<String>, String>;
    fn save(&self, text: &str) -> Result<(), String>;
}

struct Subscriber {
    conn: u64,
    client: String,
    device: &'static ls::DeviceDef,
    sink: EventSink,
    last: Option<Value>,

    watch: Vec<String>,
}

pub const MAX_WATCH: usize = 128;

#[derive(Clone, Debug, Default)]
pub struct EditorState {
    pub page: Option<String>,

    pub control: Option<String>,

    pub tuning_target: String,

    pub filter: String,

    pub message: Option<String>,

    pub params_text: String,

    pub new_name: String,

    pub device: String,

    pub section: String,

    pub touch_find_off: bool,

    pub touch_find: Option<f64>,
}

const TOUCH_FIND_GRACE: f64 = 0.4;

pub struct SurfaceHost {
    pub runtime: ls::Runtime,
    pub pairing: ls::protocol::Pairing,

    authed: BTreeMap<u64, String>,
    subscribers: Vec<Subscriber>,
    /// A surface or controller went away: what it held is let go at the next frame ([`tick`]).
    pub(crate) let_go: bool,
    last_photo: Option<PhotoId>,

    /// The [`lcc_engine::Interaction::serial`] of the step the current turn opened, and whether it was opened to move
    /// every selected photo (Apply to Selected).
    gesture: Option<(u64, bool)>,

    dirty_since: Option<f64>,
    loaded: bool,

    pub load_error: Option<String>,

    pub save_error: Option<String>,
    pub editor: EditorState,

    pub last_report: Option<ls::tactilebridge::Report>,

    pixels_per_point: f32,

    now: f64,

    pub listening: Option<u16>,

    pub listen_error: Option<String>,
    listen_retry_at: f64,

    pub plugin: crate::surface_plugin::PluginState,

    pub action: Option<crate::panels::surface_osd::ActionShown>,
    pub osd_seq: u64,

    pub osd_held: bool,
    pub pill_since: Option<f64>,
    pub pill_d: Option<(ls::settings::OsdPosition, f32)>,
    pub info: Option<String>,
    /// MIDI controllers (`surface_midi`): the port thread's link and the decoder.
    pub midi: crate::surface_midi::MidiHost,
}

pub fn ensure_loaded(app: &mut LccApp) {
    if !app.surface.loaded {
        app.surface.loaded = true;
        load(app);
    }
}

impl Default for SurfaceHost {
    fn default() -> Self {
        SurfaceHost {
            runtime: ls::Runtime::new(ls::SurfaceSettings::default()),
            pairing: ls::protocol::Pairing::new(&seed()),
            authed: BTreeMap::new(),
            subscribers: Vec::new(),
            let_go: false,
            last_photo: None,
            gesture: None,
            dirty_since: None,
            loaded: false,
            load_error: None,
            save_error: None,
            editor: EditorState { tuning_target: "light.exposure".into(), ..Default::default() },
            last_report: None,
            pixels_per_point: 1.0,
            now: 0.0,
            listening: None,
            listen_error: None,
            listen_retry_at: 0.0,
            plugin: Default::default(),
            action: None,
            osd_seq: 0,
            osd_held: false,
            pill_since: None,
            pill_d: None,
            info: None,
            midi: Default::default(),
        }
    }
}

fn seed() -> Vec<u8> {
    use std::hash::{BuildHasher, Hasher};
    let mut out = Vec::new();
    for i in 0..8u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(i);
        h.write_u128(web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        out.extend_from_slice(&h.finish().to_le_bytes());
    }
    #[cfg(not(target_arch = "wasm32"))]
    out.extend_from_slice(&std::process::id().to_le_bytes());
    out
}

impl SurfaceHost {
    pub fn settings(&self) -> &ls::SurfaceSettings {
        self.runtime.settings()
    }

    pub fn adjusting(&self) -> bool {
        self.gesture.is_some()
    }

    pub fn now(&self) -> f64 {
        self.now
    }

    /// The time of the frame being run, set before anything of it takes a surface's input ([`tick`] comes after the
    /// control channel): a window with nothing to draw runs no frames, and input stamped with the last one's time would
    /// count the idle wait as a key held or a dial at rest.
    pub fn clock(&mut self, now: f64) {
        self.now = now;
    }

    pub fn changed(&mut self) {
        self.runtime.settings_changed();
        self.dirty_since.get_or_insert(self.now);
    }

    /// How many connections are taken for a paired surface.
    #[cfg(test)]
    pub(crate) fn authed_connections(&self) -> usize {
        self.authed.len()
    }

    pub fn connected(&self) -> Vec<(String, &'static str)> {
        self.subscribers.iter().filter(|s| s.sink.is_open()).map(|s| (s.client.clone(), s.device.name)).collect()
    }

    pub fn unpair(&mut self, client: &str) {
        self.runtime.settings_mut().paired.retain(|c| c.client != client);
        let gone: Vec<u64> = self.authed.iter().filter(|(_, c)| *c == client).map(|(k, _)| *k).collect();
        for conn in gone {
            self.authed.remove(&conn);
        }
        for s in self.subscribers.iter().filter(|s| s.client == client) {
            let _ = s.sink.tx.send(json!({"event": "surface.unpaired"}));
        }
        self.subscribers.retain(|s| s.client != client);
        self.let_go = true;
        self.changed();
    }
}

pub fn value(app: &LccApp, target: &str) -> Option<f64> {
    let spec = ls::targets::target_spec(target)?;
    match spec.kind {
        TargetKind::Develop => {
            let id = app.session.active()?;
            let d = app.session.develop_of(id)?;
            // white balance as the panel shows it, which is where `develop.adjust` moves it from: on As Shot the stored
            // numbers aren't the photo's
            match target {
                "wb.temp" => Some(crate::panels::edit::displayed_wb(app, id, &d).0),
                "wb.tint" => Some(crate::panels::edit::displayed_wb(app, id, &d).1),
                _ => lcc_develop::controls::get(&d, target),
            }
        }
        TargetKind::Mask => {
            let field = ls::targets::mask_field(target)?;

            app.session.active()?;
            // as `mask.adjust` takes it: with no mask selected, what the next new mask starts with
            let adjust = app.session.selected_mask_adjust().unwrap_or(app.session.mask_next);
            serde_json::to_value(adjust).ok()?.get(field)?.as_f64()
        }
        TargetKind::Ui => Some(match target {
            "ui.brushSize" => f64::from(app.ui.brush_set(app.ui.brush_erasing()).size),
            "ui.brushFeather" => f64::from(app.ui.brush_set(app.ui.brush_erasing()).feather),
            "ui.brushFlow" => f64::from(app.ui.brush_set(app.ui.brush_erasing()).flow),
            "ui.brushDensity" => f64::from(app.ui.brush_set(app.ui.brush_erasing()).density),
            "ui.brushAutoRange" => f64::from(app.ui.brush_auto_range),
            "ui.maskOverlayOpacity" => f64::from(app.ui.mask_overlay_opacity),
            "ui.spotsThreshold" => f64::from(app.ui.spots_threshold),
            "ui.removeSize" => f64::from(app.ui.remove_size) * 1000.0,
            "ui.removeFeather" => f64::from(app.ui.remove_feather),
            "ui.removeOpacity" => f64::from(app.ui.remove_opacity),
            "ui.zoom" => zoom_percent(app),
            _ => return None,
        }),
    }
}

fn zoom_percent(app: &LccApp) -> f64 {
    match app.ui.zoom {
        Zoom::Percent(p) if p.is_finite() => f64::from(p),
        _ => {
            let w = app.session.active().and_then(|id| app.session.catalog.photo(id)).map(|p| p.width.max(1) as f64);
            match (app.image_rect, w) {
                (Some(r), Some(w)) => {
                    (f64::from(r.width()) * f64::from(app.surface.pixels_per_point) / w * 100.0).clamp(5.0, f64::from(crate::state::MAX_ZOOM))
                }
                _ => 100.0,
            }
        }
    }
}

/// Puts interface value `target` (a [`ls::targets::TargetKind::Ui`] target: a brush, overlay, Remove or spots slider, the
/// zoom) at `v`, held to the target's range. Not document state: nothing is recorded for Undo. The one place the panels'
/// sliders for these values write, and what the `ui.setValue` command runs (so a script, MCP and a control surface move the
/// same value a drag does). An id that is no such target changes nothing (`ui.setValue` refuses it first).
pub(crate) fn set_ui_value(app: &mut LccApp, target: &str, v: f64) {
    let Some(spec) = ls::targets::target_spec(target).filter(|s| s.kind == TargetKind::Ui) else { return };
    let v = spec.clamp(v) as f32;
    match target {
        "ui.brushSize" | "ui.brushFeather" | "ui.brushFlow" | "ui.brushDensity" => {
            let erase = app.ui.brush_erasing();
            let mut s = app.ui.brush_set(erase);
            match target {
                "ui.brushSize" => s.size = v,
                "ui.brushFeather" => s.feather = v,
                "ui.brushFlow" => s.flow = v,
                _ => s.density = v,
            }
            app.ui.set_brush_set(erase, s);
        }
        "ui.brushAutoRange" => app.ui.brush_auto_range = v,
        "ui.maskOverlayOpacity" => app.ui.mask_overlay_opacity = v,
        "ui.spotsThreshold" => app.ui.spots_threshold = v,
        "ui.removeSize" => {
            app.ui.remove_size = (v / 1000.0).clamp(0.001, 0.25);
            if app.session.picked_spot().is_some() {
                let _ = app.run("spot.update", json!({"size": app.ui.remove_size}));
            }
        }
        "ui.removeFeather" => app.ui.remove_feather = v,
        "ui.removeOpacity" => app.ui.remove_opacity = v,
        "ui.zoom" => {
            let _ = app.run("view.navigate", json!({"zoom": {"percent": v}}));
        }
        _ => {}
    }
}

fn label_of(target: &str) -> String {
    ls::targets::target_spec(target).map_or_else(|| target.to_string(), |s| s.label.to_string())
}

fn ours(app: &LccApp) -> bool {
    matches!((app.surface.gesture, &app.session.interaction), (Some((serial, _)), Some(i)) if i.serial == serial)
}

/// Whether a mouse drag holds the engine's one interaction: a panel slider's, or a drag on the photo. Beginning another
/// would end it and split its undo step, so what a surface moves is dropped until it is over.
fn mouse_drag(app: &LccApp) -> bool {
    app.ui.dragging_control.is_some() || (app.gesture.is_some() && app.session.interaction.is_some() && !ours(app))
}

/// Whether Apply to Selected is on for a value of this kind.
fn moves_selection(app: &LccApp, kind: TargetKind) -> bool {
    kind == TargetKind::Develop && app.surface.settings().apply_to_selected
}

fn begin(app: &mut LccApp, target: &str) {
    let Some(spec) = ls::targets::target_spec(target) else { return };
    if spec.kind == TargetKind::Ui || mouse_drag(app) {
        return;
    }
    let Some(photo) = app.session.active() else { return };
    let label = label_of(target);

    // Apply to Selected moves each selected photo by the dial's step from its own value. Auto Sync
    // wins over it and needs no `ids`: the engine's live follow gives every selected photo the same
    // value as the one on screen, as a slider drag does
    let together = moves_selection(app, spec.kind);
    let ids: Vec<u64> = if together && !app.session.auto_sync && app.session.selection.ids.len() > 1 && app.session.selection.ids.contains(&photo) {
        app.session.selection.ids.iter().map(|x| x.0).collect()
    } else {
        Vec::new()
    };
    if app.run("develop.beginInteraction", json!({"label": label, "ids": ids})).is_ok() {
        app.surface.gesture = app.session.interaction.as_ref().map(|i| (i.serial, together));
    }
}

fn end(app: &mut LccApp) {
    if ours(app) {
        let _ = app.run("develop.endInteraction", json!({}));
    }
    app.surface.gesture = None;
}

fn adjust(app: &mut LccApp, target: &str, delta: f64) {
    let Some(spec) = ls::targets::target_spec(target) else { return };
    if !delta.is_finite() {
        return;
    }
    if spec.kind != TargetKind::Ui {
        if mouse_drag(app) {
            return;
        }
        // Apply to Selected switched in the middle of a turn: from here on it is a new step, opened the new way
        let switched = app.surface.gesture.is_some_and(|(_, together)| together != moves_selection(app, spec.kind));
        if !ours(app) || switched {
            begin(app, target);
        }
    }
    match spec.kind {
        TargetKind::Develop => {
            let _ = app.run("develop.adjust", json!({"control": target, "delta": delta}));
        }
        TargetKind::Mask => {
            let (Some(field), Some(v)) = (ls::targets::mask_field(target), value(app, target)) else { return };
            let _ = app.run("mask.adjust", json!({"values": {field: spec.clamp(v + delta)}}));
        }
        TargetKind::Ui => {
            let v = value(app, target).unwrap_or(spec.default);
            set_ui_value(app, target, v + delta);
        }
    }
}

/// A fader or absolute knob put `target` at `position` of its range: moved by the difference, so
/// it goes through the same path as a turn (one undo step, Auto Sync at the end).
fn set_position(app: &mut LccApp, control: &str, target: &str, position: f64) {
    let Some(spec) = ls::targets::target_spec(target) else { return };
    let Some(now) = value(app, target) else { return };
    // pickup: the control takes over once it reaches the value; until then the readout shows where it is
    if app.surface.settings().midi.pickup {
        let now_ms = app.surface.now() * 1000.0;
        // a control covering part of the range takes over at its near end when the value is outside
        let current = spec.position(now);
        let current = app.surface.settings().midi.controls.get(control).map_or(current, |c| c.reach(current));
        if app.surface.midi.pickup.take(control, target, position, current, now_ms) == ls::pickup::Take::Wait {
            app.surface.runtime.show_pickup(target, position, now_ms);
            return;
        }
    }
    let to = spec.value_at(position);
    if (to - now).abs() > f64::EPSILON {
        adjust(app, target, to - now);
    }
}

fn reset(app: &mut LccApp, target: &str) {
    let Some(spec) = ls::targets::target_spec(target) else { return };
    if spec.kind != TargetKind::Ui && mouse_drag(app) {
        return;
    }
    match spec.kind {
        TargetKind::Develop => {
            // with Apply to Selected the press goes where the turns go: every selected photo, in one step
            let together = moves_selection(app, spec.kind);
            if together {
                begin(app, target);
            }
            let _ = app.run("develop.resetControl", json!({"control": target}));
            if together {
                end(app);
            }
        }
        TargetKind::Mask => {
            if let Some(field) = ls::targets::mask_field(target) {
                let _ = app.run("mask.adjust", json!({"values": {field: spec.default}}));
            }
        }
        TargetKind::Ui => set_ui_value(app, target, spec.default),
    }
}

pub fn run_effects(app: &mut LccApp, effects: Vec<Effect>) {
    for e in effects {
        match e {
            Effect::Command { command, params } => {
                let params = if params.is_null() { json!({}) } else { params };
                if let Err(err) = app.run(&command, params) {
                    log::info!("surface: {command}: {err}");
                }
            }
            Effect::Begin { target } => begin(app, &target),
            Effect::Adjust { target, delta } => adjust(app, &target, delta),
            Effect::Set { control, target, position } => set_position(app, &control, &target, position),
            Effect::End { .. } => end(app),
            Effect::Reset { target } => reset(app, &target),
            Effect::Changed { .. } => {}
            Effect::Save => {
                let now = app.surface.now;
                app.surface.dirty_since.get_or_insert(now);
            }
        }
    }
}

pub fn context_key(app: &LccApp) -> String {
    let controls_open = matches!(&app.ui.dialog, Some(crate::state::Dialog::Settings { tab }) if tab == "controls");
    let dialog = if controls_open || !app.surface.settings().dialog_pages {
        None
    } else {
        app.ui.dialog.as_ref().and_then(|d| serde_json::to_value(d).ok()).and_then(|v| v.get("kind").and_then(Value::as_str).map(str::to_string))
    };
    let library =
        matches!(app.ui.view, ViewMode::PhotoGrid | ViewMode::SquareGrid | ViewMode::Survey | ViewMode::People) || app.session.active().is_none();
    let panel = match app.ui.right {
        RightPanel::Edit | RightPanel::Profiles => Some("edit"),
        RightPanel::Crop => Some("crop"),
        RightPanel::Remove => Some("remove"),
        RightPanel::Masking => Some("masking"),
        RightPanel::RedEye => Some("redeye"),
        _ => None,
    };
    let section = app.ui.last_opened_section();
    let tool = match app.ui.tool.as_str() {
        "" => None,
        t => Some(t),
    };
    ls::context::context_key(&ls::context::AppState {
        dialog: dialog.as_deref(),
        library,
        panel,
        section,
        mask_selected: app.session.active_mask.is_some(),
        tool,
    })
}

pub fn registry_label(app: &LccApp, command: &str) -> Option<String> {
    crate::menus::ui_commands()
        .find(|c| c.0 == command)
        .map(|c| c.1.to_string())
        .or_else(|| app.session.commands().into_iter().find(|c| c.id == command).map(|c| c.label.to_string()))
        .map(|l| crate::i18n::tr(&l).to_string())
}

pub fn preset_key_label(app: &LccApp, b: &Binding) -> Option<String> {
    let Binding::Command { command, params } = b else { return None };
    let id = params.get("id").and_then(serde_json::Value::as_str).filter(|_| command == "preset.apply")?;
    Some(preset_label(app, id))
}

pub fn preset_label(app: &LccApp, id: &str) -> String {
    app.session.presets.iter().find(|p| p.id == id).map_or_else(|| id.to_string(), |p| p.name.clone())
}

pub fn preset_key_icon(app: &LccApp, b: &Binding) -> Option<&'static str> {
    let Binding::Command { command, params } = b else { return None };
    if command != "preset.apply" {
        return None;
    }

    let _ = (app, params);
    let name = "preset-apply";
    ls::icons::svg(name).map(|_| name)
}

struct AppHost<'a>(&'a LccApp);

/// What a binding is called, as its key shows it: a preset by name, else in the app's language.
pub fn binding_label(app: &LccApp, b: &Binding) -> String {
    AppHost(app).label(b)
}

/// Whether what `b` does is on now (a toggle, a mode, a rating), as a lit key shows it; none for a
/// binding that is never lit.
pub fn binding_state(app: &LccApp, b: &Binding) -> Option<bool> {
    AppHost(app).state(b)
}

impl Host for AppHost<'_> {
    fn value(&self, target: &str) -> Option<f64> {
        value(self.0, target)
    }

    fn label(&self, b: &Binding) -> String {
        if let Some(name) = preset_key_label(self.0, b) {
            return name;
        }
        match b {
            Binding::Command { command, params } => {
                let short = ls::icons::command_label(command, params);
                if short != *command {
                    return crate::i18n::tr(&short).to_string();
                }

                let label = crate::menus::ui_commands()
                    .find(|c| c.0 == command)
                    .map(|c| c.1.to_string())
                    .or_else(|| self.0.session.commands().into_iter().find(|c| c.id == command).map(|c| c.label.to_string()))
                    .unwrap_or_else(|| command.clone());
                crate::i18n::tr(&label).to_string()
            }
            other => crate::i18n::tr(&other.describe()).to_string(),
        }
    }

    fn icon(&self, b: &Binding) -> Option<&'static str> {
        preset_key_icon(self.0, b).or_else(|| ls::icons::icon_for(b))
    }

    fn state(&self, b: &Binding) -> Option<bool> {
        let app = self.0;
        let Binding::Command { command, params } = b else { return None };
        let photo = app.session.active().and_then(|id| app.session.catalog.photo(id));
        Some(match command.as_str() {
            "develop.autoSync" => app.session.auto_sync,
            "view.beforeAfter" => app.ui.before_after != BeforeAfter::Off,
            "view.clipping" => app.ui.show_clipping,
            "view.maskOverlay" => app.ui.mask_overlay,
            "view.filmstrip" | "panel.bottom" => app.ui.filmstrip,
            "view.survey" => app.ui.view == ViewMode::Survey,
            "develop.treatment" => app.session.active().and_then(|id| app.session.develop_of(id)).is_some_and(|d| crate::is_bw(&d)),
            "panel.crop" => app.ui.right == RightPanel::Crop,
            "panel.remove" => app.ui.right == RightPanel::Remove,
            "panel.masking" => app.ui.right == RightPanel::Masking,
            "panel.edit" => app.ui.right == RightPanel::Edit,

            "tool.brush" if params.get("new").is_some() || params.get("op").is_some() => return None,
            "tool.brush" => app.ui.tool == "brush",
            "tool.linear" => app.ui.tool == "linear",
            "tool.radial" => app.ui.tool == "radial",
            "tool.path" => app.ui.tool == "path",
            "tool.lasso" => app.ui.tool == "lasso",
            "tool.wbPicker" => app.ui.tool == "wbPicker",
            "tool.fringe" => app.ui.tool == "fringe",
            "photo.rate" => photo.is_some_and(|p| params.get("rating").and_then(Value::as_u64) == Some(u64::from(p.rating))),
            "photo.label" => {
                let want = params.get("label").and_then(Value::as_str).and_then(lcc_catalog::ColorLabel::parse);
                photo.is_some_and(|p| p.label.is_some() && p.label == want)
            }
            "photo.pick" => photo.is_some_and(|p| p.flag == lcc_catalog::Flag::Pick),
            _ => return None,
        })
    }

    fn tr(&self, english: &str) -> String {
        crate::i18n::tr(english).to_string()
    }
}

pub fn layout(app: &LccApp, device: &'static ls::DeviceDef) -> ls::layout::DeviceLayout {
    ls::layout::build(&app.surface.runtime, device, &AppHost(app))
}

pub fn tick(app: &mut LccApp, ctx: &egui::Context) {
    let now = app.surface.now;
    app.surface.pixels_per_point = ctx.pixels_per_point();
    crate::surface_plugin::poll(app);
    if !app.surface.loaded {
        app.surface.loaded = true;
        load(app);
    }
    if let Some(text) = app.surface.info.take() {
        app.toast(ctx, text);
    }

    let controls_open = matches!(&app.ui.dialog, Some(crate::state::Dialog::Settings { tab }) if tab == "controls");
    if app.surface.editor.touch_find.is_some_and(|at| !controls_open || now - at > TOUCH_FIND_GRACE) {
        app.surface.editor.touch_find = None;
        app.surface.runtime.cancel_learn();
    }
    let now_ms = now * 1000.0;

    let photo = app.session.active();
    if photo != app.surface.last_photo {
        app.surface.last_photo = photo;
        // what was still on the way (a turn, a fader's position) was meant for the photo that was left: only end the turn
        let ends: Vec<Effect> = app.surface.runtime.interrupt().into_iter().filter(|e| matches!(e, Effect::End { .. })).collect();
        run_effects(app, ends);
        app.surface.gesture = None;
    }

    if !controls_open {
        app.surface.runtime.end_preview();
    }
    let key = context_key(app);
    app.surface.runtime.set_context(&key);
    crate::surface_midi::tick(app);
    // a surface that went away can't let its keys go; this comes before a held destructive key would run
    drop_closed(app);
    if std::mem::take(&mut app.surface.let_go) {
        let effects = app.surface.runtime.release_all();
        run_effects(app, effects);
    }
    let effects = app.surface.runtime.flush(now_ms);
    run_effects(app, effects);
    push(app, now_ms);
    listener(app, now);
    #[cfg(not(target_arch = "wasm32"))]
    {
        app.surface.pairing.expire(now_ms.max(0.0) as u64);
        clear_answered_pairings(app);
    }
    if let Some(since) = app.surface.dirty_since
        && now - since >= 0.5
    {
        app.surface.dirty_since = None;
        save(app);
    }
    if app.surface.runtime.busy(now_ms) {
        ctx.request_repaint_after(std::time::Duration::from_millis(u64::from(app.surface.settings().transport.flush_ms)));
    }
}

fn listener(app: &mut LccApp, now: f64) {
    let want = app.surface.settings().enabled.then_some(app.surface.settings().port);
    if want == app.surface.listening || now < app.surface.listen_retry_at {
        return;
    }
    let Some(start) = app.services.surface_listener.as_mut() else { return };

    if app.surface.listening.is_some() {
        let _ = start(None);
        app.surface.listening = None;
    }
    match want {
        Some(port) => match start(Some(port)) {
            Ok(()) => {
                app.surface.listening = Some(port);
                app.surface.listen_error = None;
                crate::surface_plugin::port_opened(app, port);
            }
            Err(e) => {
                log::warn!("control surfaces: {e}");
                app.surface.listen_error = Some(e);
                app.surface.listen_retry_at = now + 2.0;
            }
        },
        None => app.surface.listen_error = None,
    }
}

fn load(app: &mut LccApp) {
    let Some(store) = app.services.surface_store.as_ref() else { return };
    match store.load() {
        Ok(Some(text)) => match ls::SurfaceSettings::from_json(&text) {
            Ok(s) => {
                let merged = s.merged_mask_pages.clone();
                app.surface.runtime.replace_settings(s);
                if !merged.is_empty() {
                    app.surface.info = Some(crate::i18n::tr("Console: Masking and Mask are now one Masks page").to_string());
                    app.surface.changed();
                }
            }
            Err(e) => {
                log::warn!("{e}");
                app.notices
                    .push(format!("{e}. Control surfaces use their defaults; Settings ▸ Controls saves a new file when you change something."));
                app.surface.load_error = Some(e);
            }
        },
        Ok(None) => {}
        Err(e) => {
            log::warn!("control-surfaces.json: {e}");
            app.surface.load_error = Some(e);
        }
    }

    // setting the plugin up changes settings, which saves them: not over a file that couldn't be read
    if app.surface.load_error.is_none() {
        crate::surface_plugin::auto_setup(app);
    }
}

pub fn save(app: &mut LccApp) {
    let Some(store) = app.services.surface_store.as_ref() else { return };
    let text = app.surface.settings().to_json();
    match store.save(&text) {
        Ok(()) => {
            app.surface.save_error = None;
            app.surface.load_error = None;
        }
        Err(e) => {
            log::warn!("control-surfaces.json: {e}");
            app.surface.save_error = Some(e);
        }
    }
}

/// Forget the surfaces whose connection is gone.
fn drop_closed(app: &mut LccApp) {
    let gone: Vec<u64> = app.surface.subscribers.iter().filter(|s| !s.sink.is_open()).map(|s| s.conn).collect();
    if gone.is_empty() {
        return;
    }
    app.surface.subscribers.retain(|s| s.sink.is_open());
    for conn in gone {
        app.surface.authed.remove(&conn);
    }
    app.surface.let_go = true;
}

fn push(app: &mut LccApp, _now_ms: f64) {
    drop_closed(app);
    if app.surface.subscribers.is_empty() {
        return;
    }
    if let Some(t) = app.surface.runtime.turning()
        && app.surface.runtime.holds_feedback(t)
    {
        return;
    }
    let wanted: Vec<(&'static ls::DeviceDef, Vec<String>)> = app.surface.subscribers.iter().map(|s| (s.device, s.watch.clone())).collect();
    let mut layouts: Vec<(usize, Value)> = Vec::new();
    for (i, (d, watch)) in wanted.iter().enumerate() {
        let mut v = serde_json::to_value(layout(app, d)).unwrap_or(Value::Null);
        if !watch.is_empty()
            && let Value::Object(m) = &mut v
        {
            m.insert("values".into(), watched_values(app, watch));
        }
        layouts.push((i, v));
    }
    let mut dead = Vec::new();
    for (i, v) in layouts {
        let Some(s) = app.surface.subscribers.get_mut(i) else { continue };
        if s.last.as_ref() == Some(&v) {
            continue;
        }
        if s.sink.tx.send(json!({"event": "surface.layout", "layout": v})).is_err() {
            dead.push(i);
        }
        s.last = Some(v);
    }
    for i in dead.into_iter().rev() {
        if i < app.surface.subscribers.len() {
            app.surface.subscribers.remove(i);
        }
    }
}

fn watched_values(app: &LccApp, watch: &[String]) -> Value {
    let show = app.surface.settings().look.show_values;
    let mut m = serde_json::Map::new();
    for t in watch {
        let Some(spec) = ls::targets::target_spec(t) else { continue };
        let Some(v) = value(app, t) else { continue };
        let text = if show { json!(spec.format(v)) } else { Value::Null };
        m.insert(t.clone(), json!({"value": text, "position": spec.position(v)}));
    }
    Value::Object(m)
}

pub fn catalog(app: &LccApp) -> Value {
    let host = AppHost(app);
    let all = ls::catalog::entries();
    let mut groups: Vec<&'static str> = Vec::new();
    for e in &all {
        if !groups.contains(&e.group) {
            groups.push(e.group);
        }
    }
    let entries: Vec<Value> = all
        .into_iter()
        .map(|e| {
            json!({
                "key": e.key,
                "group": host.tr(e.group),
                "label": host.label(&e.binding),
                "icon": e.icon,
                "value": e.value,
            })
        })
        .collect();
    json!({"groups": groups.iter().map(|g| host.tr(g)).collect::<Vec<_>>(), "entries": entries})
}

fn ok(v: Value) -> Outcome {
    Outcome::Done(json!({"ok": true, "result": v}))
}
fn err(e: impl std::fmt::Display) -> Outcome {
    Outcome::Done(json!({"ok": false, "error": e.to_string()}))
}

pub const MAX_EVENTS: usize = 256;

enum Ev {
    Input(ls::Input),
    Act(Binding, Option<i32>),
}

fn run_event(app: &mut LccApp, e: Ev, now_ms: f64) -> usize {
    // a control surface is not the person's click on Send
    crate::panels::genfill_send::outside(app);
    let effects = match e {
        Ev::Input(i) => app.surface.runtime.input(i, now_ms),
        Ev::Act(b, ticks) => app.surface.runtime.act(&b, ticks, now_ms),
    };
    let n = effects.len();
    run_effects(app, effects);
    n
}

fn parse_events(p: &Value) -> Result<Vec<Ev>, String> {
    let list = p.get("events").and_then(Value::as_array).ok_or("surface.input: give `events: [...]`")?;
    if list.len() > MAX_EVENTS {
        return Err(format!("surface.input: at most {MAX_EVENTS} events at once"));
    }
    let mut out = Vec::new();
    for e in list {
        if let Some(key) = e.get("action").and_then(Value::as_str) {
            let entry = ls::catalog::find(key).ok_or_else(|| format!("surface.input: no action `{}`", ls::protocol::clean(key)))?;
            if let Some(t) = e.get("ticks") {
                let t = t.as_f64().filter(|t| t.is_finite()).ok_or("surface.input: `ticks` must be a number")?;
                out.push(Ev::Act(entry.binding, Some(t.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32)));
            } else if let Some(down) = e.get("press").and_then(Value::as_bool) {
                out.push(if down {
                    Ev::Act(entry.binding, None)
                } else {
                    Ev::Input(ls::Input::Release { control: ls::runtime::action_control(&entry.binding) })
                });
            } else {
                return Err("surface.input: an event needs `ticks` or `press`".into());
            }
            continue;
        }
        let control = e
            .get("control")
            .and_then(Value::as_str)
            .map(ls::protocol::clean)
            .filter(|c| !c.is_empty())
            .ok_or("surface.input: each event needs a `control` or an `action`")?;
        if let Some(t) = e.get("ticks") {
            let t = t.as_f64().filter(|t| t.is_finite()).ok_or("surface.input: `ticks` must be a number")?;
            out.push(Ev::Input(ls::Input::Turn { control, ticks: t.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32 }));
        } else if let Some(down) = e.get("press").and_then(Value::as_bool) {
            let page = e.get("page").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok()).filter(|n| (1..=64).contains(n));
            out.push(Ev::Input(if down { ls::Input::Press { control, page } } else { ls::Input::Release { control } }));
        } else {
            return Err("surface.input: an event needs `ticks` or `press`".into());
        }
    }
    Ok(out)
}

fn hello(app: &mut LccApp, req: &ControlRequest) -> Outcome {
    let p = &req.params;
    let protocol = p.get("protocol").and_then(Value::as_u64).unwrap_or(u64::from(ls::protocol::PROTOCOL));
    if protocol > u64::from(ls::protocol::PROTOCOL) {
        return err(format!("surface.hello: this app speaks surface protocol {}; update it", ls::protocol::PROTOCOL));
    }
    let paired = match p.get("token").and_then(Value::as_str) {
        Some(t) => match ls::protocol::verify(app.surface.settings(), t).map(|c| c.client.clone()) {
            Some(client) => {
                app.surface.authed.insert(req.conn, client);
                true
            }
            None => false,
        },
        None => app.surface.authed.contains_key(&req.conn) || req.conn == 0,
    };
    ok(json!({
        "protocol": ls::protocol::PROTOCOL,
        "app": lcc_brand::DISPLAY_NAME,
        "version": env!("CARGO_PKG_VERSION"),
        "paired": paired,
        "enabled": app.surface.settings().enabled,
        "devices": ls::devices::devices().iter().map(|d| json!({"id": d.id, "name": d.name, "controls": d.controls.iter().map(|c| json!({"id": c.id, "kind": c.kind, "label": c.label})).collect::<Vec<_>>()})).collect::<Vec<_>>(),
    }))
}

fn pairing_key(client: &str) -> String {
    format!("pairing:{client}")
}

#[cfg(not(target_arch = "wasm32"))]
fn clear_answered_pairings(app: &mut LccApp) {
    let waiting: Vec<String> = app.surface.pairing.waiting().map(|q| pairing_key(&q.client)).collect();

    let showing = app.ui.toasts.iter().filter_map(|t| t.key.clone());
    let answered: Vec<String> =
        showing.chain(app.ui.toasts_dismissed.iter().cloned()).filter(|k| k.starts_with("pairing:") && !waiting.contains(k)).collect();
    for key in answered {
        app.ui.clear_toast(&key);
    }
}

fn pair(app: &mut LccApp, req: &ControlRequest) -> Outcome {
    let p = &req.params;
    let now = (app.surface.now * 1000.0).max(0.0) as u64;
    if let Some(id) = p.get("request").and_then(Value::as_str) {
        return match app.surface.pairing.poll(id, now) {
            Some(ls::protocol::PairState::Approved { token }) => {
                if let Some(c) = ls::protocol::verify(app.surface.settings(), &token).map(|c| c.client.clone()) {
                    app.surface.authed.insert(req.conn, c);
                }
                ok(json!({"status": "approved", "token": token}))
            }
            Some(state) => ok(serde_json::to_value(state).unwrap_or_default()),
            None => err("surface.pair: no such request (it may have expired); ask again"),
        };
    }
    let client = p.get("client").and_then(Value::as_str).unwrap_or("");
    let name = p.get("name").and_then(Value::as_str).unwrap_or(client);
    match app.surface.pairing.ask(client, name, now) {
        Ok(r) => {
            let text = crate::i18n::tr_format!("{name} asks to control {app}: see Settings, Controls", name = r.name.clone());
            // keyed by the id as it is kept (cleaned), which is what `clear_answered_pairings` compares with
            app.ui.show_toast(crate::Toast::sticky(pairing_key(&r.client), text));
            ok(json!({"status": "pending", "request": r.request, "code": r.code}))
        }
        Err(e) => err(e),
    }
}

pub fn handle(app: &mut LccApp, req: &ControlRequest) -> Option<Outcome> {
    let m = req.method.as_str();
    if !m.starts_with("surface.") {
        return None;
    }
    if !app.surface.loaded {
        app.surface.loaded = true;
        load(app);
    }
    let p = &req.params;
    Some(match m {
        "surface.hello" => hello(app, req),
        "surface.pair" => pair(app, req),
        "surface.catalog" => ok(catalog(app)),
        "surface.icons" => {
            let names: Vec<String> = match p.get("names").and_then(Value::as_array) {
                Some(a) => a.iter().filter_map(Value::as_str).take(512).map(str::to_string).collect(),
                None => ls::icons::names().map(str::to_string).collect(),
            };
            let map: serde_json::Map<String, Value> = names.into_iter().filter_map(|n| ls::icons::svg(&n).map(|s| (n, json!(s)))).collect();
            ok(Value::Object(map))
        }
        _ => {
            if !app.surface.settings().enabled {
                return Some(err("control surfaces are switched off (Settings ▸ Controls)"));
            }
            let client = if req.conn == 0 { Some("local".to_string()) } else { app.surface.authed.get(&req.conn).cloned() };
            let Some(client) = client else {
                return Some(err(
                    "this surface isn't paired: call surface.pair, approve it in Settings ▸ Controls, then surface.hello with its token",
                ));
            };
            match m {
                "surface.subscribe" => {
                    let device = p.get("device").and_then(Value::as_str).unwrap_or(ls::devices::MX_CREATIVE_CONSOLE.id);
                    let Some(device) = ls::devices::find_device(device) else {
                        return Some(err(format!("surface.subscribe: unknown device `{device}`")));
                    };
                    let Some(sink) = req.sink.clone() else { return Some(err("surface.subscribe: this connection can't receive events")) };
                    app.surface.subscribers.retain(|s| s.conn != req.conn);
                    let l = serde_json::to_value(layout(app, device)).unwrap_or_default();
                    app.surface.subscribers.push(Subscriber { conn: req.conn, client, device, sink, last: Some(l.clone()), watch: Vec::new() });
                    ok(json!({"layout": l}))
                }
                "surface.watch" => {
                    let targets: Vec<String> = p
                        .get("targets")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .filter(|t| ls::targets::target_spec(t).is_some())
                                .take(MAX_WATCH)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    match app.surface.subscribers.iter_mut().find(|s| s.conn == req.conn) {
                        Some(s) => {
                            s.watch = targets;

                            s.last = None;
                            ok(Value::Null)
                        }
                        None => err("surface.watch: subscribe first"),
                    }
                }
                "surface.unsubscribe" => {
                    let before = app.surface.subscribers.len();
                    app.surface.subscribers.retain(|s| s.conn != req.conn);
                    app.surface.let_go |= app.surface.subscribers.len() != before;
                    ok(Value::Null)
                }
                "surface.layout" => {
                    let device = p.get("device").and_then(Value::as_str).unwrap_or(ls::devices::MX_CREATIVE_CONSOLE.id);
                    match ls::devices::find_device(device) {
                        Some(d) => ok(serde_json::to_value(layout(app, d)).unwrap_or_default()),
                        None => err(format!("surface.layout: unknown device `{device}`")),
                    }
                }
                "surface.input" => match parse_events(p) {
                    Ok(events) => {
                        let now_ms = app.surface.now * 1000.0;
                        let mut n = 0;
                        for e in events {
                            n += run_event(app, e, now_ms);
                        }
                        if let Some(ctx) = app.tasks.repaint.clone() {
                            ctx.request_repaint();
                        }
                        ok(json!({"effects": n}))
                    }
                    Err(e) => err(e),
                },
                other => err(format!("unknown method `{other}`")),
            }
        }
    })
}

pub fn command(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    if !app.surface.loaded {
        app.surface.loaded = true;
        load(app);
    }
    if let Some(r) = crate::surface_plugin::command(app, id) {
        return Some(r);
    }
    let now_ms = app.surface.now * 1000.0;
    let r = match id {
        "surface.maskPrevious" | "surface.maskNext" => step_mask(app, if id == "surface.maskNext" { 1 } else { -1 }),
        "surface.dialogConfirm" => crate::control::confirm_dialog(app),
        "surface.dialogCancel" => {
            app.ui.dialog = None;
            Ok(Value::Null)
        }
        "surface.pageNext" | "surface.pagePrevious" => {
            let group = match p.get("group").and_then(Value::as_str) {
                Some("keys") => Some(ls::PageGroup::Keys),
                Some("dials") => Some(ls::PageGroup::Dials),
                _ => None,
            };
            let b = if id == "surface.pageNext" { Binding::PageNext { group } } else { Binding::PagePrevious { group } };
            act(app, b, now_ms)
        }
        "surface.page" => match p.get("page").and_then(Value::as_str) {
            Some(page) => act(app, Binding::Page { page: page.into() }, now_ms),
            None => Err("surface.page: give `page`".into()),
        },
        "surface.profile" => match p.get("profile").and_then(Value::as_str) {
            Some(name) if app.surface.settings().profiles.iter().any(|q| q.name == name) => {
                act(app, Binding::Profile { profile: name.into() }, now_ms)
            }
            Some(name) => Err(format!("surface.profile: no profile `{name}`")),
            None => act(app, Binding::ProfileNext, now_ms),
        },
        "surface.applyToSelected" | "surface.followContext" => {
            let (cur, b) = if id == "surface.applyToSelected" {
                (app.surface.settings().apply_to_selected, Binding::ApplyToSelected)
            } else {
                (app.surface.settings().follow_context, Binding::FollowContext)
            };
            match p.get("on").and_then(Value::as_bool) {
                Some(on) if on == cur => Ok(json!({"on": on})),
                _ => act(app, b, now_ms).map(|_| {
                    let on = if id == "surface.applyToSelected" {
                        app.surface.settings().apply_to_selected
                    } else {
                        app.surface.settings().follow_context
                    };
                    json!({"on": on})
                }),
            }
        }
        "surface.state" => Ok(state(app)),
        "surface.midi" => Ok(crate::surface_midi::state(app)),
        "surface.midiPort" => crate::surface_midi::port_command(app, p),
        "surface.midiPickup" => crate::surface_midi::pickup_command(app, p),
        "surface.midiFeedback" => crate::surface_midi::feedback_command(app, p),
        "surface.midiLayout" => crate::surface_midi::layout_command(app, p),
        "surface.midiControl" => crate::surface_midi::control_command(app, p),
        "surface.midiInput" => crate::surface_midi::input_command(app, p),
        "surface.import" => import(app, p),
        "surface.export" => export(app, p),
        "surface.forget" => match p.get("client").and_then(Value::as_str) {
            Some(c) if app.surface.settings().paired.iter().any(|x| x.client == c) => {
                let c = c.to_string();
                app.surface.unpair(&c);
                Ok(Value::Null)
            }
            Some(c) => Err(format!("surface.forget: no paired surface `{}`", ls::protocol::clean(c))),
            None => Err("surface.forget: give `client`".into()),
        },
        "surface.settings" => match p.get("settings") {
            Some(v) => match ls::SurfaceSettings::from_json(&v.to_string()) {
                Ok(mut s) => {
                    s.paired = app.surface.settings().paired.clone();
                    app.surface.runtime.replace_settings(s);
                    app.surface.dirty_since.get_or_insert(app.surface.now);
                    Ok(Value::Null)
                }
                Err(e) => Err(e),
            },
            None => Ok(serde_json::to_value(app.surface.settings()).unwrap_or_default()),
        },
        "surface.input" => match parse_events(p) {
            Ok(events) => {
                for e in events {
                    run_event(app, e, now_ms);
                }
                Ok(Value::Null)
            }
            Err(e) => Err(e),
        },
        _ => return None,
    };
    Some(r)
}

fn act(app: &mut LccApp, b: Binding, now_ms: f64) -> Result<Value, String> {
    let effects = app.surface.runtime.perform("command", &b, now_ms);
    run_effects(app, effects);
    Ok(state(app))
}

fn step_mask(app: &mut LccApp, step: i64) -> Result<Value, String> {
    let id = app.session.active().ok_or("no active photo")?;
    let d = app.session.develop_of(id).ok_or("no active photo")?;
    let ids: Vec<u32> = d.masks.iter().map(|m| m.id).collect();
    if ids.is_empty() {
        return Err("this photo has no masks".into());
    }
    let n = ids.len() as i64;
    let i = app.session.active_mask.and_then(|m| ids.iter().position(|x| *x == m)).map_or(if step > 0 { -1 } else { n }, |i| i as i64);
    let j = (i + step).rem_euclid(n);
    let next = ids.get(usize::try_from(j).unwrap_or(0)).copied().ok_or("no mask")?;
    app.run("mask.select", json!({"id": next}))?;
    Ok(json!({"id": next}))
}

pub fn state(app: &LccApp) -> Value {
    let r = &app.surface.runtime;
    json!({
        "enabled": r.settings().enabled,
        "profile": r.settings().profile,
        "profiles": r.settings().profiles.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
        "context": r.context(),
        "keyPage": r.pages().get(&ls::PageGroup::Keys),
        "dialPage": r.pages().get(&ls::PageGroup::Dials),
        "focus": r.focus(),
        "turning": r.turning(),
        "applyToSelected": r.settings().apply_to_selected,
        "followContext": r.settings().follow_context,
        "connected": app.surface.connected().into_iter().map(|(c, d)| json!({"client": c, "device": d})).collect::<Vec<_>>(),
        "paired": r.settings().paired.iter().map(|c| json!({"client": c.client, "name": c.name})).collect::<Vec<_>>(),
        "pairing": app.surface.pairing.waiting().map(|q| json!({"request": q.request, "client": q.client, "name": q.name, "code": q.code})).collect::<Vec<_>>(),
        "osd": r.shown(app.surface.now * 1000.0).map(|(s, _)| match s {
            ls::runtime::Shown::Value { target } => json!({"value": target, "text": value(app, target).and_then(|v| ls::targets::target_spec(target).map(|s| s.format(v)))}),
            ls::runtime::Shown::Command { binding, .. } => json!({"command": binding.describe()}),
            ls::runtime::Shown::Notice(notice) => json!({"notice": notice.text()}),
            ls::runtime::Shown::Pickup { target, at } => json!({"pickup": target, "at": at}),
        }),
        "loadError": app.surface.load_error,
        "saveError": app.surface.save_error,
    })
}

const MAX_IMPORT: u64 = 16 * 1024 * 1024;

fn read_file(path: &str) -> Result<Vec<u8>, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let meta = std::fs::metadata(path).map_err(|e| format!("{path}: {e}"))?;
        if meta.len() > MAX_IMPORT {
            return Err(format!("{path} is too large"));
        }
        std::fs::read(path).map_err(|e| format!("{path}: {e}"))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, MAX_IMPORT);
        Err("files can't be read here".into())
    }
}

pub fn tactilebridge_settings_path() -> Option<std::path::PathBuf> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let base = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from)?;
        let p = base.join("TactileBridge").join("settings.json");
        p.is_file().then_some(p)
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

pub fn loupedeck_profiles() -> Vec<(String, std::path::PathBuf)> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(base) = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from) else { return Vec::new() };
        let mut out = Vec::new();
        for device in ["Loupedeck15", "Loupedeck10"] {
            let Ok(apps) = std::fs::read_dir(base.join("Loupedeck").join("Applications").join(device)) else { continue };
            for app in apps.flatten().take(200) {
                if !app.file_name().to_string_lossy().to_ascii_lowercase().contains("lightroom") {
                    continue;
                }
                let Ok(profiles) = std::fs::read_dir(app.path().join("Profiles")) else { continue };
                for prof in profiles.flatten().take(200) {
                    let file = prof.path().join("ProfileInfo.json");
                    let Ok(meta) = std::fs::metadata(&file) else { continue };
                    if meta.len() > MAX_IMPORT {
                        continue;
                    }
                    let Ok(text) = std::fs::read_to_string(&file) else { continue };
                    let Ok(v) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) else { continue };
                    let name = v.get("displayName").and_then(Value::as_str).unwrap_or("Loupedeck").to_string();
                    let changed = v.get("lastModifiedTimeUtc").and_then(Value::as_str).unwrap_or_default().to_string();
                    out.push((changed, name, file));
                    if out.len() >= 50 {
                        break;
                    }
                }
            }
        }

        out.sort_by(|a, b| b.0.cmp(&a.0));
        out.into_iter().map(|(_, n, f)| (n, f)).collect()
    }
    #[cfg(target_arch = "wasm32")]
    {
        Vec::new()
    }
}

fn import_loupedeck(app: &mut LccApp, s: &mut ls::SurfaceSettings, bytes: &[u8]) -> Result<Value, String> {
    let presets: Vec<(String, String)> = app.session.presets.iter().map(|p| (p.name.to_lowercase(), p.id.clone())).collect();
    let find = |name: &str| {
        let n = name.trim().to_lowercase();
        presets.iter().find(|(p, _)| *p == n).map(|(_, id)| id.clone())
    };
    let imported = ls::loupedeck::import(bytes, &find)?;
    // its bindings replace the Loupedeck's: with none to put there, keep the ones there are
    if imported.bindings.is_empty() {
        app.surface.last_report = Some(imported.report);
        return Err(crate::i18n::tr("Nothing in this Loupedeck profile can be brought over. Your bindings are unchanged.").to_string());
    }
    for p in &mut s.profiles {
        p.base.retain(|c, _| !c.starts_with("ld."));
        p.base.extend(imported.bindings.clone());
    }
    app.surface.last_report = Some(imported.report.clone());
    Ok(json!({"profile": s.profile, "device": ls::devices::LOUPEDECK_PLUS.id, "loupedeck": imported.name, "report": imported.report}))
}

fn import(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let path = p.get("path").and_then(Value::as_str).ok_or("surface.import: give `path`")?;
    let bytes = read_file(path)?;
    let lower = path.to_ascii_lowercase();
    let mut s = app.surface.settings().clone();
    let result = if ls::loupedeck::is_profile(&bytes) {
        import_loupedeck(app, &mut s, &bytes)?
    } else if lower.ends_with(".lp5") {
        let (mut profile, report) = ls::tactilebridge::import_lp5(&bytes)?;
        profile.name = unique_profile_name(&s, &profile.name);
        let name = profile.name.clone();
        s.profiles.push(profile);
        s.profile = name.clone();
        app.surface.last_report = Some(report.clone());
        json!({"profile": name, "report": report})
    } else if lower.ends_with(".lcsurface") {
        let text = String::from_utf8_lossy(&bytes);
        let mut profile = ls::settings::layout_from_json(&text).map_err(|e| match e {
            ls::settings::LayoutError::NotALayout(why) => {
                crate::i18n::tr_format!("{path}: not a surface layout file ({why})", path = path, why = why)
            }
            ls::settings::LayoutError::Newer(format) => {
                crate::i18n::tr_format!("{path}: from a newer version of {app} (layout format {format})", path = path, format = format)
            }
        })?;
        profile.name = unique_profile_name(&s, if profile.name.trim().is_empty() { "Imported" } else { &profile.name });
        let name = profile.name.clone();
        s.profiles.push(profile);
        s.profile = name.clone();
        json!({"profile": name})
    } else {
        let text = String::from_utf8_lossy(&bytes);
        let report = ls::tactilebridge::import_settings(&mut s, &text)?;
        app.surface.last_report = Some(report.clone());
        json!({"profile": s.profile, "report": report})
    };
    s.paired = app.surface.settings().paired.clone();
    app.surface.runtime.replace_settings(s);
    app.surface.dirty_since.get_or_insert(app.surface.now);
    Ok(result)
}

fn unique_profile_name(s: &ls::SurfaceSettings, base: &str) -> String {
    let mut name = base.trim().to_string();
    let mut n = 2;
    while s.profiles.iter().any(|p| p.name == name) {
        name = format!("{} {n}", base.trim());
        n += 1;
    }
    name
}

fn export(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let path = p.get("path").and_then(Value::as_str).ok_or("surface.export: give `path`")?;
    let name = p.get("profile").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| app.surface.settings().profile.clone());
    let profile = app.surface.settings().profiles.iter().find(|q| q.name == name).ok_or_else(|| format!("surface.export: no profile `{name}`"))?;
    let text = ls::settings::layout_to_json(profile).map_err(|e| e.to_string())?;
    match app.services.write.as_mut() {
        Some(w) => w(path, text.as_bytes())?,
        None => return Err("files can't be written here".into()),
    }
    Ok(json!({"path": path, "profile": name}))
}
