use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use lcc_engine::activity::{Cancel, TaskGuard};
use serde::Serialize;
use serde_json::{Value, json};

use crate::LccApp;
use lcc_surface as ls;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginStatus {
    pub host: Option<String>,

    pub installed: Option<String>,

    pub package: Option<String>,

    pub package_path: Option<String>,
}

impl PluginStatus {
    pub fn can_install(&self) -> bool {
        self.host.is_some() && self.package.is_some()
    }

    pub fn update_available(&self) -> bool {
        match (&self.installed, &self.package) {
            (Some(i), Some(p)) => version_key(p) > version_key(i),
            _ => false,
        }
    }
}

fn version_key(v: &str) -> Vec<u64> {
    v.split(['.', '-', '+']).map(|p| p.parse::<u64>().unwrap_or(0)).collect()
}

pub trait PluginInstaller: Send + Sync {
    fn name(&self) -> String;
    fn status(&self) -> PluginStatus;

    fn install(&self, port: u16) -> Result<String, String>;
    fn uninstall(&self) -> Result<String, String>;

    fn plugin_token(&self) -> Option<String> {
        None
    }

    fn provision(&self, _token: Option<&str>, _port: u16) -> Result<(), String> {
        Ok(())
    }
}

pub const LOGI_CLIENT: &str = "logi-plugin";

pub fn auto_setup(app: &mut LccApp) {
    let Some(i) = installer(app) else { return };
    let status = i.status();
    app.surface.plugin.status = Some(status.clone());
    if status.installed.is_none() {
        return;
    }
    let s = app.surface.settings();
    if s.off_by_user {
        return;
    }
    if !s.enabled {
        app.surface.runtime.settings_mut().enabled = true;
        app.surface.changed();
        log::info!("control surfaces turned on: the Logi Options+ plugin is installed");
    }
    let port = app.surface.settings().port;
    let trusted = i.plugin_token().is_some_and(|t| ls::protocol::verify(app.surface.settings(), t.trim()).is_some_and(|c| c.client == LOGI_CLIENT));
    let token = if trusted {
        None
    } else {
        let now = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let mut s = app.surface.settings().clone();
        let t = app.surface.pairing.trust(LOGI_CLIENT, &lcc_brand::fill("{app} plugin for Logi Options+"), &mut s, now);
        app.surface.runtime.settings_mut().paired = s.paired;
        app.surface.changed();
        Some(t)
    };
    if let Err(e) = i.provision(token.as_deref(), port) {
        log::warn!("Logi plugin: {e}");
        app.surface.plugin.message = Some(Err(e));
    }
}

/// The app listens on `port`: an installed plugin is told where to connect.
pub fn port_opened(app: &mut LccApp, port: u16) {
    let Some(i) = installer(app) else { return };
    // not before a settings file that can't be read is replaced: its port is not the default one
    if app.surface.load_error.is_some() || i.status().installed.is_none() {
        return;
    }
    if let Err(e) = i.provision(None, port) {
        log::warn!("Logi plugin: {e}");
        app.surface.plugin.message = Some(Err(e));
    }
}

pub struct PluginJob {
    rx: Receiver<Result<String, String>>,
    _guard: TaskGuard,
    pub installing: bool,
}

#[derive(Default)]
pub struct PluginState {
    pub status: Option<PluginStatus>,

    checked_at: f64,
    pub job: Option<PluginJob>,

    pub message: Option<Result<String, String>>,
}

fn installer(app: &LccApp) -> Option<Arc<dyn PluginInstaller>> {
    app.services.surface_plugin.clone()
}

pub fn refresh(app: &mut LccApp, force: bool) {
    let now = app.surface.now();
    if !force && app.surface.plugin.status.is_some() && now - app.surface.plugin.checked_at < 3.0 {
        return;
    }
    let Some(i) = installer(app) else { return };
    app.surface.plugin.status = Some(i.status());
    app.surface.plugin.checked_at = now;
}

pub fn start(app: &mut LccApp, install: bool) -> Result<Value, String> {
    let Some(i) = installer(app) else { return Err(lcc_brand::fill("this {app} can't install surface plugins (desktop only)")) };
    if app.surface.plugin.job.is_some() {
        return Err("the plugin is already being installed or removed".into());
    }
    let status = i.status();
    if install && !status.can_install() {
        return Err(match (&status.host, &status.package) {
            (None, _) => "Logi Options+ isn't installed on this computer".into(),
            _ => lcc_brand::fill("this {app} has no plugin package with it (see docs/control-surfaces.md, Installing the plugin)"),
        });
    }
    let port = app.surface.listening.unwrap_or(app.surface.settings().port);
    let label = if install { "Installing the surface plugin" } else { "Removing the surface plugin" };
    let guard = app.session.activity.start("surfacePlugin", label, Cancel::MustFinish("installs or removes files in another app's plug-in folder"));
    guard.detail(&i.name());
    let (tx, rx) = channel();
    let repaint = app.tasks.repaint.clone();
    std::thread::Builder::new()
        .name("surface-plugin".into())
        .spawn(move || {
            let r = if install { i.install(port) } else { i.uninstall() };
            let _ = tx.send(r);
            if let Some(c) = repaint {
                c.request_repaint();
            }
        })
        .map_err(|e| format!("can't start the installer: {e}"))?;
    app.surface.plugin.message = None;
    app.surface.plugin.job = Some(PluginJob { rx, _guard: guard, installing: install });
    Ok(json!({"started": true}))
}

pub fn poll(app: &mut LccApp) {
    let Some(job) = &app.surface.plugin.job else { return };
    let r = match job.rx.try_recv() {
        Ok(r) => r,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => Err("the installer stopped without an answer".into()),
    };
    let installed = job.installing && r.is_ok();
    app.surface.plugin.job = None;
    app.surface.plugin.message = Some(r);
    refresh(app, true);
    if installed {
        auto_setup(app);
    }
}

pub fn command(app: &mut LccApp, id: &str) -> Option<Result<Value, String>> {
    Some(match id {
        "surface.plugin" => {
            refresh(app, true);
            let busy = app.surface.plugin.job.as_ref().map(|j| if j.installing { "installing" } else { "removing" });
            let message = match &app.surface.plugin.message {
                Some(Ok(m)) => json!({"ok": true, "text": m}),
                Some(Err(e)) => json!({"ok": false, "text": e}),
                None => Value::Null,
            };
            Ok(json!({"status": app.surface.plugin.status, "busy": busy, "message": message}))
        }
        "surface.installPlugin" => start(app, true),
        "surface.uninstallPlugin" => start(app, false),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number() {
        let s = |i: Option<&str>, p: Option<&str>| PluginStatus {
            host: Some("Logi Options+".into()),
            installed: i.map(str::to_string),
            package: p.map(str::to_string),
            package_path: None,
        };
        assert!(s(Some("0.1.0"), Some("0.2.0")).update_available());
        assert!(s(Some("0.9.0"), Some("0.10.0")).update_available());
        assert!(!s(Some("0.2.0"), Some("0.2.0")).update_available());
        assert!(!s(None, Some("0.2.0")).update_available());
        assert!(s(None, Some("0.2.0")).can_install());
        assert!(!s(None, None).can_install());
        assert!(!PluginStatus { host: None, ..s(None, Some("1")) }.can_install());
    }
}
