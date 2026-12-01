//! The demo window: the smallest navigation that exercises the window work.

use crate::backend::DisplayInfo;
use crate::backend::WindowBackend;
use crate::commands::{COMMANDS, Module, State};
use crate::config::{CatalogWindows, Frame, Observed, Saver, Store, View, snapshot};
use crate::control::Request;
use crate::display_set::{Event, Key, Watch};
use crate::modes::{Plan, ScreenMode, SecondaryView, secondary_plan};
use crate::platform::Backend;
use egui::{Color32, Context, RichText, ViewportBuilder, ViewportId};
use serde_json::{Value, json};
use std::sync::mpsc::Receiver;

/// The title bar's height in points: the window system's frame includes it, egui's inner size does not.
#[cfg(target_os = "macos")]
const TITLE_BAR: f64 = 28.0;

/// A window's frame as the window system has it, in egui's terms (inner size, top-left outer position). egui's own
/// report lags after a zoom or a move by the system or by command, so this is what is saved.
fn native_frame(title: &str) -> Option<Frame> {
    let f = Backend::state(title).ok()?.frame;
    #[cfg(target_os = "macos")]
    {
        // AppKit: origin bottom-left, y up, the main display (the first) at the origin
        let main_h = Backend::displays().ok()?.first()?.frame[3];
        Some(Frame {
            size: [f[2].round() as f32, (f[3] - TITLE_BAR).round() as f32],
            position: Some([f[0].round() as f32, (main_h - (f[1] + f[3])).round() as f32]),
        })
    }
    #[cfg(not(target_os = "macos"))]
    Some(Frame { size: [f[2].round() as f32, f[3].round() as f32], position: Some([f[0].round() as f32, f[1].round() as f32]) })
}

pub const PRIMARY: &str = "Windowing Demo";
pub const SECONDARY: &str = "Secondary Display";

/// One window's platform side: what was applied and what to restore.
struct Chrome<B: WindowBackend> {
    applied: Option<Plan>,
    saved: Option<B::Saved>,
}

impl<B: WindowBackend> Default for Chrome<B> {
    fn default() -> Self {
        Self { applied: None, saved: None }
    }
}

impl<B: WindowBackend> Chrome<B> {
    /// Put `title`'s window in `plan`, in place. On an error the window stays as it was.
    fn set(&mut self, title: &str, plan: Plan) -> Result<(), String> {
        let current = self.applied.unwrap_or(Plan::Normal);
        if current == plan {
            return Ok(());
        }
        if current == Plan::Normal || self.saved.is_none() {
            self.saved = Some(B::capture(title)?);
        }
        let saved = self.saved.ok_or("nothing to restore")?;
        B::apply(title, plan, &saved)?;
        self.applied = Some(plan);
        Ok(())
    }
}

pub struct DemoApp {
    pub state: State,
    primary: Chrome<Backend>,
    secondary: Chrome<Backend>,
    control: Option<Receiver<Request>>,
    menu_events: Receiver<String>,
    menu_checks: Vec<(&'static str, muda::CheckMenuItem)>,
    _menu: muda::Menu,
    last_error: Option<String>,
    last_focus: Option<bool>,
    last_command: String,
    gpu: Option<(crate::gpu::Gpu, eframe::egui_wgpu::RenderState)>,
    photos: crate::photos::Photos,
    catalog: String,
    store: Store,
    saver: Saver,
    /// What the windows are now, as configuration: the open catalog's.
    current: CatalogWindows,
    /// What the Secondary is created with. Fixed while its window exists: egui turns every change of a viewport's
    /// builder into a move or resize, so feeding the seen frame back each frame fights the user's drag.
    secondary_spawn: Option<Frame>,
    needs_sync: bool,
    /// Tells when the display set has changed and stayed changed.
    watch: Watch,
    /// Test hook: the display list the rule sees instead of the system's (`debug.displays`).
    fake_displays: Option<Vec<DisplayInfo>>,
    /// After a restore, the full mode comes back once the frame has settled: (when, mode).
    deferred_mode: Option<(f64, ScreenMode)>,
    last_outer: Option<egui::Rect>,
    logged_changing: bool,
    /// When the Secondary's window was first seen, and whether its size was already put right.
    secondary_born: Option<(f64, bool)>,
    /// The Secondary stays hidden until its size is right, so the correction is not seen.
    secondary_shown: bool,
    last_native: Option<[f64; 4]>,
    last_native_second: Option<[f64; 4]>,
    /// After a restore the windows take a moment to arrive: what they show until then is not the user's move.
    apply_hold_until: f64,
}

impl DemoApp {
    pub fn new(
        gpu: Option<(crate::gpu::Gpu, eframe::egui_wgpu::RenderState)>,
        control: Option<Receiver<Request>>,
        menu_events: Receiver<String>,
        menu: muda::Menu,
        checks: Vec<(&'static str, muda::CheckMenuItem)>,
        catalog: String,
        mut store: Store,
    ) -> Self {
        let key = Self::display_key();
        let current = store.windows(key.as_ref());
        let last_error = store.warnings();
        if let Err(e) = store.save(key.as_ref(), current) {
            eprintln!("config: {e}");
        }
        let mut saver = Saver::default();
        saver.reset(current);
        let mut app = Self {
            state: State::default(),
            primary: Chrome::default(),
            secondary: Chrome::default(),
            control,
            menu_events,
            menu_checks: checks,
            _menu: menu,
            last_error,
            last_focus: None,
            last_command: String::new(),
            gpu,
            photos: Default::default(),
            catalog,
            store,
            saver,
            current,
            secondary_spawn: None,
            needs_sync: true,
            watch: Watch::starting_with(key),
            fake_displays: None,
            deferred_mode: None,
            last_outer: None,
            logged_changing: false,
            secondary_born: None,
            secondary_shown: false,
            last_native: None,
            last_native_second: None,
            apply_hold_until: 0.0,
        };
        app.adopt(current);
        app
    }

    /// What the primary window opens with (built before the window exists), from the catalog's configuration.
    pub fn viewport(store: &Store, key: Option<&Key>) -> ViewportBuilder {
        let c = store.windows(key).primary;
        let mut b = ViewportBuilder::default().with_title(PRIMARY).with_inner_size([960.0, 600.0]);
        if let Some(f) = c.frame {
            // place before size, so the window system does not fit the size to the wrong place
            if let Some(p) = f.position {
                b = b.with_position(p);
            }
            b = b.with_inner_size(f.size);
        }
        b
    }

    /// The set of displays the system reports now.
    pub fn display_key() -> Option<Key> {
        Key::of(&Backend::displays().ok()?)
    }

    fn display_key_now(&self) -> Option<Key> {
        match &self.fake_displays {
            Some(f) => Key::of(f),
            None => Self::display_key(),
        }
    }

    /// The set the windows' configuration is kept under: the settled one.
    fn key(&self) -> Option<Key> {
        self.watch.settled().cloned()
    }

    /// Make the state (and so the windows, next frame) follow `cfg`. Preview is never part of it.
    fn adopt(&mut self, cfg: CatalogWindows) {
        self.state.screen.set_mode(cfg.primary.screen_mode);
        self.state.secondary_open = cfg.secondary.open;
        self.state.primary_loupe = cfg.primary.view == View::Loupe;
        self.state.secondary_view = if cfg.secondary.view == View::Loupe { SecondaryView::Loupe } else { SecondaryView::Grid };
        self.state.secondary_fullscreen = cfg.secondary.screen_mode == ScreenMode::Full;
        self.secondary_spawn = cfg.secondary.frame;
        self.needs_sync = true;
    }

    /// Open `name`'s configuration in the running windows. The old catalog's last values are written to the old
    /// one first; the saver then starts from the new one, so nothing of the old reaches it.
    pub fn switch_catalog(&mut self, ctx: &Context, name: &str) -> Result<(), String> {
        if name.is_empty() {
            return Err("a catalog name is needed".into());
        }
        if let Some(w) = self.saver.flush(self.current) {
            self.store.save(self.key().as_ref(), w)?;
        }
        // a catalog with no configuration of its own starts as ui.json's last used, which that save just made the old one's
        self.store.switch(name)?;
        let new = self.store.windows(self.key().as_ref());
        self.store.save(self.key().as_ref(), new)?;
        self.catalog = name.to_string();
        self.current = new;
        self.saver.reset(new);
        self.apply(ctx, new);
        Ok(())
    }

    /// Put the open windows where `cfg` says. Frames are set while the Primary is in Normal, and a full mode comes
    /// back once they have settled: the mode captures the Normal frame it will go back to, and a restore from a
    /// full mode puts back the frame it had, which would overwrite a place set before it.
    fn apply(&mut self, ctx: &Context, cfg: CatalogWindows) {
        let now = ctx.input(|i| i.time);
        self.apply_hold_until = now + 1.5;
        self.state.screen.preview = false; // Full Screen Preview is never restored
        self.adopt(cfg);
        let target = cfg.primary.screen_mode;
        self.state.screen.set_mode(ScreenMode::Normal);
        self.needs_sync = false;
        if let Err(e) = self.sync_primary() {
            self.last_error = Some(e);
        }
        self.deferred_mode = (target != ScreenMode::Normal).then_some((now + 0.5, target));
        let (new, c) = (cfg, cfg.primary);
        if let Some(f) = c.frame {
            if let Some(p) = f.position {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(p.into()));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(f.size.into()));
        }
        let id = ViewportId::from_hash_of("secondary");
        if let Some(f) = new.secondary.frame {
            if let Some(p) = f.position {
                ctx.send_viewport_cmd_to(id, egui::ViewportCommand::OuterPosition(p.into()));
            }
            ctx.send_viewport_cmd_to(id, egui::ViewportCommand::InnerSize(f.size.into()));
        }
    }

    /// The display list the rule sees (the test hook's, else the system's).
    fn displays_now(&self) -> Vec<DisplayInfo> {
        self.fake_displays.clone().or_else(|| Backend::displays().ok()).unwrap_or_default()
    }

    /// Bring a window that was left on a display that is gone onto one that is there. The system does not: it leaves
    /// the window where it was (seen on a real unplug, 2026-11-29). Everything here is in the system's own space,
    /// which is what both the window's frame and the display list are given in; only the move itself is converted
    /// to egui's (top-left origin: the main display, which the list starts with, is as tall as `main_h`).
    fn clamp_windows(&mut self, ctx: &Context) {
        let displays = self.displays_now();
        let Some(main_h) = displays.first().map(|d| d.frame[3]) else { return };
        let areas: Vec<[f64; 4]> = displays
            .iter()
            .map(|d| {
                let bar = if d.has_menubar { d.cutout.max(24.0).min(d.frame[3] / 2.0) } else { 0.0 };
                [d.frame[0], d.frame[1], d.frame[2], d.frame[3] - bar]
            })
            .collect();
        let windows =
            [(PRIMARY, None, self.current.primary.frame), (SECONDARY, Some(ViewportId::from_hash_of("secondary")), self.current.secondary.frame)];
        for (title, id, frame) in windows {
            if title == SECONDARY && !self.state.secondary_open {
                continue;
            }
            let Ok(now) = Backend::state(title) else { continue };
            let Some(new) = crate::display_set::clamp_onto(now.frame, &areas) else {
                eprintln!("[clamp] {title}: {:?} is reachable (or there is nothing to clamp onto): left alone", now.frame);
                continue;
            };
            eprintln!("[clamp] {title}: {:?} -> {:?}", now.frame, new);
            let to = egui::vec2(new[0] as f32, (main_h - (new[1] + new[3])) as f32);
            let cmd = |c| match id {
                Some(id) => ctx.send_viewport_cmd_to(id, c),
                None => ctx.send_viewport_cmd(c),
            };
            cmd(egui::ViewportCommand::OuterPosition(to.to_pos2()));
            if let Some(f) = frame
                && (new[2] < now.frame[2] || new[3] < now.frame[3])
            {
                let shrunk =
                    [(f.size[0] as f64 - (now.frame[2] - new[2])).max(1.0) as f32, (f.size[1] as f64 - (now.frame[3] - new[3])).max(1.0) as f32];
                cmd(egui::ViewportCommand::InnerSize(shrunk.into()));
            }
        }
    }

    /// The displays have changed and stayed changed. A set with a record gets it back; a set with none keeps the
    /// windows where they are (the system has already moved any that were offscreen) and starts a record, with a
    /// full mode dropped to Normal when displays went away.
    fn displays_settled(&mut self, ctx: &Context, from: Option<Key>, to: Key) {
        let cfg = match self.store.record(&to) {
            Some(rec) => {
                self.apply(ctx, rec);
                rec
            }
            None => {
                self.clamp_windows(ctx);
                let mut cfg = self.current;
                if from.is_some_and(|f| f.displays() > to.displays()) {
                    cfg.primary.screen_mode = ScreenMode::Normal;
                    cfg.secondary.screen_mode = ScreenMode::Normal;
                    self.state.screen.set_mode(ScreenMode::Normal);
                    self.state.secondary_fullscreen = false;
                    self.needs_sync = true;
                }
                cfg
            }
        };
        if let Err(e) = self.store.save(Some(&to), cfg) {
            self.last_error = Some(e);
        }
        self.current = cfg;
        self.saver.reset(cfg);
    }

    /// The system trims a window it creates to the display it first lands on (test11: a full-height Secondary
    /// came back 944 high, the built-in display's, though it belongs on a 1440 one). Within the first seconds of
    /// the window's life, once, put it where and as large as it was created for.
    fn fix_secondary_at_birth(&mut self, ctx: &Context, now: f64) {
        if !self.state.secondary_open {
            self.secondary_born = None;
            self.secondary_shown = false;
            return;
        }
        let (born, fixed) = *self.secondary_born.get_or_insert((now, false));
        if self.state.secondary_fullscreen {
            // its size is the display's, not the saved one: nothing to put right
            self.secondary_shown |= now > born + 0.3;
            return;
        }
        let Some(f) = self.secondary_spawn else {
            self.secondary_shown = true; // nothing to put right
            return;
        };
        if fixed {
            // the correction was sent: show the window once it has taken
            if !self.secondary_shown && now > self.apply_hold_until - 1.0 {
                self.secondary_shown = true;
            }
            return;
        }
        if now - born > 3.0 {
            self.secondary_shown = true;
            return;
        }
        if now < born + 0.1 {
            return;
        }
        let Ok(n) = Backend::state(SECONDARY) else { return };
        let (w, h) = (f.size[0] as f64, f.size[1] as f64);
        if (n.frame[2] - w).abs() < 2.0 && n.frame[3] >= h - 2.0 {
            self.secondary_born = Some((born, true));
            self.secondary_shown = true;
            return;
        }
        eprintln!("[{now:.3}] Secondary was created {:?} but for {w}x{h}: putting it right", n.frame);
        let id = ViewportId::from_hash_of("secondary");
        if let Some(p) = f.position {
            ctx.send_viewport_cmd_to(id, egui::ViewportCommand::OuterPosition(p.into()));
        }
        ctx.send_viewport_cmd_to(id, egui::ViewportCommand::InnerSize(f.size.into()));
        self.apply_hold_until = now + 1.5;
        self.secondary_born = Some((born, true));
    }

    /// Fold what the windows say into the configuration and write it once it has settled.
    fn track(&mut self, ctx: &Context) {
        let (info, now) = ctx.input(|i| (i.viewport().clone(), i.time));
        let frame_of = |inner: Option<egui::Rect>, outer: Option<egui::Rect>| {
            inner.map(|r| Frame { size: [r.width().round(), r.height().round()], position: outer.map(|o| [o.min.x.round(), o.min.y.round()]) })
        };
        let seen = Observed {
            primary: native_frame(PRIMARY).or_else(|| frame_of(info.inner_rect, info.outer_rect)),
            // minimized, hidden (Cmd+H: egui says occluded, and minimized stays false) or covered: nothing it says is kept
            primary_unseen: info.minimized == Some(true) || info.occluded == Some(true) || info.outer_rect.is_none(),
            // egui can lag behind the window after a move by command or by the system (test9: it still said
            // "Built-in display, zoomed" for a Secondary already back on its own display): trust it only while
            // its size agrees with the window system's
            secondary: if self.state.secondary_open { native_frame(SECONDARY) } else { None },
        };
        // Evidence for the ordering the save gate assumes: does the list change before the window moves?
        if info.outer_rect != self.last_outer {
            eprintln!("[{now:.3}] window moved: outer_rect {:?}", info.outer_rect);
            self.last_outer = info.outer_rect;
        }
        if std::env::var_os("WINDOWING_DEMO_TRACE").is_some() {
            eprintln!("[{now:.3}] pass occluded={:?} minimized={:?} focused={:?}", info.occluded, info.minimized, info.focused);
        }
        // The window system's own frame (AppKit's space, not egui's): does it move when egui says nothing?
        if std::env::var_os("WINDOWING_DEMO_TRACE").is_some()
            && let Ok(w) = Backend::state(PRIMARY)
            && Some(w.frame) != self.last_native
        {
            eprintln!("[{now:.3}] native frame {:?} on display {:?}, visible {}", w.frame, w.display, w.visible);
            self.last_native = Some(w.frame);
        }
        if std::env::var_os("WINDOWING_DEMO_TRACE").is_some() && self.state.secondary_open {
            let w = Backend::state(SECONDARY).ok().map(|w| w.frame);
            if w != self.last_native_second {
                eprintln!(
                    "[{now:.3}] secondary native frame {w:?}, saved-for-spawn {:?}, current {:?}",
                    self.secondary_spawn, self.current.secondary.frame
                );
                self.last_native_second = w;
            }
        }
        self.fix_secondary_at_birth(ctx, now);
        let before = self.watch.settled().cloned();
        if !self.watch.unsettled() {
            self.logged_changing = false;
        }
        match self.watch.observe(now, self.display_key_now()) {
            Event::Settled { from, to } => {
                eprintln!("[{now:.3}] displays settled: {} -> {} displays", from.as_ref().map_or(0, Key::displays), to.displays());
                self.displays_settled(ctx, from, to);
            }
            Event::Changing if self.watch.unsettled() && !self.logged_changing => {
                self.logged_changing = true;
                eprintln!("[{now:.3}] displays changing (was {} displays)", before.as_ref().map_or(0, Key::displays));
            }
            // The list came back to the settled set before it settled (a display waking): the system may have
            // moved windows meanwhile, so put them back where the record for this set says (test4: the Secondary
            // was moved to the built-in display and then saved there).
            Event::Changing if self.logged_changing && !self.watch.unsettled() => {
                self.logged_changing = false;
                if let Some(rec) = self.watch.settled().and_then(|k| self.store.record(k)) {
                    eprintln!("[{now:.3}] displays back to the settled set: restoring its record");
                    self.apply(ctx, rec);
                    self.current = rec;
                    self.saver.reset(rec);
                }
            }
            _ => {}
        }
        // While the displays are changing, or a restore is under way, nothing the windows do is the user's move.
        if self.watch.unsettled() || self.deferred_mode.is_some() || now < self.apply_hold_until {
            self.saver.hold();
        } else {
            self.current = snapshot(&self.current, &self.state, &seen);
            if let Some(w) = self.saver.observe(now, self.current)
                && let Err(e) = self.store.save(self.key().as_ref(), w)
            {
                self.last_error = Some(e);
            }
        }
        if let Some((due, mode)) = self.deferred_mode
            && now >= due
        {
            self.deferred_mode = None;
            self.state.screen.set_mode(mode);
            if let Err(e) = self.sync_primary() {
                self.last_error = Some(e);
            }
        }
        let wait = if self.state.secondary_open && !self.secondary_shown { 30 } else { 250 };
        ctx.request_repaint_after(std::time::Duration::from_millis(wait));
    }

    fn save_now(&mut self) {
        if self.watch.unsettled() || self.deferred_mode.is_some() {
            return; // what the windows show now is not the user's
        }
        if let Some(w) = self.saver.flush(self.current)
            && let Err(e) = self.store.save(self.key().as_ref(), w)
        {
            eprintln!("config: {e}");
        }
    }

    /// Run a command, then make the windows match. The error, if any, leaves the windows as they were.
    pub fn dispatch(&mut self, ctx: &Context, id: &str, params: &Value) -> Result<Value, String> {
        let before = self.state.clone();
        self.last_command = id.to_string();
        eprintln!("[{:?}] command {id}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default());
        let mut out = self.state.run(id, params)?;
        if let Err(e) = self.sync_primary() {
            self.state.screen = before.screen;
            self.last_error = Some(e.clone());
            return Err(e);
        }
        if self.state.quit {
            self.save_now();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        out["ok"] = json!(true);
        Ok(out)
    }

    fn sync_primary(&mut self) -> Result<(), String> {
        let plan = self.state.screen.plan();
        self.primary.set(PRIMARY, plan)
    }

    fn checked(&self, id: &str) -> Option<bool> {
        let s = &self.state;
        Some(match id {
            "window.screenMode.normal" => s.screen.mode == ScreenMode::Normal,
            "window.screenMode.fullWithMenubar" => s.screen.mode == ScreenMode::FullWithMenubar,
            "window.screenMode.full" => s.screen.mode == ScreenMode::Full,
            "window.fullScreenPreview" => s.screen.preview,
            "window.secondary.show" => s.secondary_open,
            "window.secondary.grid" => s.secondary_view == SecondaryView::Grid,
            "window.secondary.loupe" => s.secondary_view == SecondaryView::Loupe,
            "window.secondary.fullScreen" => s.secondary_fullscreen,
            _ => return None,
        })
    }

    fn readouts(&self) -> Value {
        let one = |t| match Backend::state(t) {
            Ok(w) => {
                let mut v = w.details;
                if !v.is_object() {
                    v = json!({});
                }
                v["frame"] = json!(w.frame);
                v["display"] = json!(w.display);
                v["visible"] = json!(w.visible);
                v["key"] = json!(w.key);
                v["borderless"] = json!(w.borderless);
                v
            }
            Err(e) => json!({"error": e}),
        };
        let gpu = self.gpu.as_ref().map(|(g, st)| {
            let mut d = crate::gpu::describe(st);
            d["draws"] = json!(g.draws.load(std::sync::atomic::Ordering::Relaxed));
            d["drawsSecondary"] = json!(g.draws_secondary.load(std::sync::atomic::Ordering::Relaxed));
            d
        });
        let displays =
            Backend::displays().ok().map(|d| d.into_iter().map(|d| json!([d.frame, d.has_menubar, d.cutout, d.dock_on])).collect::<Vec<_>>());
        json!({"primary": one(PRIMARY), "secondary": one(SECONDARY), "gpu": gpu, "order": Backend::z_order().ok(), "displays": displays})
    }

    fn handle_control(&mut self, ctx: &Context) {
        let mut pending = vec![];
        if let Some(rx) = &self.control {
            while let Ok(r) = rx.try_recv() {
                pending.push(r);
            }
        }
        for r in pending {
            let cmd = r.line.get("cmd").and_then(Value::as_str).unwrap_or("").to_string();
            let params = r.line.get("params").cloned().unwrap_or(json!({}));
            let mut reply = if let Some(on) = cmd.strip_prefix("debug.minimize.") {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(on == "on"));
                json!({"ok": true})
            } else if let Some(i) = cmd.strip_prefix("debug.moveSecondaryTo.") {
                match i.parse().map_err(|_| "bad index".to_string()).and_then(|i| Backend::move_to_display(SECONDARY, i)) {
                    Ok(()) => json!({"ok": true}),
                    Err(e) => json!({"ok": false, "error": e}),
                }
            } else if let Some(i) = cmd.strip_prefix("debug.moveTo.") {
                match i.parse().map_err(|_| "bad index".to_string()).and_then(|i| Backend::move_to_display(PRIMARY, i)) {
                    Ok(()) => json!({"ok": true}),
                    Err(e) => json!({"ok": false, "error": e}),
                }
            } else if cmd == "debug.hide.on" || cmd == "debug.hide.off" {
                #[cfg(target_os = "macos")]
                let r = crate::mac::hide_app(cmd.ends_with(".on"));
                #[cfg(not(target_os = "macos"))]
                let r: Result<(), String> = Err("hide is macOS only".into());
                match r {
                    Ok(()) => json!({"ok": true}),
                    Err(e) => json!({"ok": false, "error": e}),
                }
            } else if cmd == "debug.displays" {
                // {"list": [[x, y, w, h, menuBar], …]} replaces what the rule sees; without "list" the system's again
                self.fake_displays = params.get("list").and_then(Value::as_array).map(|l| {
                    l.iter()
                        .filter_map(|d| {
                            let n: Vec<f64> = d.as_array()?.iter().filter_map(Value::as_f64).collect();
                            Some(DisplayInfo {
                                frame: [*n.first()?, *n.get(1)?, *n.get(2)?, *n.get(3)?],
                                has_menubar: n.get(4).is_some_and(|b| *b != 0.0),
                                ..Default::default()
                            })
                        })
                        .collect()
                });
                json!({"ok": true})
            } else if cmd == "debug.focus" {
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                json!({"ok": true})
            } else if cmd == "catalog.switch" {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                match self.switch_catalog(ctx, &name) {
                    Ok(()) => json!({"ok": true}),
                    Err(e) => json!({"ok": false, "error": e}),
                }
            } else if cmd == "window.state" {
                let mut v = self.state.summary();
                v["ok"] = json!(true);
                v
            } else {
                match self.dispatch(ctx, &cmd, &params) {
                    Ok(v) => v,
                    Err(e) => json!({"ok": false, "error": e}),
                }
            };
            // Let the window settle before it is read back.
            reply["windows"] = self.readouts();
            reply["catalog"] = json!({"name": self.catalog, "now": serde_json::to_value(self.current).unwrap_or_default(), "file": self.store.catalog_path().display().to_string(), "own": self.store.has_own()});
            reply["displays"] = json!({"settled": self.watch.settled().map(Key::displays), "unsettled": self.watch.unsettled(), "records": self.store.record_count(), "fake": self.fake_displays.is_some()});
            reply["egui"] = json!(format!("{:?}", ctx.input(|i| i.viewport().clone())));
            reply["lastError"] = json!(self.last_error);
            let _ = r.reply.send(reply.to_string());
        }
    }

    /// The Secondary is the Primary's floating palette (see `WindowBackend::make_palette`): it never keeps key.
    fn ride_along(&mut self) {
        if self.state.secondary_open
            && let Err(e) = Backend::return_key(PRIMARY, SECONDARY)
        {
            self.last_error = Some(e);
        }
    }

    fn secondary_ui(&mut self, ctx: &Context) {
        let primary_visible = !ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        let (pd, sd) = (Backend::state(PRIMARY).ok().and_then(|r| r.display), Backend::state(SECONDARY).ok().and_then(|r| r.display));
        let plan = secondary_plan(self.state.secondary_open, primary_visible, pd, sd);
        if !plan.visible {
            self.secondary_shown = false;
            // the window is gone: the next one is created where this one was last seen
            self.secondary_spawn = self.current.secondary.frame;
            self.secondary.applied = None;
            return;
        }
        let view = self.state.secondary_view;
        let photos = &mut self.photos;
        let gpu = self.gpu.as_ref().map(|(g, _)| g);
        let mut closed = false;
        let mut builder = ViewportBuilder::default().with_title(SECONDARY).with_inner_size([720.0, 480.0]);
        builder = builder.with_visible(self.secondary_shown);
        if let Some(f) = self.secondary_spawn {
            if let Some(p) = f.position {
                builder = builder.with_position(p);
            }
            builder = builder.with_inner_size(f.size);
        }
        ctx.show_viewport_immediate(ViewportId::from_hash_of("secondary"), builder, |ctx, _| {
            egui::CentralPanel::default().show(ctx, |ui| {
                if let Some(g) = gpu {
                    g.paint_secondary(ui, 24.0);
                }
                photos.show(ui, view == SecondaryView::Loupe);
            });
            closed = ctx.input(|i| i.viewport().close_requested());
        });
        if let Err(e) = Backend::make_palette(SECONDARY) {
            self.last_error = Some(e);
        }
        if closed {
            self.state.secondary_open = false;
            self.state.secondary_fullscreen = false;
            return;
        }
        if pd.is_none() || sd.is_none() {
            return; // the window was created this frame: which display it is on is not known yet, so nothing to rule on
        }
        let want = if self.state.secondary_fullscreen && plan.may_fill_display { Plan::Display } else { Plan::Normal };
        if self.state.secondary_fullscreen && !plan.may_fill_display {
            self.state.secondary_fullscreen = false;
            self.last_error = Some("the Secondary Display never goes full screen over the Primary's display".into());
        }
        if let Err(e) = self.secondary.set(SECONDARY, want) {
            self.state.secondary_fullscreen = false;
            self.last_error = Some(e);
        }
    }
}

impl eframe::App for DemoApp {
    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        let focused = ctx.input(|i| i.viewport().focused);
        if focused != self.last_focus {
            eprintln!(
                "[{:?}] focus {:?} (after {})",
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default(),
                focused,
                self.last_command
            );
            self.last_focus = focused;
        }
        if self.needs_sync {
            self.needs_sync = false;
            if let Err(e) = self.sync_primary() {
                self.last_error = Some(e);
            }
        }
        // menu items
        let ids: Vec<String> = self.menu_events.try_iter().collect();
        for id in ids {
            if let Err(e) = self.dispatch(ctx, &id, &json!({})) {
                self.last_error = Some(e);
            }
        }
        // keys the menu bar never gets (no Cmd or Ctrl): F, Shift+F, G, E, Shift+G, Shift+E
        let typing = ctx.egui_wants_keyboard_input();
        let key = ctx.input(|i| {
            let m = i.modifiers;
            if m.command || m.alt || typing {
                return None;
            }
            if i.key_pressed(egui::Key::F) {
                Some(if m.shift { "window.screenMode.cycle" } else { "window.fullScreenPreview" })
            } else if i.key_pressed(egui::Key::G) {
                Some(if m.shift { "window.secondary.grid" } else { "view.grid" })
            } else if i.key_pressed(egui::Key::E) {
                Some(if m.shift { "window.secondary.loupe" } else { "view.loupe" })
            } else {
                None
            }
        });
        if !typing {
            let step = ctx.input(|i| i.key_pressed(egui::Key::ArrowRight) as isize - i.key_pressed(egui::Key::ArrowLeft) as isize);
            self.photos.step(step);
        }
        if let Some(id) = key
            && let Err(e) = self.dispatch(ctx, id, &json!({}))
        {
            self.last_error = Some(e);
        }
        self.ride_along();
        self.handle_control(ctx);
        self.track(ctx);
        for (id, item) in &self.menu_checks {
            if let Some(on) = self.checked(id) {
                item.set_checked(on);
            }
        }
    }

    fn on_exit(&mut self) {
        self.save_now();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        let preview = self.state.screen.preview;
        if !preview {
            egui::Panel::top("nav").show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (id, label, on) in [
                        ("module.library", "Library", self.state.module == Module::Library),
                        ("module.develop", "Develop", self.state.module == Module::Develop),
                        ("view.grid", "Grid", !self.state.primary_loupe),
                        ("view.loupe", "Loupe", self.state.primary_loupe),
                    ] {
                        if ui.selectable_label(on, label).clicked() {
                            let _ = self.dispatch(ctx, id, &json!({}));
                        }
                        if id == "module.develop" {
                            ui.separator();
                        }
                    }
                    ui.separator();
                    for c in COMMANDS
                        .iter()
                        .filter(|c| (c.menu == "Window>Screen Mode" && c.id != "window.screenMode.previous") || c.id == "window.secondary.show")
                    {
                        let on = self.checked(c.id).unwrap_or(false);
                        if ui.selectable_label(on, c.label).clicked()
                            && let Err(e) = self.dispatch(ctx, c.id, &json!({}))
                        {
                            self.last_error = Some(e);
                        }
                    }
                });
            });
            egui::Panel::bottom("status").show(ui, |ui| {
                let mode = self.state.screen.plan();
                ui.label(
                    RichText::new(format!("{mode:?}{}", self.last_error.as_ref().map(|e| format!("  ·  error: {e}")).unwrap_or_default())).small(),
                );
            });
        }
        if preview {
            // Full Screen Preview: one image's pixels only, letterboxed in black.
            egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::BLACK)).show(ui, |ui| {
                let avail = ui.available_rect_before_wrap();
                self.photos.paint_fitted(ui, avail);
            });
        } else {
            egui::CentralPanel::default().show(ui, |ui| {
                let loupe = self.state.primary_loupe;
                if let Some((g, _)) = &self.gpu {
                    g.paint(ui, 24.0);
                }
                if self.photos.show(ui, loupe) {
                    let _ = self.dispatch(ctx, "view.loupe", &json!({}));
                }
            });
        }
        self.secondary_ui(ctx);
        if self.state.quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::fake::Failing;

    #[test]
    fn a_failing_backend_leaves_the_window_as_it_was() {
        let mut c: Chrome<Failing> = Chrome::default();
        assert!(c.set("w", Plan::Full).is_err(), "the backend's error must reach the caller");
        assert_eq!(c.applied, None, "a failed plan must not count as applied");
        assert!(c.set("w", Plan::Normal).is_ok(), "Normal is where the window already is");
    }
}
