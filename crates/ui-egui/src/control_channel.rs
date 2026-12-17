//! Settings ▸ Connections ▸ External Control: let other programs on this machine control the app.
//!
//! With the setting on, the app opens the same token-guarded control port `--control` opens, on every start and
//! without a command-line flag, and keeps the token in `control-token-<port>` in the settings folder, where a program
//! finds it (`lcc_engine::control_auth`). The host (`apps/app`) starts and stops the listener
//! ([`crate::Services::control_listener`]); this module decides when, and keeps the status the setting shows. Turning
//! the setting off, or changing its port, stops the listener and ends the connections already open.
//!
//! A port given with `--control` or `<PREFIX>_CONTROL_PORT` wins: that server runs for the whole run and the setting
//! doesn't touch it ([`ControlChannel::by_command_line`]).

use serde_json::{Value, json};

use crate::LccApp;

/// The port the setting asks for until the user chooses another.
pub const DEFAULT_PORT: u16 = 19481;

/// How long after a failed start the next try waits (seconds); it doubles with each failure up to [`RETRY_MAX`].
const RETRY_AFTER: f64 = 2.0;
const RETRY_MAX: f64 = 60.0;

/// The control channel the setting switches, and what the setting shows about it.
#[derive(Default)]
pub struct ControlChannel {
    /// The port the channel is on now (a free one when the asked-for port was taken).
    pub listening: Option<u16>,
    /// Why the last start failed.
    pub error: Option<String>,
    /// The port the running channel was asked for; `None` while it is stopped.
    wanted: Option<u16>,
    retry_at: f64,
    /// The wait after the next failure.
    retry_wait: f64,
    /// What the settings asked for at the last look: a change of it ends any wait, so the user's change is tried at once.
    last_want: Option<Option<u16>>,
    /// The port `--control` (or the environment) gave: the setting is read-only then.
    pub by_command_line: Option<u16>,
}

impl ControlChannel {
    /// What the setting reports to a command or the UI.
    pub fn status(&self, enabled: bool, port: u16) -> Value {
        json!({
            "enabled": enabled,
            "port": port,
            "listening": self.listening,
            "error": self.error,
            "byCommandLine": self.by_command_line,
        })
    }
}

/// Start, stop or move the channel to match the settings. Runs every frame; a failed start is tried again after
/// [`RETRY_AFTER`] seconds.
pub fn tick(app: &mut LccApp, now: f64) {
    if app.control.by_command_line.is_some() {
        return;
    }
    let want = app.ui.settings.external_control.then_some(app.ui.settings.external_control_port);
    if app.control.last_want != Some(want) {
        // the user changed something (or this is the first look): a wait left by an earlier failure is no reason to hold off
        app.control.last_want = Some(want);
        app.control.retry_at = 0.0;
        app.control.retry_wait = 0.0;
    }
    if want.is_none() {
        // switched off: a failure of an earlier start is no longer news
        app.control.error = None;
    }
    if want == app.control.wanted || (want.is_some() && now < app.control.retry_at) {
        return;
    }
    let Some(listener) = app.services.control_listener.as_mut() else { return };
    if app.control.wanted.take().is_some() {
        // stopping also ends the connections open (and removes the token file)
        let _ = listener(None);
        app.control.listening = None;
    }
    let Some(port) = want else { return };
    match listener(Some(port)) {
        Ok(bound) => {
            app.control.listening = Some(bound);
            app.control.wanted = want;
            app.control.error = None;
            app.control.retry_wait = RETRY_AFTER;
        }
        Err(e) => {
            log::warn!("external control: {e}");
            app.control.error = Some(e);
            let wait = app.control.retry_wait.max(RETRY_AFTER);
            app.control.retry_at = now + wait;
            app.control.retry_wait = (wait * 2.0).min(RETRY_MAX);
        }
    }
}

/// Stop the channel when the app ends, so its token file doesn't outlive it.
pub fn shutdown(app: &mut LccApp) {
    if let Some(listener) = app.services.control_listener.as_mut()
        && app.control.wanted.take().is_some()
    {
        let _ = listener(None);
        app.control.listening = None;
    }
}

/// `app.externalControl {enabled?, port?}`: read or change the setting; answers its state.
pub fn command(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    const C: &str = "app.externalControl";
    if app.services.control_listener.is_none() {
        return Err(format!("{C}: this build can't open a control port"));
    }
    let set_enabled = match p.get("enabled") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(on)) => Some(*on),
        Some(v) => return Err(format!("{C}: enabled must be true or false, not {v}")),
    };
    let set_port = match p.get("port") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .filter(|n| *n >= 1024)
                .ok_or_else(|| format!("{C}: port must be a number from 1024 to 65535, not {v}"))?,
        ),
    };
    if (set_enabled.is_some() || set_port.is_some())
        && let Some(port) = app.control.by_command_line
    {
        return Err(format!("{C}: the control port was set on the command line ({port}); the setting can't change it"));
    }
    if let Some(on) = set_enabled {
        app.ui.settings.external_control = on;
    }
    if let Some(port) = set_port {
        app.ui.settings.external_control_port = port;
    }
    Ok(app.control.status(app.ui.settings.external_control, app.ui.settings.external_control_port))
}
