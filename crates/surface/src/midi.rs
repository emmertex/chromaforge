//! MIDI controllers as a control surface.
//!
//! A MIDI controller is one more device of the surface engine: its knobs, faders and buttons get
//! control ids from the messages they send, and what each does lives in the same profiles, pages
//! and contexts as the MX Creative Console's and the Loupedeck+'s. This module turns raw MIDI bytes
//! into surface [`Input`]s; the port handling lives in the desktop app (`apps/app/src/midi.rs`),
//! the editor in Settings ▸ Controls ▸ MIDI controllers (`docs/control-surfaces.md` → MIDI).
//!
//! Control ids (channels 1–16, numbers 0–127):
//! - `midi.cc.<channel>.<number>`: a control change. How it is read is its [`CcMode`]: an absolute
//!   knob or fader (its position sets the value), one of the three relative encodings (it turns
//!   by ticks), or a button (127 = down, 0 = up).
//! - `midi.note.<channel>.<number>`: a key or button (Note On = down, Note Off or velocity 0 = up).
//! - `midi.pb.<channel>`: pitch bend, a 14-bit fader (Mackie-style motor faders).
//! - `midi.nrpn.<channel>.<parameter>`: an NRPN control (parameter 0–16383), a 14-bit knob or
//!   fader: CC 99 and 98 pick the parameter, CC 6 and 38 send its value's high and low 7 bits;
//!   CC 96 and 97 (data increment and decrement) turn it. A controller that sends only CC 6 is
//!   read as 7 bits. While a channel has a parameter picked, CC 6, 38, 96 and 97 belong to it.
//!
//! The feature set (encodings, learn, guessing how a control sends) follows what MIDI2LR offers
//! Lightroom users (<https://github.com/rsjaffe/MIDI2LR>, GPL-3.0, read as a reference for
//! behaviour; no code from it).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::runtime::Input;

/// A MIDI message a surface uses. Channels are 0-based here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message {
    ControlChange {
        channel: u8,
        cc: u8,
        value: u8,
    },
    /// Note On (velocity > 0) is a press; Note Off and Note On with velocity 0 are releases.
    Note {
        channel: u8,
        note: u8,
        velocity: u8,
    },
    /// 14 bits, 0..16383.
    PitchBend {
        channel: u8,
        value: u16,
    },
}

/// Parse one raw MIDI message; `None` for what surfaces don't use (clock, SysEx, aftertouch…) or
/// anything malformed.
pub fn parse(bytes: &[u8]) -> Option<Message> {
    let status = *bytes.first()?;
    let a = *bytes.get(1)?;
    let b = *bytes.get(2)?;
    // data bytes have the top bit clear
    if a > 127 || b > 127 {
        return None;
    }
    let channel = status & 0x0F;
    match status & 0xF0 {
        0xB0 => Some(Message::ControlChange { channel, cc: a, value: b }),
        0xE0 => Some(Message::PitchBend { channel, value: u16::from(a) | (u16::from(b) << 7) }),
        0x90 => Some(Message::Note { channel, note: a, velocity: b }),
        0x80 => Some(Message::Note { channel, note: a, velocity: 0 }),
        _ => None,
    }
}

/// The control id of the control that sent `msg`.
pub fn control_id(msg: Message) -> String {
    match msg {
        Message::ControlChange { channel, cc, .. } => format!("midi.cc.{}.{cc}", u16::from(channel) + 1),
        Message::Note { channel, note, .. } => format!("midi.note.{}.{note}", u16::from(channel) + 1),
        Message::PitchBend { channel, .. } => format!("midi.pb.{}", u16::from(channel) + 1),
    }
}

/// Is `id` a MIDI control id?
pub fn is_midi(id: &str) -> bool {
    id.starts_with("midi.")
}

/// The highest NRPN parameter number (14 bits).
pub const NRPN_MAX: u16 = 16383;

/// A MIDI control id's parts: (kind `cc` / `note` / `pb` / `nrpn`, channel 1–16, number: 0–127,
/// 0–16383 for NRPN, none for pitch bend). `None` for an id that isn't one.
pub fn parse_id(id: &str) -> Option<(&str, u8, Option<u16>)> {
    let rest = id.strip_prefix("midi.")?;
    let mut parts = rest.split('.');
    let kind = parts.next()?;
    // one way to write each id: digits only, no leading zero
    let plain = |s: &str| (s == "0" || s.starts_with(|c: char| ('1'..='9').contains(&c))).then(|| s.parse::<u16>().ok()).flatten();
    let channel = u8::try_from(plain(parts.next()?)?).ok().filter(|c| (1..=16).contains(c))?;
    let number = match kind {
        "cc" | "note" => Some(plain(parts.next()?).filter(|n| *n <= 127)?),
        "nrpn" => Some(plain(parts.next()?).filter(|n| *n <= NRPN_MAX)?),
        "pb" => None,
        _ => return None,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((kind, channel, number))
}

/// A short English name for a MIDI control (`CC 16 · ch 1`, `Note 46 · ch 1`, `Pitch bend · ch 3`).
pub fn describe(id: &str) -> String {
    match parse_id(id) {
        Some(("cc", ch, Some(n))) => format!("CC {n} · ch {ch}"),
        Some(("note", ch, Some(n))) => format!("Note {n} · ch {ch}"),
        Some(("pb", ch, _)) => format!("Pitch bend · ch {ch}"),
        Some(("nrpn", ch, Some(n))) => format!("NRPN {n} · ch {ch}"),
        _ => id.to_string(),
    }
}

/// How a control-change control sends its movement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CcMode {
    /// A knob or fader with ends: 0–127 is its position, spread over the value's range.
    #[default]
    Absolute,
    /// An endless encoder: 1–63 clockwise, 65–127 counter-clockwise by `value − 64` (Mackie
    /// Control; MIDI2LR's "sign magnitude").
    SignMagnitude,
    /// An endless encoder: 1–63 clockwise, 65–127 counter-clockwise by `128 − value` (MIDI2LR's
    /// "two's complement").
    TwosComplement,
    /// An endless encoder: 65–127 clockwise by `value − 64`, 1–63 counter-clockwise by
    /// `64 − value` (MIDI2LR's "binary offset").
    Offset,
    /// A button: a non-zero value is down, 0 is up.
    Button,
}

impl CcMode {
    pub const ALL: [CcMode; 5] = [CcMode::Absolute, CcMode::SignMagnitude, CcMode::TwosComplement, CcMode::Offset, CcMode::Button];

    /// English label for the editor.
    pub fn label(self) -> &'static str {
        match self {
            CcMode::Absolute => "Knob or fader with ends",
            CcMode::SignMagnitude => "Endless knob",
            CcMode::TwosComplement => "Endless knob (second kind)",
            CcMode::Offset => "Endless knob (third kind)",
            CcMode::Button => "Button",
        }
    }

    /// Does this mode turn by ticks?
    pub fn relative(self) -> bool {
        matches!(self, CcMode::SignMagnitude | CcMode::TwosComplement | CcMode::Offset)
    }

    /// Signed ticks a relative value stands for (0 for an absolute or button mode, or no movement).
    pub fn ticks(self, value: u8) -> i32 {
        let v = i32::from(value.min(127));
        match self {
            CcMode::SignMagnitude => match v {
                1..=63 => v,
                65..=127 => -(v - 64),
                _ => 0,
            },
            CcMode::TwosComplement => match v {
                1..=63 => v,
                65..=127 => v - 128,
                _ => 0,
            },
            CcMode::Offset => v - 64,
            CcMode::Absolute | CcMode::Button => 0,
        }
    }
}

/// Guess how a control-change control sends from the values it sent so far (oldest first):
/// endless knobs send small steps around 0, 64 or 128, buttons only 0 and 127, anything else is a
/// knob or fader with ends. `None` with no values.
pub fn guess_mode(values: &[u8]) -> Option<CcMode> {
    if values.is_empty() {
        return None;
    }
    let all = |f: &dyn Fn(u8) -> bool| values.iter().all(|v| f(*v));
    let small_up = |v: u8| (1..=15).contains(&v);
    let small_down_twos = |v: u8| (113..=127).contains(&v);
    let around_64 = |v: u8| (49..=79).contains(&v) && v != 64;
    let small_down_sign = |v: u8| (65..=79).contains(&v);
    // a button's 127 / 0 (a single 127 reads as a turn back of two's complement first)
    if values.len() > 1 && all(&|v| v == 0 || v == 127) && values.contains(&0) {
        return Some(CcMode::Button);
    }
    if all(&|v| small_up(v) || small_down_twos(v)) {
        return Some(CcMode::TwosComplement);
    }
    if all(&around_64) {
        return Some(CcMode::Offset);
    }
    if all(&|v| small_up(v) || small_down_sign(v)) {
        return Some(CcMode::SignMagnitude);
    }
    Some(CcMode::Absolute)
}

/// One MIDI control's own settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MidiControl {
    /// How a control change sends (ignored for notes and pitch bend).
    pub mode: CcMode,
    /// The name the user gave it (`Knob 1`); empty: its MIDI name.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Where in the value's range (0…1) the control's bottom puts the value (a fader or knob with
    /// ends, pitch bend, NRPN). With `to`, a fader covers part of the range, for finer steps; `from`
    /// above `to` turns it round.
    #[serde(skip_serializing_if = "is_zero")]
    pub from: f64,
    /// Where the control's top puts the value.
    #[serde(skip_serializing_if = "is_one")]
    pub to: f64,
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

fn is_one(v: &f64) -> bool {
    *v == 1.0
}

impl Default for MidiControl {
    fn default() -> Self {
        MidiControl { mode: CcMode::default(), name: String::new(), from: 0.0, to: 1.0 }
    }
}

/// The least part of the range a control may cover (1 %).
pub const MIN_SPAN: f64 = 0.01;

/// Whether a range from `from` to `to` is at least [`MIN_SPAN`] wide (0.20 to 0.21 comes out a hair under).
pub fn wide_enough(from: f64, to: f64) -> bool {
    (to - from).abs() >= MIN_SPAN - 1e-9
}

impl MidiControl {
    /// The range it covers, made safe (finite, within 0…1, at least [`MIN_SPAN`] wide; the whole
    /// range otherwise).
    pub fn range(&self) -> (f64, f64) {
        let ok = |v: f64| v.is_finite() && (0.0..=1.0).contains(&v);
        // (the slack: 0.21 - 0.20 comes out a hair under 0.01)
        if ok(self.from) && ok(self.to) && wide_enough(self.from, self.to) { (self.from, self.to) } else { (0.0, 1.0) }
    }

    /// Where in the value's range the control at `position` (0…1) puts it.
    pub fn to_value(&self, position: f64) -> f64 {
        let (from, to) = self.range();
        let p = if position.is_finite() { position.clamp(0.0, 1.0) } else { 0.0 };
        from + p * (to - from)
    }

    /// Where the control stands for a value at `place` (0…1) in its range: the near end when the
    /// value is outside the part it covers.
    pub fn to_control(&self, place: f64) -> f64 {
        let (from, to) = self.range();
        let p = if place.is_finite() { (place - from) / (to - from) } else { 0.0 };
        p.clamp(0.0, 1.0)
    }

    /// The part of the range the control reaches: `place` held to it.
    pub fn reach(&self, place: f64) -> f64 {
        self.to_value(self.to_control(place))
    }
}

/// MIDI controllers in `control-surfaces.json` (`midi`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MidiSettings {
    /// MIDI controllers drive the app (with control surfaces on). On by default.
    pub enabled: bool,
    /// Faders and knobs with ends take over a value once they reach it ([`crate::pickup`]). On by
    /// default.
    pub pickup: bool,
    /// Values go back to the controller: motor faders move, knob rings and button lights show
    /// the photo's values ([`crate::feedback`]). On by default.
    pub feedback: bool,
    /// Port name → use it. A port not listed is used when it is a controller with a built-in
    /// layout, and is left to other programs otherwise (Windows lets one program at a time
    /// open a MIDI port).
    pub ports: BTreeMap<String, bool>,
    /// Control id → its settings (how it sends, its name). Controls touched in Settings ▸ Controls
    /// are added with the mode guessed from what they sent.
    pub controls: BTreeMap<String, MidiControl>,
    /// The built-in layouts already added to the profile ([`crate::midi_layouts`]): a layout is
    /// added once, the first time its controller shows up.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub layouts: BTreeSet<String>,
}

impl Default for MidiSettings {
    fn default() -> Self {
        MidiSettings { enabled: true, pickup: true, feedback: true, ports: BTreeMap::new(), controls: BTreeMap::new(), layouts: BTreeSet::new() }
    }
}

/// At most this many controls are kept (a runaway device can't grow the settings file).
pub const MAX_CONTROLS: usize = 512;
/// At most this many ports are remembered.
pub const MAX_PORTS: usize = 64;

impl MidiSettings {
    /// Whether to open `port`: the user's choice, else whether it's a controller we know.
    pub fn wants_port(&self, port: &str) -> bool {
        self.enabled && self.ports.get(port).copied().unwrap_or_else(|| known_port(port))
    }

    /// Clamp what a file may hold.
    pub fn sanitize(&mut self) {
        self.controls.retain(|id, _| parse_id(id).is_some());
        while self.controls.len() > MAX_CONTROLS {
            if self.controls.pop_last().is_none() {
                break;
            }
        }
        for c in self.controls.values_mut() {
            c.name = c.name.chars().take(40).collect();
            (c.from, c.to) = c.range();
        }
        self.ports.retain(|name, _| !name.trim().is_empty() && name.chars().count() <= 200);
        while self.ports.len() > MAX_PORTS {
            if self.ports.pop_last().is_none() {
                break;
            }
        }
        self.layouts.retain(|id| crate::midi_layouts::by_id(id).is_some());
    }

    /// The editor's name of a control: the user's, else its MIDI name.
    pub fn name_of(&self, id: &str) -> String {
        match self.controls.get(id) {
            Some(c) if !c.name.is_empty() => c.name.clone(),
            _ => describe(id),
        }
    }
}

/// A port name that belongs to a controller with a built-in layout (opened without asking).
pub fn known_port(port: &str) -> bool {
    crate::midi_layouts::for_port(port).is_some()
}

/// How many recent values of a control are kept to guess its mode.
const HISTORY: usize = 8;

/// Picks NRPN parameters: CC 99 (high 7 bits) and CC 98 (low 7 bits).
const NRPN_PICK_HIGH: u8 = 99;
const NRPN_PICK_LOW: u8 = 98;
/// An NRPN value: CC 6 (high 7 bits) and CC 38 (low 7 bits).
const DATA_HIGH: u8 = 6;
const DATA_LOW: u8 = 38;
/// Data increment and decrement.
const DATA_UP: u8 = 96;
const DATA_DOWN: u8 = 97;
/// Picks a registered parameter (RPN): the data entry that follows is no longer an NRPN's.
const RPN_PICK: [u8; 2] = [100, 101];

/// One channel's NRPN state.
#[derive(Clone, Copy, Debug, Default)]
struct Nrpn {
    high: Option<u8>,
    low: Option<u8>,
    /// The last value's high and low 7 bits.
    data_high: Option<u8>,
    data_low: u8,
    /// The controller sends CC 38: values are 14 bits.
    fine: bool,
}

impl Nrpn {
    /// The parameter picked, unless it is the null parameter (127, 127) or half picked.
    fn parameter(&self) -> Option<u16> {
        let (h, l) = (self.high?, self.low?);
        if (h, l) == (127, 127) { None } else { Some((u16::from(h) << 7) | u16::from(l)) }
    }

    /// Where the value stands (0…1).
    fn position(&self) -> Option<f64> {
        let high = self.data_high?;
        Some(if self.fine { f64::from((u16::from(high) << 7) | u16::from(self.data_low)) / f64::from(NRPN_MAX) } else { f64::from(high) / 127.0 })
    }
}

/// The messages that set NRPN `parameter` on channel `channel` (0-based) to `position` (0…1): pick
/// the parameter, then its value's high and low 7 bits (four control changes, 12 bytes).
pub fn nrpn_message(channel: u8, parameter: u16, position: f64) -> Option<Vec<u8>> {
    if channel > 15 || parameter > NRPN_MAX {
        return None;
    }
    let p = if position.is_finite() { position.clamp(0.0, 1.0) } else { 0.0 };
    let v = (p * f64::from(NRPN_MAX)).round() as u16;
    let seven = |n: u16| (n & 0x7F) as u8;
    let cc = 0xB0 | channel;
    Some(vec![cc, NRPN_PICK_HIGH, seven(parameter >> 7), cc, NRPN_PICK_LOW, seven(parameter), cc, DATA_HIGH, seven(v >> 7), cc, DATA_LOW, seven(v)])
}

/// Raw MIDI in, surface input out. Keeps what it needs between messages: the recent values of
/// controls whose mode isn't set (to guess it), each port's and channel's NRPN parameter, and
/// which pitch bend faders use their low 7 bits.
#[derive(Debug, Default)]
pub struct Decoder {
    history: BTreeMap<String, Vec<u8>>,
    /// Controls seen to be a button or to have ends: the guess stays, also once the values that
    /// showed it have left the history.
    settled: BTreeMap<String, CcMode>,
    /// (Port, channel 0–15) → its NRPN state.
    nrpn: BTreeMap<(String, u8), Nrpn>,
    /// (Port, channel) of the pitch bends that have sent low bits: 14 bits.
    fine_bends: BTreeSet<(String, u8)>,
}

/// At most this many (port, channel) states are kept.
const MAX_PORT_STATES: usize = MAX_PORTS * 16;

impl Decoder {
    /// What a control change of a control with no mode set probably is, from what it sent.
    pub fn guessed(&self, id: &str) -> Option<CcMode> {
        self.settled.get(id).copied().or_else(|| self.history.get(id).and_then(|h| guess_mode(h)))
    }

    /// Whether the guess for `id` has settled (it was seen to be a button or to have ends).
    pub fn is_settled(&self, id: &str) -> bool {
        self.settled.contains_key(id)
    }

    /// Forget what `port` picked and showed (it closed).
    pub fn forget_port(&mut self, port: &str) {
        self.nrpn.retain(|(p, _), _| p != port);
        self.fine_bends.retain(|(p, _)| p != port);
    }

    /// Keep one more value of a control with no mode set, and its guess.
    fn note_value(&mut self, control: &str, value: u8) {
        // bounded: a device sweeping every CC can't grow this without end
        if self.history.len() >= MAX_CONTROLS && !self.history.contains_key(control) {
            self.history.clear();
            self.settled.clear();
        }
        let h = self.history.entry(control.to_string()).or_default();
        h.push(value);
        if h.len() > HISTORY {
            h.remove(0);
        }
        // an endless knob sends small steps: a button's 127 and 0, or several different values
        // no step has, are not one, however the control moves later
        let mut far: Vec<u8> = h.iter().copied().filter(|v| matches!(v, 16..=48 | 80..=112)).collect();
        far.sort_unstable();
        far.dedup();
        match guess_mode(h) {
            Some(m @ CcMode::Button) => _ = self.settled.insert(control.to_string(), m),
            Some(m @ CcMode::Absolute) if far.len() >= 3 => _ = self.settled.insert(control.to_string(), m),
            _ => {}
        }
    }

    /// An NRPN message's input: `None` when the control change isn't NRPN (it is then an
    /// ordinary control), `Some(None)` when it is NRPN but moves nothing yet.
    fn nrpn(&mut self, port: &str, channel: u8, cc: u8, value: u8) -> Option<Option<(String, Input)>> {
        let key = (port.to_string(), channel);
        if RPN_PICK.contains(&cc) {
            self.nrpn.remove(&key);
            return None;
        }
        let picked = self.nrpn.get(&key).and_then(Nrpn::parameter);
        let state = match cc {
            NRPN_PICK_HIGH | NRPN_PICK_LOW => {
                if self.nrpn.len() >= MAX_PORT_STATES && !self.nrpn.contains_key(&key) {
                    self.nrpn.clear();
                }
                self.nrpn.entry(key).or_default()
            }
            DATA_HIGH | DATA_LOW | DATA_UP | DATA_DOWN if picked.is_some() => self.nrpn.entry(key).or_default(),
            _ => return None,
        };
        let value = value.min(127);
        match cc {
            NRPN_PICK_HIGH | NRPN_PICK_LOW => {
                if cc == NRPN_PICK_HIGH {
                    state.high = Some(value);
                } else {
                    state.low = Some(value);
                }
                // a new parameter starts from its own value
                if state.parameter() != picked {
                    state.data_high = None;
                    state.data_low = 0;
                    state.fine = false;
                }
                return Some(None);
            }
            _ => {}
        }
        let Some(parameter) = picked else { return Some(None) };
        let control = format!("midi.nrpn.{}.{parameter}", u16::from(channel) + 1);
        let input = match cc {
            DATA_HIGH | DATA_LOW => {
                if cc == DATA_HIGH {
                    state.data_high = Some(value);
                } else {
                    state.fine = true;
                    state.data_low = value;
                }
                // the low bits before the high ones: wait for the high ones
                let Some(position) = state.position() else { return Some(None) };
                Input::Position { control: control.clone(), position }
            }
            // the data byte is how many steps (0 read as 1)
            _ => {
                let steps = i32::from(value.clamp(1, 63));
                Input::Turn { control: control.clone(), ticks: if cc == DATA_UP { steps } else { -steps } }
            }
        };
        Some(Some((control, input)))
    }

    /// The surface input `bytes` make, if any, with the control's id (one port's messages; see
    /// [`Decoder::decode_from`]).
    pub fn decode(&mut self, bytes: &[u8], settings: &MidiSettings) -> Option<(String, Input)> {
        self.decode_from("", bytes, settings)
    }

    /// The surface input `bytes` from `port` make, if any, with the control's id.
    pub fn decode_from(&mut self, port: &str, bytes: &[u8], settings: &MidiSettings) -> Option<(String, Input)> {
        let msg = parse(bytes)?;
        if let Message::ControlChange { channel, cc, value } = msg
            && let Some(nrpn) = self.nrpn(port, channel, cc, value)
        {
            let (control, input) = nrpn?;
            return Some(ranged(control, input, settings));
        }
        let control = control_id(msg);
        let input = match msg {
            Message::Note { velocity, .. } => {
                if velocity > 0 {
                    Input::Press { control: control.clone(), page: None }
                } else {
                    Input::Release { control: control.clone() }
                }
            }
            Message::PitchBend { channel, value } => {
                let value = value.min(16383);
                let key = (port.to_string(), channel);
                if value & 0x7F != 0 && self.fine_bends.len() < MAX_PORT_STATES {
                    self.fine_bends.insert(key.clone());
                }
                // a fader that only ever sends the high 7 bits (SMC-Mixer) reaches the top at 127
                let position = if self.fine_bends.contains(&key) { f64::from(value) / 16383.0 } else { f64::from(value >> 7) / 127.0 };
                Input::Position { control: control.clone(), position }
            }
            Message::ControlChange { value, .. } => {
                let mode = match settings.controls.get(&control) {
                    Some(c) => c.mode,
                    None => {
                        self.note_value(&control, value);
                        self.guessed(&control).unwrap_or_default()
                    }
                };
                match mode {
                    CcMode::Absolute => Input::Position { control: control.clone(), position: f64::from(value.min(127)) / 127.0 },
                    CcMode::Button => {
                        if value > 0 {
                            Input::Press { control: control.clone(), page: None }
                        } else {
                            Input::Release { control: control.clone() }
                        }
                    }
                    m => {
                        let ticks = m.ticks(value);
                        if ticks == 0 {
                            return None;
                        }
                        Input::Turn { control: control.clone(), ticks }
                    }
                }
            }
        };
        Some(ranged(control, input, settings))
    }
}

/// A control covering part of the value's range: where its position puts the value.
fn ranged(control: String, input: Input, settings: &MidiSettings) -> (String, Input) {
    let input = match (input, settings.controls.get(&control)) {
        (Input::Position { control: c, position }, Some(own)) => Input::Position { control: c, position: own.to_value(position) },
        (input, _) => input,
    };
    (control, input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_control_can_cover_part_of_the_range_or_turn_round() {
        let mut s = MidiSettings::default();
        s.controls.insert("midi.cc.1.7".into(), MidiControl { from: 0.25, to: 0.75, ..Default::default() });
        s.controls.insert("midi.pb.1".into(), MidiControl { from: 1.0, to: 0.0, ..Default::default() });
        let mut d = Decoder::default();
        let at = |d: &mut Decoder, b: &[u8]| match d.decode(b, &s) {
            Some((_, Input::Position { position, .. })) => position,
            other => panic!("{other:?}"),
        };
        assert_eq!(at(&mut d, &[0xB0, 7, 0]), 0.25);
        assert_eq!(at(&mut d, &[0xB0, 7, 127]), 0.75);
        assert_eq!(at(&mut d, &[0xE0, 0x7F, 0x7F]), 0.0, "turned round: the top is the bottom");
        let c = &s.controls["midi.cc.1.7"];
        assert_eq!(c.to_control(0.5), 0.5);
        assert_eq!(c.to_control(0.9), 1.0, "past the part it covers: the near end");
        assert_eq!(c.reach(0.1), 0.25);
        // unsafe ranges are the whole range
        for (from, to) in [(0.5, 0.5), (f64::NAN, 1.0), (-1.0, 0.5), (0.2, 7.0)] {
            assert_eq!(MidiControl { from, to, ..Default::default() }.range(), (0.0, 1.0), "{from} {to}");
        }
        let mut s = MidiSettings::default();
        s.controls.insert("midi.cc.1.1".into(), MidiControl { from: f64::INFINITY, to: 0.3, ..Default::default() });
        s.sanitize();
        assert_eq!((s.controls["midi.cc.1.1"].from, s.controls["midi.cc.1.1"].to), (0.0, 1.0));
        // the whole range isn't written to the file
        let json = serde_json::to_string(&MidiControl::default()).unwrap();
        assert!(!json.contains("from") && !json.contains("\"to\""), "{json}");
    }

    #[test]
    fn nrpn_knobs_send_14_bit_values() {
        let s = MidiSettings::default();
        let mut d = Decoder::default();
        // pick parameter 0x0102 = 258 on channel 2, then the value 0x2000 (the middle)
        assert_eq!(d.decode(&[0xB1, 99, 2], &s), None);
        assert_eq!(d.decode(&[0xB1, 98, 2], &s), None);
        let (id, input) = d.decode(&[0xB1, 6, 0x40], &s).unwrap();
        assert_eq!(id, "midi.nrpn.2.258");
        assert!(matches!(input, Input::Position { position, .. } if (position - 64.0 / 127.0).abs() < 1e-9), "7 bits until CC 38 is seen");
        let (_, input) = d.decode(&[0xB1, 38, 0], &s).unwrap();
        assert!(matches!(input, Input::Position { position, .. } if (position - 8192.0 / 16383.0).abs() < 1e-9));
        // from now on 14 bits; the top is the top
        d.decode(&[0xB1, 6, 0x7F], &s);
        let (_, input) = d.decode(&[0xB1, 38, 0x7F], &s).unwrap();
        assert!(matches!(input, Input::Position { position, .. } if position == 1.0));
        // data increment and decrement turn it
        assert!(matches!(d.decode(&[0xB1, 96, 0], &s), Some((_, Input::Turn { ticks: 1, .. }))));
        assert!(matches!(d.decode(&[0xB1, 97, 3], &s), Some((_, Input::Turn { ticks: -3, .. }))));
        // other channels keep their ordinary CC 6
        assert_eq!(d.decode(&[0xB0, 6, 10], &s).map(|(id, _)| id), Some("midi.cc.1.6".to_string()));
        // the null parameter lets CC 6 be a knob again
        d.decode(&[0xB1, 99, 127], &s);
        d.decode(&[0xB1, 98, 127], &s);
        assert_eq!(d.decode(&[0xB1, 6, 10], &s).map(|(id, _)| id), Some("midi.cc.2.6".to_string()));
    }

    #[test]
    fn a_new_nrpn_parameter_waits_for_its_own_value() {
        let s = MidiSettings::default();
        let mut d = Decoder::default();
        for b in [[0xB0, 99, 0], [0xB0, 98, 1], [0xB0, 6, 100]] {
            d.decode(&b, &s);
        }
        d.decode(&[0xB0, 98, 2], &s);
        // CC 38 alone: no value yet for parameter 2, and CC 38 is not taken as a knob either
        assert_eq!(d.decode(&[0xB0, 38, 5], &s), None);
        assert_eq!(d.decode(&[0xB0, 6, 0], &s).map(|(id, _)| id), Some("midi.nrpn.1.2".to_string()));
    }

    #[test]
    fn nrpn_ids_and_messages() {
        assert_eq!(parse_id("midi.nrpn.16.16383"), Some(("nrpn", 16, Some(16383))));
        assert_eq!(parse_id("midi.nrpn.1.16384"), None);
        assert_eq!(parse_id("midi.cc.1.128"), None);
        assert_eq!(describe("midi.nrpn.3.258"), "NRPN 258 · ch 3");
        assert_eq!(nrpn_message(1, 258, 1.0), Some(vec![0xB1, 99, 2, 0xB1, 98, 2, 0xB1, 6, 0x7F, 0xB1, 38, 0x7F]));
        assert_eq!(nrpn_message(0, 0, f64::NAN), Some(vec![0xB0, 99, 0, 0xB0, 98, 0, 0xB0, 6, 0, 0xB0, 38, 0]));
        assert_eq!(nrpn_message(16, 0, 0.5), None);
        assert_eq!(nrpn_message(0, 16384, 0.5), None);
    }

    #[test]
    fn parses_what_surfaces_use() {
        assert_eq!(parse(&[0xB0, 16, 65]), Some(Message::ControlChange { channel: 0, cc: 16, value: 65 }));
        assert_eq!(parse(&[0x92, 46, 127]), Some(Message::Note { channel: 2, note: 46, velocity: 127 }));
        assert_eq!(parse(&[0x92, 46, 0]), Some(Message::Note { channel: 2, note: 46, velocity: 0 }));
        assert_eq!(parse(&[0x82, 46, 64]), Some(Message::Note { channel: 2, note: 46, velocity: 0 }));
        assert_eq!(parse(&[0xE1, 0x7F, 0x7F]), Some(Message::PitchBend { channel: 1, value: 16383 }));
        // junk: short, a status byte as data, clock, SysEx
        for junk in [&[][..], &[0xB0], &[0xB0, 16], &[0xB0, 0x80, 1], &[0xF8, 0, 0], &[0xF0, 1, 2, 0xF7]] {
            assert_eq!(parse(junk), None, "{junk:02X?}");
        }
    }

    #[test]
    fn ids_round_trip() {
        for (bytes, id) in [(&[0xB0u8, 16, 1][..], "midi.cc.1.16"), (&[0x9F, 0, 1], "midi.note.16.0"), (&[0xE2, 0, 0], "midi.pb.3")] {
            let got = control_id(parse(bytes).unwrap());
            assert_eq!(got, id);
            assert!(parse_id(&got).is_some());
        }
        for bad in ["midi.cc.0.1", "midi.cc.17.1", "midi.cc.1.128", "midi.cc.1", "midi.pb.1.2", "midi.x.1.1", "key.1", "midi.note.1.1.1"] {
            assert_eq!(parse_id(bad), None, "{bad}");
        }
        assert_eq!(describe("midi.cc.1.16"), "CC 16 · ch 1");
    }

    #[test]
    fn relative_encodings() {
        assert_eq!((CcMode::SignMagnitude.ticks(1), CcMode::SignMagnitude.ticks(65), CcMode::SignMagnitude.ticks(67)), (1, -1, -3));
        assert_eq!((CcMode::TwosComplement.ticks(1), CcMode::TwosComplement.ticks(127), CcMode::TwosComplement.ticks(125)), (1, -1, -3));
        assert_eq!((CcMode::Offset.ticks(65), CcMode::Offset.ticks(63), CcMode::Offset.ticks(64)), (1, -1, 0));
        assert_eq!(CcMode::Absolute.ticks(5), 0);
    }

    #[test]
    fn guesses_how_a_control_sends() {
        assert_eq!(guess_mode(&[]), None);
        assert_eq!(guess_mode(&[1, 1, 127, 126]), Some(CcMode::TwosComplement));
        assert_eq!(guess_mode(&[65, 66, 63, 62]), Some(CcMode::Offset));
        assert_eq!(guess_mode(&[1, 2, 65, 66, 1]), Some(CcMode::SignMagnitude));
        assert_eq!(guess_mode(&[127, 0, 127, 0]), Some(CcMode::Button));
        assert_eq!(guess_mode(&[30, 31, 33, 36, 40]), Some(CcMode::Absolute));
        assert_eq!(guess_mode(&[0, 1, 2, 3, 5, 9, 20]), Some(CcMode::Absolute));
    }

    #[test]
    fn decodes_into_surface_input() {
        let mut s = MidiSettings::default();
        let mut d = Decoder::default();
        // a note: press and release
        assert_eq!(d.decode(&[0x90, 46, 100], &s), Some(("midi.note.1.46".into(), Input::Press { control: "midi.note.1.46".into(), page: None })));
        assert_eq!(d.decode(&[0x80, 46, 0], &s), Some(("midi.note.1.46".into(), Input::Release { control: "midi.note.1.46".into() })));
        // a fader on pitch bend: its position
        assert_eq!(d.decode(&[0xE0, 0x7F, 0x7F], &s).map(|x| x.1), Some(Input::Position { control: "midi.pb.1".into(), position: 1.0 }));
        // a CC with its mode set
        s.controls.insert("midi.cc.1.16".into(), MidiControl { mode: CcMode::SignMagnitude, name: String::new(), ..Default::default() });
        assert_eq!(d.decode(&[0xB0, 16, 66], &s).map(|x| x.1), Some(Input::Turn { control: "midi.cc.1.16".into(), ticks: -2 }));
        assert_eq!(d.decode(&[0xB0, 16, 0], &s), None, "no movement");
        s.controls.insert("midi.cc.1.20".into(), MidiControl { mode: CcMode::Button, name: String::new(), ..Default::default() });
        assert!(matches!(d.decode(&[0xB0, 20, 127], &s), Some((_, Input::Press { .. }))));
        assert!(matches!(d.decode(&[0xB0, 20, 0], &s), Some((_, Input::Release { .. }))));
        // a CC with no mode set: guessed from what it sends
        assert!(matches!(d.decode(&[0xB0, 17, 1], &s), Some((_, Input::Turn { ticks: 1, .. }))));
        assert!(matches!(d.decode(&[0xB0, 17, 127], &s), Some((_, Input::Turn { ticks: -1, .. }))));
        assert_eq!(d.guessed("midi.cc.1.17"), Some(CcMode::TwosComplement));
        assert!(matches!(d.decode(&[0xB0, 18, 40], &s), Some((_, Input::Position { .. }))));
        // junk
        assert_eq!(d.decode(&[0xF8], &s), None);
    }

    #[test]
    fn decoder_history_stays_bounded() {
        let s = MidiSettings::default();
        let mut d = Decoder::default();
        for ch in 0..16u8 {
            for cc in 0..128u8 {
                for v in [1, 2, 3, 4, 5, 6, 7, 8, 9, 10] {
                    let _ = d.decode(&[0xB0 | ch, cc, v], &s);
                }
            }
        }
        assert!(d.history.len() <= MAX_CONTROLS);
        assert!(d.history.values().all(|h| h.len() <= HISTORY));
    }

    #[test]
    fn ports_are_used_by_choice() {
        let mut s = MidiSettings::default();
        assert!(!s.wants_port("Some Keyboard"), "an unknown port is left to other programs");
        s.ports.insert("Some Keyboard".into(), true);
        assert!(s.wants_port("Some Keyboard"));
        s.enabled = false;
        assert!(!s.wants_port("Some Keyboard"));
    }

    #[test]
    fn sanitize_drops_junk() {
        let mut s = MidiSettings::default();
        s.controls.insert("midi.cc.99.1".into(), MidiControl::default());
        s.controls.insert("midi.cc.1.1".into(), MidiControl { mode: CcMode::Offset, name: "x".repeat(100), ..Default::default() });
        s.ports.insert(" ".into(), true);
        s.sanitize();
        assert_eq!(s.controls.len(), 1);
        assert_eq!(s.controls["midi.cc.1.1"].name.chars().count(), 40);
        assert!(s.ports.is_empty());
    }

    #[test]
    fn an_nrpn_control_covers_only_its_part_of_the_range() {
        let mut s = MidiSettings::default();
        s.controls.insert("midi.nrpn.1.5".into(), MidiControl { from: 1.0, to: 0.0, ..Default::default() });
        let mut d = Decoder::default();
        d.decode(&[0xB0, 99, 0], &s);
        d.decode(&[0xB0, 98, 5], &s);
        let (_, input) = d.decode(&[0xB0, 6, 0x7F], &s).unwrap();
        assert_eq!(input, Input::Position { control: "midi.nrpn.1.5".into(), position: 0.0 }, "turned round: the top is the bottom");
    }

    #[test]
    fn a_7_bit_pitch_bend_fader_reaches_the_top() {
        let s = MidiSettings::default();
        let at = |d: &mut Decoder, b: &[u8]| match d.decode(b, &s) {
            Some((_, Input::Position { position, .. })) => position,
            other => panic!("{other:?}"),
        };
        let mut d = Decoder::default();
        assert_eq!(at(&mut d, &[0xE0, 0, 0]), 0.0);
        assert_eq!(at(&mut d, &[0xE0, 0, 127]), 1.0, "a fader that only sends the high 7 bits");
        // once the low bits are used, the fader is 14 bits, also where they happen to be 0
        let mut d = Decoder::default();
        at(&mut d, &[0xE0, 5, 10]);
        assert!((at(&mut d, &[0xE0, 0, 64]) - 8192.0 / 16383.0).abs() < 1e-12);
        assert!((at(&mut d, &[0xE0, 0, 127]) - 16256.0 / 16383.0).abs() < 1e-12);
    }

    #[test]
    fn a_range_of_exactly_one_percent_counts() {
        for (from, to) in [(0.20, 0.21), (0.21, 0.20), (0.99, 1.0), (0.57, 0.58)] {
            assert_eq!(MidiControl { from, to, ..Default::default() }.range(), (from, to));
        }
        assert_eq!(MidiControl { from: 0.20, to: 0.2099, ..Default::default() }.range(), (0.0, 1.0));
    }

    #[test]
    fn picking_an_rpn_lets_go_of_the_nrpn_parameter() {
        let s = MidiSettings::default();
        let mut d = Decoder::default();
        d.decode(&[0xB0, 99, 0], &s);
        d.decode(&[0xB0, 98, 5], &s);
        for pick in [[0xB0, 101, 0], [0xB0, 100, 0]] {
            d.decode(&pick, &s);
        }
        let id = d.decode(&[0xB0, 6, 2], &s).map(|(id, _)| id);
        assert_eq!(id.as_deref(), Some("midi.cc.1.6"), "RPN data entry leaves the NRPN control alone");
    }

    #[test]
    fn a_new_nrpn_parameter_takes_no_low_bits_from_the_last() {
        let s = MidiSettings::default();
        let mut d = Decoder::default();
        for b in [[0xB0, 99, 0], [0xB0, 98, 1], [0xB0, 6, 100], [0xB0, 38, 127], [0xB0, 98, 2]] {
            d.decode(&b, &s);
        }
        let (_, input) = d.decode(&[0xB0, 6, 127], &s).unwrap();
        assert_eq!(input, Input::Position { control: "midi.nrpn.1.2".into(), position: 1.0 });
    }

    #[test]
    fn two_ports_pick_their_own_nrpn_parameters() {
        let s = MidiSettings::default();
        let mut d = Decoder::default();
        for b in [[0xB0, 99, 0], [0xB0, 98, 1]] {
            d.decode_from("a", &b, &s);
        }
        assert_eq!(d.decode_from("b", &[0xB0, 6, 9], &s).map(|(id, _)| id).as_deref(), Some("midi.cc.1.6"));
        assert_eq!(d.decode_from("a", &[0xB0, 6, 9], &s).map(|(id, _)| id).as_deref(), Some("midi.nrpn.1.1"));
    }

    #[test]
    fn the_control_that_fills_the_history_is_still_read_as_it_sends() {
        let s = MidiSettings::default();
        let mut d = Decoder::default();
        let mut sent = 0;
        'fill: for ch in 0..16u8 {
            for cc in 10..90u8 {
                let _ = d.decode(&[0xB0 | ch, cc, 40], &s);
                sent += 1;
                if sent == MAX_CONTROLS {
                    break 'fill;
                }
            }
        }
        let got = d.decode(&[0xB0 | 15, 100, 127], &s).map(|(_, i)| i);
        assert!(matches!(got, Some(Input::Turn { ticks: -1, .. })), "read as its history says: {got:?}");
        assert_eq!(d.guessed("midi.cc.16.100"), Some(CcMode::TwosComplement));
    }

    #[test]
    fn a_fader_seen_to_have_ends_is_not_read_as_a_knob_again() {
        let s = MidiSettings::default();
        let mut d = Decoder::default();
        for v in [40u8, 32, 24] {
            d.decode(&[0xB0, 17, v], &s);
        }
        // moved through the bottom, where an endless knob's steps are
        for v in 1..=12u8 {
            let got = d.decode(&[0xB0, 17, v], &s).map(|(_, i)| i);
            assert!(matches!(got, Some(Input::Position { .. })), "{v}: {got:?}");
        }
    }

    #[test]
    fn ids_are_written_one_way() {
        for bad in ["midi.cc.01.7", "midi.cc.1.007", "midi.cc.+1.7", "midi.cc.1.+7", "midi.pb.01", "midi.nrpn.1.0005"] {
            assert_eq!(parse_id(bad), None, "{bad}");
        }
        assert_eq!(parse_id("midi.cc.1.0"), Some(("cc", 1, Some(0))));
    }
}
