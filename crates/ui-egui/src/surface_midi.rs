//! MIDI controllers as a control surface in the app: raw messages from the desktop app's port
//! thread go through [`lcc_surface::midi::Decoder`] into the surface engine, like a console's
//! input; Settings ▸ Controls ▸ MIDI controllers picks the ports and learns controls. A hand-written
//! `midi.toml` (`docs/midi.md`) still works and goes first: its messages never reach the surface.
//! `docs/control-surfaces.md` → MIDI controllers.

use std::collections::BTreeSet;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, PoisonError, RwLock};

use lcc_surface as ls;
use serde_json::{Value, json};

use crate::LccApp;

/// A MIDI input port as the port thread last saw it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PortInfo {
    pub name: String,
    /// Open and listened to.
    pub open: bool,
    /// Why it couldn't be opened (Windows: another program has it).
    pub error: Option<String>,
}

/// What the desktop app's MIDI port thread shares with the UI.
#[derive(Clone, Default)]
pub struct MidiPorts {
    /// Every MIDI input port on the computer, from the last scan.
    pub found: Arc<RwLock<Vec<PortInfo>>>,
    /// The ports the surface wants open (the port thread opens them at its next scan).
    pub wanted: Arc<RwLock<BTreeSet<String>>>,
}

impl MidiPorts {
    pub fn found(&self) -> Vec<PortInfo> {
        self.found.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn set_wanted(&self, wanted: BTreeSet<String>) {
        let mut w = self.wanted.write().unwrap_or_else(PoisonError::into_inner);
        if *w != wanted {
            *w = wanted;
        }
    }
}

/// The MIDI side of the surface host.
#[derive(Default)]
pub struct MidiHost {
    /// Raw messages from the ports the surface wants: (port, bytes).
    pub rx: Option<Receiver<(String, Vec<u8>)>>,
    pub ports: MidiPorts,
    pub decoder: ls::midi::Decoder,
    /// The last control each port sent, for the editor (port, control id).
    pub last: Option<(String, String)>,
    /// Which faders and knobs with ends have taken over their value ([`ls::pickup`]).
    pub pickup: ls::pickup::Pickup,
}

/// At most this many messages are taken per frame (the rest wait for the next frame).
const MAX_PER_FRAME: usize = 4096;

/// Which ports the surface wants now.
fn wanted(app: &LccApp) -> BTreeSet<String> {
    let s = app.surface.settings();
    if !s.enabled {
        return BTreeSet::new();
    }
    app.surface.midi.ports.found().into_iter().map(|p| p.name).filter(|n| s.midi.wants_port(n)).collect()
}

/// Every frame: tell the port thread which ports to hold, and feed what they sent to the engine.
pub fn tick(app: &mut LccApp) {
    let want = wanted(app);
    app.surface.midi.ports.set_wanted(want);
    let Some(rx) = app.surface.midi.rx.take() else { return };
    let mut got = Vec::new();
    while got.len() < MAX_PER_FRAME
        && let Ok(m) = rx.try_recv()
    {
        got.push(m);
    }
    app.surface.midi.rx = Some(rx);
    for (port, bytes) in got {
        feed(app, &port, &bytes);
    }
}

/// One raw MIDI message from `port` into the surface engine. Returns how many effects it made.
pub fn feed(app: &mut LccApp, port: &str, bytes: &[u8]) -> usize {
    if !app.surface.settings().enabled || !app.surface.settings().midi.enabled {
        return 0;
    }
    let settings = app.surface.settings().midi.clone();
    let Some((control, input)) = app.surface.midi.decoder.decode(bytes, &settings) else { return 0 };
    let learning = app.surface.runtime.learning();
    app.surface.midi.last = Some((port.to_string(), control.clone()));
    // a control touched while Settings ▸ Controls learns is remembered, with how it seems to send
    if learning {
        remember(app, &control);
    }
    let now_ms = app.surface.now() * 1000.0;
    let effects = app.surface.runtime.input(input, now_ms);
    let n = effects.len();
    crate::surface::run_effects(app, effects);
    n
}

/// Add `control` to the MIDI controls Settings ▸ Controls lists, with the mode its messages
/// suggest (a control already listed keeps its settings).
pub fn remember(app: &mut LccApp, control: &str) {
    if app.surface.settings().midi.controls.contains_key(control) || app.surface.settings().midi.controls.len() >= ls::midi::MAX_CONTROLS {
        return;
    }
    let mode = app.surface.midi.decoder.guessed(control).unwrap_or_default();
    app.surface.runtime.settings_mut().midi.controls.insert(control.to_string(), ls::midi::MidiControl { mode, name: String::new() });
    app.surface.changed();
}

/// `surface.midiInput {port?, bytes: [..]}`: one raw MIDI message, as if a controller on `port`
/// sent it (tests and scripts drive MIDI surfaces with it; no hardware needed).
pub fn input_command(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let port = p.get("port").and_then(Value::as_str).map(ls::protocol::clean).unwrap_or_else(|| "script".into());
    let list = p.get("bytes").and_then(Value::as_array).ok_or("surface.midiInput: give `bytes: [status, data1, data2]`")?;
    if list.is_empty() || list.len() > 3 {
        return Err("surface.midiInput: a message is 1 to 3 bytes".into());
    }
    let bytes: Vec<u8> = list
        .iter()
        .map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
        .collect::<Option<Vec<u8>>>()
        .ok_or("surface.midiInput: bytes are numbers 0-255")?;
    let effects = feed(app, &port, &bytes);
    let control = ls::midi::parse(&bytes).map(ls::midi::control_id);
    Ok(json!({"control": control, "effects": effects}))
}

/// `surface.midi`: the MIDI ports found, which are used, and the controls known.
pub fn state(app: &LccApp) -> Value {
    let s = &app.surface.settings().midi;
    let ports: Vec<Value> = app
        .surface
        .midi
        .ports
        .found()
        .into_iter()
        .map(|p| json!({"name": p.name, "use": s.wants_port(&p.name), "open": p.open, "error": p.error}))
        .collect();
    json!({
        "enabled": s.enabled,
        "pickup": s.pickup,
        "ports": ports,
        "controls": s.controls,
        "last": app.surface.midi.last.as_ref().map(|(port, control)| json!({"port": port, "control": control})),
    })
}

/// `surface.midiPort {port, use}`: use a port or leave it to other programs.
pub fn port_command(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let port = p.get("port").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).ok_or("surface.midiPort: give `port`")?;
    let on = p.get("use").and_then(Value::as_bool).ok_or("surface.midiPort: give `use: true|false`")?;
    let s = app.surface.runtime.settings_mut();
    if !s.midi.ports.contains_key(port) && s.midi.ports.len() >= ls::midi::MAX_PORTS {
        return Err("surface.midiPort: too many ports remembered; forget one first".into());
    }
    s.midi.ports.insert(port.to_string(), on);
    app.surface.changed();
    Ok(state(app))
}

/// `surface.midiPickup {on}`: faders and knobs with ends take over a value once they reach it
/// (on), or set it from wherever they are (off).
pub fn pickup_command(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let on = p.get("on").and_then(Value::as_bool).ok_or("surface.midiPickup: give `on: true|false`")?;
    app.surface.runtime.settings_mut().midi.pickup = on;
    app.surface.midi.pickup.clear();
    app.surface.changed();
    Ok(state(app))
}

/// `surface.midiControl {control, mode?, name?, forget?}`: how a MIDI control sends, its name, or
/// forget it.
pub fn control_command(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let control = p.get("control").and_then(Value::as_str).ok_or("surface.midiControl: give `control`")?;
    if ls::midi::parse_id(control).is_none() {
        return Err(format!(
            "surface.midiControl: `{}` is not a MIDI control (midi.cc.<channel>.<number>, midi.note.…, midi.pb.<channel>)",
            ls::protocol::clean(control)
        ));
    }
    let s = app.surface.runtime.settings_mut();
    if p.get("forget").and_then(Value::as_bool) == Some(true) {
        s.midi.controls.remove(control);
    } else {
        if !s.midi.controls.contains_key(control) && s.midi.controls.len() >= ls::midi::MAX_CONTROLS {
            return Err("surface.midiControl: too many MIDI controls; forget one first".into());
        }
        let c = s.midi.controls.entry(control.to_string()).or_default();
        if let Some(m) = p.get("mode") {
            c.mode = serde_json::from_value(m.clone())
                .map_err(|_| "surface.midiControl: `mode` is absolute, signMagnitude, twosComplement, offset or button")?;
        }
        if let Some(n) = p.get("name").and_then(Value::as_str) {
            c.name = n.trim().chars().take(40).collect();
        }
    }
    app.surface.changed();
    Ok(state(app))
}

impl LccApp {
    /// MIDI controllers as a control surface: `rx` brings raw messages from the ports in
    /// `ports.wanted`; the port thread keeps `ports.found` current.
    pub fn with_midi_surface(mut self, rx: Receiver<(String, Vec<u8>)>, ports: MidiPorts) -> Self {
        self.surface.midi.rx = Some(rx);
        self.surface.midi.ports = ports;
        self
    }
}

#[cfg(test)]
#[path = "tests_surface_midi.rs"]
mod tests;
