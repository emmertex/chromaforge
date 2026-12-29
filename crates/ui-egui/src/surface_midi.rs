//! MIDI controllers as a control surface in the app: raw messages from the desktop app's port
//! thread go through [`lcc_surface::midi::Decoder`] into the surface engine, like a console's
//! input; Settings ▸ Controls ▸ MIDI controllers picks the ports and learns controls. A hand-written
//! `midi.toml` (`docs/midi.md`) still works and goes first: its messages never reach the surface.
//! Values go back out to the controller ([`lcc_surface::feedback`]): motor faders, rings and lights.
//! `docs/control-surfaces.md` → MIDI controllers.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{Receiver, Sender};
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
    /// Messages to the controllers: (port, bytes); the desktop app's output thread sends them.
    pub out: Option<Sender<(String, Vec<u8>)>>,
    /// What was sent back to each control ([`ls::feedback`]).
    pub feedback: ls::feedback::Feedback,
    /// The port each control last sent from (its feedback goes back there).
    pub port_of: BTreeMap<String, String>,
    /// Controls listed from a first guess of how they send: guessed again from what they go on sending, until the
    /// guess settles or the user sets the control.
    guessing: BTreeSet<String>,
    /// The ports held open at the last frame.
    held_open: BTreeSet<String>,
    /// When feedback last went out (ms), and the ports open then (a port that opens gets
    /// everything again).
    feedback_at: f64,
    open_ports: Vec<String>,
}

/// At most this many messages are taken per frame (the rest wait for the next frame).
const MAX_PER_FRAME: usize = 4096;
/// Feedback goes out at most this often (ms): 25 times a second follows a fader smoothly without
/// flooding a slow controller.
const FEEDBACK_MS: f64 = 40.0;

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
    add_layouts(app);
    let want = wanted(app);
    app.surface.midi.ports.set_wanted(want);
    let mut got = Vec::new();
    if let Some(rx) = app.surface.midi.rx.take() {
        while got.len() < MAX_PER_FRAME
            && let Ok(m) = rx.try_recv()
        {
            got.push(m);
        }
        app.surface.midi.rx = Some(rx);
    }
    for (port, bytes) in got {
        feed(app, &port, &bytes);
    }
    lost_ports(app);
    send_feedback(app);
}

/// A port that closed (unplugged, unticked, MIDI turned off) can't send the releases of what it holds.
fn lost_ports(app: &mut LccApp) {
    let open: BTreeSet<String> = app.surface.midi.ports.found().into_iter().filter(|p| p.open).map(|p| p.name).collect();
    for port in app.surface.midi.held_open.difference(&open) {
        app.surface.midi.decoder.forget_port(port);
        app.surface.let_go = true;
    }
    app.surface.midi.held_open = open;
}

/// A controller we know shows up for the first time: its built-in layout goes into the profile
/// (its controls named, and bound where nothing is bound yet), and a message says so.
fn add_layouts(app: &mut LccApp) {
    let s = app.surface.settings();
    if !s.enabled || !s.midi.enabled {
        return;
    }
    let new: Vec<ls::midi_layouts::MidiLayout> = app
        .surface
        .midi
        .ports
        .found()
        .iter()
        .filter(|p| s.midi.wants_port(&p.name))
        .filter_map(|p| ls::midi_layouts::for_port(&p.name))
        .filter(|l| !s.midi.layouts.contains(l.id))
        .collect();
    for layout in new {
        ls::midi_layouts::apply(app.surface.runtime.settings_mut(), &layout);
        app.surface.changed();
        app.surface.info = Some(crate::i18n::tr_format!("{name} is set up and ready to use.", name = layout.name));
    }
}

/// `surface.midiLayout {layout}`: add a built-in layout again (its controls' names, and bindings
/// for controls with nothing bound). `layout`: its id or name.
pub fn layout_command(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let want = p.get("layout").and_then(Value::as_str).ok_or("surface.midiLayout: give `layout` (behringer.xTouchMini)")?;
    let layout = ls::midi_layouts::layouts()
        .into_iter()
        .find(|l| l.id == want || l.name.eq_ignore_ascii_case(want))
        .ok_or_else(|| format!("surface.midiLayout: no built-in layout `{}`", ls::protocol::clean(want)))?;
    let added = ls::midi_layouts::apply(app.surface.runtime.settings_mut(), &layout);
    app.surface.changed();
    Ok(json!({"layout": layout.id, "added": added}))
}

/// What every MIDI control should show now: (control, message). The controls are those Settings
/// lists and those the profile binds; each shows its value's place or whether its toggle is on.
pub fn wanted_feedback(app: &LccApp) -> Vec<(String, Vec<u8>)> {
    let s = app.surface.settings();
    let Some(profile) = s.active_profile() else { return Vec::new() };
    let mut ids: BTreeSet<&String> = s.midi.controls.keys().collect();
    ids.extend(profile.base.keys().chain(profile.pages.iter().flat_map(|p| p.bindings.keys())).filter(|k| ls::midi::is_midi(k)));
    ids.into_iter()
        .take(ls::midi::MAX_CONTROLS)
        .filter_map(|id| {
            let binding = app.surface.runtime.binding(id, None)?;
            let mode = s.midi.controls.get(id).map(|c| c.mode).or_else(|| app.surface.midi.decoder.guessed(id)).unwrap_or_default();
            let show = match &binding {
                ls::Binding::Value { target } => {
                    let spec = ls::targets::target_spec(target)?;
                    let place = spec.position(crate::surface::value(app, target)?);
                    ls::feedback::Show::Position(s.midi.controls.get(id).map_or(place, |c| c.to_control(place)))
                }
                other => ls::feedback::Show::Lit(crate::surface::binding_state(app, other)?),
            };
            Some((id.clone(), ls::feedback::message(id, mode, show)?))
        })
        .collect()
}

/// Send the controllers what changed since the last time ([`ls::feedback::Feedback`]).
fn send_feedback(app: &mut LccApp) {
    let s = app.surface.settings();
    if !s.enabled || !s.midi.enabled || !s.midi.feedback || app.surface.midi.out.is_none() {
        return;
    }
    let now_ms = app.surface.now() * 1000.0;
    let since = now_ms - app.surface.midi.feedback_at;
    if (0.0..FEEDBACK_MS).contains(&since) {
        return;
    }
    app.surface.midi.feedback_at = now_ms;
    // a port that opened (plugged in again) gets everything again
    let open: Vec<String> = app.surface.midi.ports.found().into_iter().filter(|p| p.open).map(|p| p.name).collect();
    if open != app.surface.midi.open_ports {
        app.surface.midi.open_ports = open;
        app.surface.midi.feedback.reset();
    }
    let wanted = wanted_feedback(app);
    let changes = app.surface.midi.feedback.changes(wanted, now_ms);
    let all: Vec<String> = app.surface.midi.ports.wanted.read().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect();
    let Some(out) = app.surface.midi.out.clone() else { return };
    for (control, bytes) in changes {
        let ports = match app.surface.midi.port_of.get(&control) {
            Some(port) => std::slice::from_ref(port),
            None => all.as_slice(),
        };
        for port in ports {
            if out.send((port.clone(), bytes.clone())).is_err() {
                // the output thread is gone: stop sending
                app.surface.midi.out = None;
                return;
            }
        }
    }
}

/// One raw MIDI message from `port` into the surface engine. Returns how many effects it made.
pub fn feed(app: &mut LccApp, port: &str, bytes: &[u8]) -> usize {
    if !app.surface.settings().enabled || !app.surface.settings().midi.enabled {
        return 0;
    }
    let mut settings = app.surface.settings().midi.clone();
    // a control listed from a first guess is read as unlisted, so the decoder keeps guessing it
    let guessing = ls::midi::parse(bytes).map(ls::midi::control_id).filter(|c| app.surface.midi.guessing.contains(c));
    if let Some(c) = &guessing {
        settings.controls.remove(c);
    }
    let decoded = app.surface.midi.decoder.decode_from(port, bytes, &settings);
    if let Some(c) = &guessing {
        guess_again(app, c);
    }
    let Some((control, input)) = decoded else { return 0 };
    let learning = app.surface.runtime.learning();
    app.surface.midi.last = Some((port.to_string(), control.clone()));
    let now_ms = app.surface.now() * 1000.0;
    // the control in hand gets no feedback; its feedback goes back to the port it came from
    app.surface.midi.feedback.touched(&control, now_ms);
    if app.surface.midi.port_of.len() < ls::midi::MAX_CONTROLS || app.surface.midi.port_of.contains_key(&control) {
        app.surface.midi.port_of.insert(control.clone(), port.to_string());
    }
    // a control touched while Settings ▸ Controls learns is remembered, with how it seems to send
    if learning {
        remember(app, &control);
    }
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
    let guess = app.surface.midi.decoder.guessed(control);
    // (only control changes are guessed)
    if guess.is_some() && !app.surface.midi.decoder.is_settled(control) {
        app.surface.midi.guessing.insert(control.to_string());
    }
    let mode = guess.unwrap_or_default();
    app.surface
        .runtime
        .settings_mut()
        .midi
        .controls
        .insert(control.to_string(), ls::midi::MidiControl { mode, name: String::new(), ..Default::default() });
    app.surface.changed();
}

/// Take up the decoder's latest guess of how a listed control sends.
fn guess_again(app: &mut LccApp, control: &str) {
    let guess = app.surface.midi.decoder.guessed(control);
    let listed = app.surface.settings().midi.controls.get(control).map(|c| c.mode);
    if let (Some(mode), Some(listed)) = (guess, listed)
        && mode != listed
        && let Some(c) = app.surface.runtime.settings_mut().midi.controls.get_mut(control)
    {
        c.mode = mode;
        app.surface.changed();
    }
    if listed.is_none() || app.surface.midi.decoder.is_settled(control) {
        app.surface.midi.guessing.remove(control);
    }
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
        "feedback": s.feedback,
        "ports": ports,
        "controls": s.controls,
        "layouts": ls::midi_layouts::layouts().iter().map(|l| json!({"id": l.id, "name": l.name, "added": s.layouts.contains(l.id)})).collect::<Vec<_>>(),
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

/// `surface.midiFeedback {on}`: send values back to the controllers (motor faders, rings,
/// lights), or not.
pub fn feedback_command(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let on = p.get("on").and_then(Value::as_bool).ok_or("surface.midiFeedback: give `on: true|false`")?;
    app.surface.runtime.settings_mut().midi.feedback = on;
    app.surface.midi.feedback.reset();
    app.surface.changed();
    Ok(state(app))
}

/// `surface.midiControl {control, mode?, name?, from?, to?, forget?}`: how a MIDI control sends, its name, or
/// forget it.
pub fn control_command(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let control = p.get("control").and_then(Value::as_str).ok_or("surface.midiControl: give `control`")?;
    if ls::midi::parse_id(control).is_none() {
        return Err(format!(
            "surface.midiControl: `{}` is not a MIDI control (midi.cc.<channel>.<number>, midi.note.…, midi.pb.<channel>, midi.nrpn.<channel>.<parameter>)",
            ls::protocol::clean(control)
        ));
    }
    // what the user sets about how it sends is no longer guessed
    if ["mode", "from", "to", "forget"].iter().any(|k| p.get(k).is_some()) {
        app.surface.midi.guessing.remove(control);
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
        let share = |key: &str| -> Result<Option<f64>, String> {
            match p.get(key) {
                None => Ok(None),
                Some(v) => v
                    .as_f64()
                    .filter(|v| (0.0..=1.0).contains(v))
                    .map(Some)
                    .ok_or_else(|| format!("surface.midiControl: `{key}` is a share of the value's range, 0 to 1")),
            }
        };
        let (from, to) = (share("from")?.unwrap_or(c.from), share("to")?.unwrap_or(c.to));
        if !ls::midi::wide_enough(from, to) {
            return Err("surface.midiControl: `from` and `to` must be at least 0.01 apart".into());
        }
        (c.from, c.to) = (from, to);
    }
    app.surface.changed();
    Ok(state(app))
}

impl LccApp {
    /// MIDI controllers as a control surface: `rx` brings raw messages from the ports in
    /// `ports.wanted`; the port thread keeps `ports.found` current.
    /// MIDI controllers as a surface: what the ports send (`rx`), the ports, and where messages
    /// to the controllers go (`out`: the output thread).
    pub fn with_midi_surface(mut self, rx: Receiver<(String, Vec<u8>)>, ports: MidiPorts, out: Sender<(String, Vec<u8>)>) -> Self {
        self.surface.midi.rx = Some(rx);
        self.surface.midi.ports = ports;
        self.surface.midi.out = Some(out);
        self
    }
}

#[cfg(test)]
#[path = "tests_surface_midi.rs"]
mod tests;
