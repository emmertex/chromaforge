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

/// A MIDI control id's parts: (kind `cc` / `note` / `pb`, channel 1–16, number). `None` for an id
/// that isn't one.
pub fn parse_id(id: &str) -> Option<(&str, u8, Option<u8>)> {
    let rest = id.strip_prefix("midi.")?;
    let mut parts = rest.split('.');
    let kind = parts.next()?;
    let channel: u8 = parts.next()?.parse().ok().filter(|c| (1..=16).contains(c))?;
    let number = match kind {
        "cc" | "note" => Some(parts.next()?.parse::<u8>().ok().filter(|n| *n <= 127)?),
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
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MidiControl {
    /// How a control change sends (ignored for notes and pitch bend).
    pub mode: CcMode,
    /// The name the user gave it (`Knob 1`); empty: its MIDI name.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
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

/// Raw MIDI in, surface input out. Keeps what it needs between messages: the recent values of
/// controls whose mode isn't set (to guess it), and which buttons are down.
#[derive(Debug, Default)]
pub struct Decoder {
    history: BTreeMap<String, Vec<u8>>,
}

impl Decoder {
    /// What a control change of a control with no mode set probably is, from what it sent.
    pub fn guessed(&self, id: &str) -> Option<CcMode> {
        self.history.get(id).and_then(|h| guess_mode(h))
    }

    /// The surface input `bytes` make, if any, with the control's id.
    pub fn decode(&mut self, bytes: &[u8], settings: &MidiSettings) -> Option<(String, Input)> {
        let msg = parse(bytes)?;
        let control = control_id(msg);
        let input = match msg {
            Message::Note { velocity, .. } => {
                if velocity > 0 {
                    Input::Press { control: control.clone(), page: None }
                } else {
                    Input::Release { control: control.clone() }
                }
            }
            Message::PitchBend { value, .. } => Input::Position { control: control.clone(), position: f64::from(value.min(16383)) / 16383.0 },
            Message::ControlChange { value, .. } => {
                let mode = match settings.controls.get(&control) {
                    Some(c) => c.mode,
                    None => {
                        let h = self.history.entry(control.clone()).or_default();
                        h.push(value);
                        if h.len() > HISTORY {
                            h.remove(0);
                        }
                        // bounded: a device sweeping every CC can't grow this without end
                        if self.history.len() > MAX_CONTROLS {
                            self.history.clear();
                        }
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
        Some((control, input))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        s.controls.insert("midi.cc.1.16".into(), MidiControl { mode: CcMode::SignMagnitude, name: String::new() });
        assert_eq!(d.decode(&[0xB0, 16, 66], &s).map(|x| x.1), Some(Input::Turn { control: "midi.cc.1.16".into(), ticks: -2 }));
        assert_eq!(d.decode(&[0xB0, 16, 0], &s), None, "no movement");
        s.controls.insert("midi.cc.1.20".into(), MidiControl { mode: CcMode::Button, name: String::new() });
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
        s.controls.insert("midi.cc.1.1".into(), MidiControl { mode: CcMode::Offset, name: "x".repeat(100) });
        s.ports.insert(" ".into(), true);
        s.sanitize();
        assert_eq!(s.controls.len(), 1);
        assert_eq!(s.controls["midi.cc.1.1"].name.chars().count(), 40);
        assert!(s.ports.is_empty());
    }
}
