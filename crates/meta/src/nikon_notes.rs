#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
//! The per-frame settings and readings a Nikon body records in its maker note, shown in the Info panel.
//!
//! Each value is kept as the camera recorded it (a code stays a code until it is put into the camera's own words for
//! display) and nothing is derived from it.
//!
//! | Tag | Layout | Field |
//! |---|---|---|
//! | `0x0023` PictureControlData | four-digit version; the name is 20 bytes of text at 4 (`01xx`, `02xx`) or 8 (`03xx`) | `picture_control` |
//! | `0x0022` ActiveD-Lighting | int16u code | `active_d_lighting` |
//! | `0x00b9` AFTune | byte 0 = mode, byte 2 = int8s adjustment | `af_fine_tune`, `af_fine_tune_adjust` |
//! | `0x0024` WorldTime | int16s minutes from UTC, then one byte of daylight saving | `time_zone_minutes`, `daylight_saving` |
//! | `0x0089` ShootingMode | int16u of bits | `shooting_mode` |
//! | `0x0056` | int16u at 4: the same for every frame of a burst, 0 outside one | `burst_group` |
//! | `0x0098` LensData | see [`focus_distance`] | `focus_distance_m` |
//! | `0x0091` ShotInfo | see [`orientation`] | `roll_degrees`, `pitch_degrees` |
//!
//! Tag identities, layouts, the code names and which block a body keeps what in are from `Image/ExifTool/Nikon.pm` of
//! ExifTool 13.44 (Copyright 2003-2025 Phil Harvey; GPL-1.0-or-later or the Artistic License, used here under the GPL;
//! see `NOTICE`). The cipher is [`crate::nikon`]'s.

use crate::nikon::{decrypt, serial_key};
use lcc_tiff::{ByteOrder, Ifd};
use serde::{Deserialize, Serialize};

const ACTIVE_D_LIGHTING: u16 = 0x0022;
const PICTURE_CONTROL: u16 = 0x0023;
const WORLD_TIME: u16 = 0x0024;
const SHUTTER_MODE: u16 = 0x0034;
const BURST_INFO: u16 = 0x0056;
const SHOOTING_MODE: u16 = 0x0089;
const SHOT_INFO: u16 = 0x0091;
const LENS_DATA: u16 = 0x0098;
const AF_TUNE: u16 = 0x00b9;

/// ShutterMode of the high-rate silent modes (C30, C60, C120), whose orientation record ExifTool calls not valid.
const HIGH_RATE_SHUTTER: u64 = 96;

/// What a Nikon body recorded about one frame. A field is empty when the file doesn't record it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CameraNotes {
    /// The Picture Control's name, as stored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture_control: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_d_lighting: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub af_fine_tune: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub af_fine_tune_adjust: Option<i8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_zone_minutes: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daylight_saving: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shooting_mode: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub burst_group: Option<u16>,
    /// Metres. Approximate on many lenses, the camera makers' own word on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_distance_m: Option<f64>,
    /// Degrees of clockwise roll, -180 to 180.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roll_degrees: Option<f64>,
    /// Degrees of upward tilt, -180 to 180.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pitch_degrees: Option<f64>,
}

impl CameraNotes {
    /// Active D-Lighting in the camera's words; an unlisted code by number.
    pub fn active_d_lighting_text(&self) -> Option<String> {
        let v = self.active_d_lighting?;
        Some(
            match v {
                0 => "Off",
                1 => "Low",
                3 => "Normal",
                5 => "High",
                7 => "Extra High",
                8 => "Extra High 1",
                9 => "Extra High 2",
                10 => "Extra High 3",
                11 => "Extra High 4",
                0xffff => "Auto",
                _ => return Some(v.to_string()),
            }
            .to_string(),
        )
    }

    /// `Off`, or the fine-tune mode and its adjustment (`On (2), +3`).
    pub fn af_fine_tune_text(&self) -> Option<String> {
        let mode = self.af_fine_tune?;
        let name = match mode {
            0 => return Some("Off".into()),
            1 => "On (1)".to_string(),
            2 => "On (2)".to_string(),
            3 => "On (Zoom)".to_string(),
            _ => mode.to_string(),
        };
        Some(match self.af_fine_tune_adjust {
            Some(a) if a > 0 => format!("{name}, +{a}"),
            Some(a) => format!("{name}, {a}"),
            None => name,
        })
    }

    /// The camera clock's offset from UTC, `-05:00`.
    pub fn time_zone_text(&self) -> Option<String> {
        let v = self.time_zone_minutes?;
        let m = v.unsigned_abs();
        let sign = if v < 0 { '-' } else { '+' };
        Some(format!("{sign}{:02}:{:02}", m / 60, m % 60))
    }

    /// The release mode's bits in words: `Single-Frame`, `Continuous, Auto ISO`…
    pub fn shooting_mode_text(&self) -> Option<String> {
        const BITS: [(u16, &str); 10] = [
            (0, "Continuous"),
            (1, "Delay"),
            (2, "PC Control"),
            (3, "Self-timer"),
            (4, "Exposure Bracketing"),
            (5, "Auto ISO"),
            (6, "White-Balance Bracketing"),
            (7, "IR Control"),
            (8, "D-Lighting Bracketing"),
            (11, "Pre-capture"),
        ];
        let v = self.shooting_mode?;
        let mut words = Vec::new();
        // none of continuous, delay, PC or IR control: a single frame
        if v & 0x87 == 0 {
            words.push("Single-Frame".to_string());
        }
        for bit in 0..u16::BITS {
            if v.checked_shr(bit).is_some_and(|b| b & 1 == 1) {
                let name = BITS.iter().find(|(b, _)| u32::from(*b) == bit).map(|&(_, n)| n.to_string());
                words.push(name.unwrap_or_else(|| format!("[{bit}]")));
            }
        }
        Some(words.join(", "))
    }

    /// Metres, with the precision the size calls for.
    pub fn focus_distance_text(&self) -> Option<String> {
        let d = self.focus_distance_m.filter(|d| d.is_finite() && *d > 0.0)?;
        Some(match d {
            d if d < 0.35 => format!("{d:.4} m"),
            d if d < 1.0 => format!("{d:.3} m"),
            d if d < 10.0 => format!("{d:.2} m"),
            d if d < 100.0 => format!("{d:.1} m"),
            d => format!("{d:.0} m"),
        })
    }

    pub fn roll_text(&self) -> Option<String> {
        self.roll_degrees.map(|d| format!("{d:.1}°"))
    }

    pub fn pitch_text(&self) -> Option<String> {
        self.pitch_degrees.map(|d| format!("{d:.1}°"))
    }
}

/// What the note records of one frame; `None` when it records none of it. `order` is the note's byte order.
pub(crate) fn read(ifd: &Ifd, order: ByteOrder, model: Option<&str>, serial: Option<&str>, count: Option<u32>) -> Option<Box<CameraNotes>> {
    let model = model.map(str::trim);
    let key = serial.map(|s| serial_key(s, model));
    let key = key.zip(count);
    let code = |tag| ifd.u64s(tag).and_then(|v| v.first().copied()).and_then(|v| u16::try_from(v).ok());
    let tune = ifd.bytes(AF_TUNE);
    let time = ifd.bytes(WORLD_TIME);
    let (roll, pitch) = orientation(ifd, model, key);
    let notes = CameraNotes {
        picture_control: ifd.bytes(PICTURE_CONTROL).and_then(picture_control),
        active_d_lighting: code(ACTIVE_D_LIGHTING),
        af_fine_tune: tune.and_then(|b| b.first().copied()),
        af_fine_tune_adjust: tune.and_then(|b| b.get(2)).map(|&a| i8::from_le_bytes([a])),
        time_zone_minutes: time.and_then(|b| order.read_u16(b, 0)).map(|v| i16::from_ne_bytes(v.to_ne_bytes())).filter(|v| v.unsigned_abs() < 1440),
        daylight_saving: match time.and_then(|b| b.get(2)) {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => None,
        },
        // (on the D70 one bit means something else)
        shooting_mode: code(SHOOTING_MODE).filter(|_| !model.is_some_and(|m| m.ends_with(" D70"))),
        burst_group: ifd.bytes(BURST_INFO).and_then(|b| order.read_u16(b, 4)).filter(|&v| v > 0),
        focus_distance_m: focus_distance(ifd, key),
        roll_degrees: roll,
        pitch_degrees: pitch,
    };
    (notes != CameraNotes::default()).then(|| Box::new(notes))
}

/// The Picture Control's name: text up to its NUL.
fn picture_control(data: &[u8]) -> Option<String> {
    let at = match data.get(..2)? {
        b"01" | b"02" => 4,
        b"03" => 8,
        _ => return None,
    };
    let field = data.get(at..)?;
    let field = field.get(..field.len().min(20))?;
    let text = field.split(|&b| b == 0).next()?;
    let text = String::from_utf8_lossy(text).trim().to_string();
    (!text.is_empty() && !text.chars().any(char::is_control)).then_some(text)
}

/// The first `len` bytes of an enciphered block, deciphered. `None` without both halves of the key, or when the block
/// is shorter.
fn deciphered(data: &[u8], len: usize, key: Option<(u8, u32)>) -> Option<Vec<u8>> {
    let (serial, count) = key?;
    let mut block = data.get(..len)?.to_vec();
    decrypt(block.get_mut(4..)?, serial, count);
    Some(block)
}

/// Focus distance in metres, from LensData.
///
/// | Version | Where | Metres |
/// |---|---|---|
/// | `0101` (in clear), `0201`–`0203` | byte `0x09` | `0.01 · 10^(v/40)` |
/// | `0204` | byte `0x0a` | the same |
/// | `0800`–`0802`, a lens of the Z mount (int16u at `0x30` not 0) | int16u at `0x4e` | `2^((v/256 − 80)/12)` |
/// | `0800`–`0802`, an F-mount lens (bytes `0x04`–`0x13` not all 0) | byte `0x0b` | `0.01 · 10^(v/40)` |
///
/// A zero reading is nothing recorded. A Z-mount lens at its infinity stop records a finite figure, which is what is
/// given.
fn focus_distance(ifd: &Ifd, key: Option<(u8, u32)>) -> Option<f64> {
    let data = ifd.bytes(LENS_DATA)?;
    let old = |v: u8| (v > 0).then(|| 0.01 * 10f64.powf(f64::from(v) / 40.0));
    let at = |block: &[u8], at: usize| block.get(at).copied().and_then(old);
    match data.get(..4)? {
        b"0101" => at(data, 0x09),
        b"0201" | b"0202" | b"0203" => at(&deciphered(data, 0x0a, key)?, 0x09),
        b"0204" => at(&deciphered(data, 0x0b, key)?, 0x0a),
        b"0800" | b"0801" | b"0802" => {
            let block = deciphered(data, data.len().min(0x50), key)?;
            let word = |at| ByteOrder::Little.read_u16(&block, at);
            if word(0x30).is_some_and(|id| id != 0) {
                word(0x4e).filter(|&v| v > 0).map(|v| ((f64::from(v) / 256.0 - 80.0) / 12.0).exp2())
            } else if block.get(0x04..0x14)?.iter().any(|&b| b != 0) {
                at(&block, 0x0b)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Where a ShotInfo block of this version says its orientation record is.
enum Record {
    /// An int32u at this offset of the deciphered block gives the record's offset.
    Pointer(usize),
    /// The record is at this offset.
    At(usize),
}

/// The layouts read: those checked against files of that body. Others (D7500, D780, D6 and newer Z bodies) show no
/// angles until theirs are checked.
fn orientation_record(version: &[u8], model: Option<&str>, shutter_mode: Option<u64>) -> Option<Record> {
    let not_high_rate = shutter_mode.is_some_and(|m| m != 0 && m != HIGH_RATE_SHUTTER);
    Some(match version {
        b"0231" => Record::At(0x350b),
        b"0233" => Record::Pointer(0x84),
        b"0238" | b"0239" | b"0243" => Record::Pointer(0xa0),
        b"0800" | b"0801" | b"0802" | b"0803" | b"0804" | b"0807" | b"0808" => {
            let name = model?.strip_prefix("NIKON ")?;
            match name {
                "Z f" => Record::Pointer(0x88),
                "Z 30" | "Z 5" | "Z 50" | "Z 6" | "Z 6_2" | "Z 7" | "Z 7_2" | "Z 8" | "Z fc" => Record::Pointer(0x98),
                _ => return None,
            }
        }
        b"0805" | b"0806" if not_high_rate => Record::Pointer(0x84),
        b"0809" if not_high_rate => Record::Pointer(0x88),
        _ => return None,
    })
}

/// Roll and pitch in degrees, from ShotInfo: two unsigned 16.16 fixed-point angles (little endian), 0 to 360, the upper
/// half meaning negative.
fn orientation(ifd: &Ifd, model: Option<&str>, key: Option<(u8, u32)>) -> (Option<f64>, Option<f64>) {
    let read = || -> Option<(u32, u32)> {
        let data = ifd.bytes(SHOT_INFO)?;
        let shutter_mode = ifd.u64s(SHUTTER_MODE).and_then(|v| v.first().copied());
        let word = |block: &[u8], at: usize| ByteOrder::Little.read_u32(block, at);
        let at = match orientation_record(data.get(..4)?, model, shutter_mode)? {
            Record::At(at) => at,
            Record::Pointer(p) => usize::try_from(word(&deciphered(data, p.checked_add(4)?, key)?, p)?).ok().filter(|&at| at >= 4)?,
        };
        let block = deciphered(data, at.checked_add(8)?, key)?;
        Some((word(&block, at)?, word(&block, at.checked_add(4)?)?))
    };
    // an angle outside a turn is a wrong key or a damaged block
    let angle = |v: u32| {
        let d = f64::from(v) / 65536.0;
        (d <= 360.0).then_some(if d <= 180.0 { d } else { d - 360.0 })
    };
    match read() {
        Some((roll, pitch)) => match (angle(roll), angle(pitch)) {
            (Some(r), Some(p)) => (Some(r), Some(p)),
            _ => (None, None),
        },
        None => (None, None),
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use lcc_tiff::{IfdBuilder, TiffWriter, Value, makernote};

    const SERIAL: &str = "2000123";
    const COUNT: u32 = 4321;

    fn key() -> Option<(u8, u32)> {
        Some((serial_key(SERIAL, None), COUNT))
    }

    /// A parsed Nikon note of byte order `order` holding `tags`, and the notes read from it.
    fn notes_in(order: ByteOrder, model: &str, tags: Vec<(u16, Value)>) -> Option<Box<CameraNotes>> {
        let mut note = IfdBuilder::new();
        for (tag, v) in tags {
            note.set(tag, v);
        }
        let mut blob = b"Nikon\0\x02\x10\0\0".to_vec();
        blob.extend(TiffWriter { order, bigtiff: false }.write(&[note]).unwrap());
        let mn = makernote::parse_makernote(&blob, 0, blob.len() as u64, order, "NIKON CORPORATION").unwrap();
        read(&mn.ifd, order, Some(model), Some(SERIAL), Some(COUNT))
    }

    fn notes(model: &str, tags: Vec<(u16, Value)>) -> CameraNotes {
        notes_in(ByteOrder::Little, model, tags).map(|n| *n).unwrap_or_default()
    }

    /// `plain` enciphered from byte 4 for the test key.
    fn enciphered(mut plain: Vec<u8>) -> Value {
        decrypt(&mut plain[4..], serial_key(SERIAL, None), COUNT);
        Value::Undefined(plain)
    }

    fn block(version: &[u8], len: usize) -> Vec<u8> {
        let mut b = version.to_vec();
        b.resize(len, 0);
        b
    }

    /// A ShotInfo block of `version` whose pointer at `pointer` leads to the angles at `at`.
    fn shot_info(version: &[u8], pointer: usize, at: usize, roll: f64, pitch: f64) -> Vec<u8> {
        let mut b = block(version, (at + 8).max(pointer + 4));
        b[pointer..pointer + 4].copy_from_slice(&(at as u32).to_le_bytes());
        for (i, d) in [roll, pitch].into_iter().enumerate() {
            b[at + 4 * i..at + 4 * i + 4].copy_from_slice(&((d * 65536.0) as u32).to_le_bytes());
        }
        b
    }

    #[test]
    fn the_unencrypted_tags_are_read_in_either_byte_order() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let word = |v: u16| match order {
                ByteOrder::Little => v.to_le_bytes(),
                ByteOrder::Big => v.to_be_bytes(),
            };
            let mut control = block(b"0300", 40);
            control[8..16].copy_from_slice(b"STANDARD");
            let mut time = word((-300i16) as u16).to_vec();
            time.extend([1, 0]);
            let mut burst = block(b"0100", 16);
            burst[4..6].copy_from_slice(&word(1234));
            let n = notes_in(
                order,
                "NIKON Z 9",
                vec![
                    (PICTURE_CONTROL, Value::Undefined(control)),
                    (ACTIVE_D_LIGHTING, Value::Short(vec![0xffff])),
                    (AF_TUNE, Value::Undefined(vec![2, 255, 0xfd, 0])),
                    (WORLD_TIME, Value::Undefined(time)),
                    (SHOOTING_MODE, Value::Short(vec![0x21])),
                    (BURST_INFO, Value::Undefined(burst)),
                ],
            )
            .unwrap();
            assert_eq!(n.picture_control.as_deref(), Some("STANDARD"), "{order:?}");
            assert_eq!(n.active_d_lighting_text().as_deref(), Some("Auto"));
            assert_eq!(n.af_fine_tune_text().as_deref(), Some("On (2), -3"));
            assert_eq!((n.time_zone_text().as_deref(), n.daylight_saving), (Some("-05:00"), Some(true)));
            assert_eq!(n.shooting_mode_text().as_deref(), Some("Continuous, Auto ISO"));
            assert_eq!(n.burst_group, Some(1234));
        }
    }

    #[test]
    fn empty_and_unknown_values_say_so() {
        let unrelated = vec![(0x0001, Value::Undefined(b"0211".to_vec()))];
        assert_eq!(notes_in(ByteOrder::Little, "NIKON D3", unrelated), None, "nothing recorded is no record");
        assert_eq!(notes("NIKON D3", vec![(BURST_INFO, Value::Undefined(block(b"0100", 16)))]).burst_group, None, "0 is no burst");
        assert_eq!(picture_control(b"0100\0\0\0\0"), None);
        assert_eq!(picture_control(b"0400STANDARD"), None, "a version not listed");
        assert_eq!(picture_control(b"0100VIVID"), Some("VIVID".into()), "a short block");
        assert_eq!(picture_control(&[b"0200".as_slice(), &[b'x'; 30]].concat()).map(|s| s.len()), Some(20));
        let code = |v| CameraNotes { active_d_lighting: Some(v), ..Default::default() }.active_d_lighting_text().unwrap();
        assert_eq!((code(0), code(2), code(11)), ("Off".to_string(), "2".to_string(), "Extra High 4".to_string()));
        let tune = |mode, adjust| CameraNotes { af_fine_tune: Some(mode), af_fine_tune_adjust: adjust, ..Default::default() }.af_fine_tune_text();
        assert_eq!(tune(0, Some(5)).as_deref(), Some("Off"));
        assert_eq!(tune(1, Some(3)).as_deref(), Some("On (1), +3"));
        assert_eq!(tune(3, Some(0)).as_deref(), Some("On (Zoom), 0"));
        assert_eq!(tune(9, None).as_deref(), Some("9"));
        let zone = |v| CameraNotes { time_zone_minutes: Some(v), ..Default::default() }.time_zone_text().unwrap();
        assert_eq!((zone(0), zone(330), zone(-570)), ("+00:00".to_string(), "+05:30".to_string(), "-09:30".to_string()));
    }

    #[test]
    fn shooting_mode_bits_read_as_the_camera_names_them() {
        let text = |v| CameraNotes { shooting_mode: Some(v), ..Default::default() }.shooting_mode_text().unwrap();
        assert_eq!(text(0), "Single-Frame");
        assert_eq!(text(1), "Continuous");
        assert_eq!(text(0x20), "Single-Frame, Auto ISO");
        assert_eq!(text(0x80), "IR Control");
        assert_eq!(text(0x0801), "Continuous, Pre-capture");
        assert_eq!(text(0x8200), "Single-Frame, [9], [15]");
    }

    #[test]
    fn distance_precision_follows_its_size() {
        let text = |d| CameraNotes { focus_distance_m: Some(d), ..Default::default() }.focus_distance_text();
        for (d, want) in [(0.2, "0.2000 m"), (0.35, "0.350 m"), (1.0, "1.00 m"), (10.0, "10.0 m"), (100.0, "100 m")] {
            assert_eq!(text(d).as_deref(), Some(want));
        }
        assert_eq!((text(0.0), text(f64::NAN), text(f64::INFINITY)), (None, None, None));
    }

    #[test]
    fn f_mount_distance_is_read_from_each_layout() {
        let near = |d: Option<f64>, want: f64| d.is_some_and(|d| (d - want).abs() < 1e-9);
        let want = 0.01 * 10f64.powf(80.0 / 40.0);
        for (version, at) in [(b"0201", 0x09), (b"0202", 0x09), (b"0203", 0x09), (b"0204", 0x0a)] {
            let mut b = block(version, at + 1);
            b[at] = 80;
            let n = notes("NIKON D850", vec![(LENS_DATA, enciphered(b.clone()))]);
            assert!(near(n.focus_distance_m, want), "{version:?}: {n:?}");
            b[at] = 0;
            assert_eq!(notes("NIKON D850", vec![(LENS_DATA, enciphered(b.clone()))]).focus_distance_m, None, "zero is nothing");
            b.truncate(at);
            assert_eq!(notes("NIKON D850", vec![(LENS_DATA, enciphered(b))]).focus_distance_m, None, "too short");
        }
        let mut clear = block(b"0101", 0x0a);
        clear[9] = 80;
        assert!(near(notes("NIKON D2H", vec![(LENS_DATA, Value::Undefined(clear))]).focus_distance_m, want));
    }

    #[test]
    fn z_distance_goes_by_which_mount_the_lens_is() {
        let distance = |b: Vec<u8>| notes("NIKON Z 9", vec![(LENS_DATA, enciphered(b))]).focus_distance_m;
        let mut z = block(b"0800", 0x60);
        z[0x30] = 7;
        z[0x4e..0x50].copy_from_slice(&((80 + 12) * 256u16).to_le_bytes());
        assert_eq!(distance(z.clone()), Some(2.0));
        assert_eq!(distance(z[..0x50].to_vec()), Some(2.0), "exactly long enough");
        assert_eq!(distance(z[..0x4f].to_vec()), None);
        let mut f = block(b"0802", 0x60);
        f[0x0b] = 40;
        assert!(distance(f).is_some_and(|d| (d - 0.1).abs() < 1e-9));
        assert_eq!(distance(block(b"0801", 0x60)), None, "no lens data of either kind");
    }

    #[test]
    fn angles_are_read_through_each_bodys_pointer() {
        let angles = |model: &str, b: Vec<u8>, extra: Vec<(u16, Value)>| {
            let mut tags = vec![(SHOT_INFO, enciphered(b))];
            tags.extend(extra);
            let n = notes(model, tags);
            (n.roll_degrees, n.pitch_degrees)
        };
        let fast = |m: u16| vec![(SHUTTER_MODE, Value::Short(vec![m]))];
        for (version, model, pointer) in [
            (b"0233", "NIKON D810", 0x84),
            (b"0238", "NIKON D5", 0xa0),
            (b"0239", "NIKON D500", 0xa0),
            (b"0243", "NIKON D850", 0xa0),
            (b"0800", "NIKON Z 7", 0x98),
            (b"0801", "NIKON Z f", 0x88),
            (b"0805", "NIKON Z 9", 0x84),
            (b"0806", "NIKON Z 8", 0x84),
            (b"0809", "NIKON Z6_3", 0x88),
        ] {
            let b = shot_info(version, pointer, 0x200, 1.5, 270.0);
            assert_eq!(angles(model, b, fast(16)), (Some(1.5), Some(-90.0)), "{version:?}");
        }
        let d4s = shot_info(b"0231", 4, 0x350b, 180.0, 360.0);
        assert_eq!(angles("NIKON D4S", d4s, Vec::new()), (Some(180.0), Some(0.0)));
        // the high-rate modes, and a body that doesn't say which mode, give no angles
        let z9 = shot_info(b"0805", 0x84, 0x200, 1.0, 2.0);
        for extra in [fast(96), fast(0), Vec::new()] {
            assert_eq!(angles("NIKON Z 9", z9.clone(), extra), (None, None));
        }
        assert_eq!(angles("NIKON Z 90", shot_info(b"0800", 0x98, 0x200, 1.0, 2.0), Vec::new()), (None, None));
        assert_eq!(angles("NIKON D6", shot_info(b"0246", 0x9c, 0x200, 1.0, 2.0), Vec::new()), (None, None));
    }

    #[test]
    fn a_wrong_key_a_bad_pointer_or_a_short_block_give_no_angles() {
        let angles = |b: Value| notes("NIKON D850", vec![(SHOT_INFO, b)]).roll_degrees;
        let good = shot_info(b"0243", 0xa0, 0x200, 10.0, 20.0);
        assert_eq!(angles(enciphered(good.clone())), Some(10.0));
        assert_eq!(angles(enciphered(good[..0x207].to_vec())), None, "one byte short");
        assert_eq!(angles(enciphered(shot_info(b"0243", 0xa0, 0x200, 400.0, 20.0))), None, "more than a turn");
        for pointer in [0u32, 3, u32::MAX, 0x10_0000] {
            let mut bad = good.clone();
            bad[0xa0..0xa4].copy_from_slice(&pointer.to_le_bytes());
            assert_eq!(angles(enciphered(bad)), None, "{pointer:#x}");
        }
        for len in 0..good.len() {
            let _ = angles(enciphered_prefix(&good, len));
        }
        assert_eq!(deciphered(&good, good.len(), None), None, "no key");
        assert_eq!(deciphered(&good, good.len() + 1, key()), None);
    }

    fn enciphered_prefix(plain: &[u8], len: usize) -> Value {
        let mut b = plain[..len].to_vec();
        if let Some(rest) = b.get_mut(4..) {
            decrypt(rest, serial_key(SERIAL, None), COUNT);
        }
        Value::Undefined(b)
    }
}
