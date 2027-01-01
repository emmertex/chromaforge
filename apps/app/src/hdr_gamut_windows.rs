//! The colour range HDR views are fitted to (Windows, a monitor in HDR mode).
//!
//! The range is the monitor's own primaries, from its EDID (`HKLM\SYSTEM\CurrentControlSet\Enum\DISPLAY\…\Device
//! Parameters`, value `EDID`, read through `winreg`'s safe API). Not from DXGI's `GetDesc1`: with an HDR profile
//! installed Windows answers with that profile's primaries, which can be sRGB placeholders. Without a plausible EDID
//! the range is Display P3. The profile itself is not applied here: Windows does that.
//!
//! Sources: VESA E-EDID 1.4 (chromaticity coordinates, bytes 25–34); Win32 docs.

use std::time::{Duration, Instant};

use lcc_pipeline::{DisplaySpace, OutputSpace};

/// Red, green and blue `(x, y)`.
type Primaries = [[f64; 2]; 3];

const SRGB: Primaries = [[0.640, 0.330], [0.300, 0.600], [0.150, 0.060]];
const REC2020: Primaries = [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]];
const D65: [f64; 2] = [0.3127, 0.3290];

/// The primaries an EDID's base block gives, in steps of 1/1024. `None`: not an EDID.
fn edid_primaries(edid: &[u8]) -> Option<Primaries> {
    let block: &[u8; 128] = edid.get(..128)?.try_into().ok()?;
    let sum = block.iter().fold(0u8, |a, &b| a.wrapping_add(b));
    if block[..8] != [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0] || sum != 0 {
        return None;
    }
    // ten bits each: the high eight in bytes 27..34, the low two packed in bytes 25 and 26
    let &[rg, bw, rxh, ryh, gxh, gyh, bxh, byh] = block.get(25..33)?.first_chunk::<8>()?;
    let value = |high: u8, low: u8| f64::from(u16::from(high) << 2 | u16::from(low & 3)) / 1024.0;
    Some([[value(rxh, rg >> 6), value(ryh, rg >> 4)], [value(gxh, rg >> 2), value(gyh, rg)], [value(bxh, bw >> 6), value(byh, bw >> 4)]])
}

/// Whether `p` can be what a monitor measures: a triangle around D65 of a believable size, and not a standard
/// space's numbers filled in instead of the monitor's.
fn plausible(p: Primaries) -> bool {
    let cross = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    let [r, g, b] = p;
    let area = cross(r, g, b) / 2.0;
    let white_inside = [(r, g), (g, b), (b, r)].iter().all(|&(a, c)| cross(a, c, D65) > 0.0);
    // (an EDID rounds to 1/1024)
    let is = |space: Primaries| p.iter().flatten().zip(space.iter().flatten()).all(|(a, b)| (a - b).abs() < 0.0015);
    p.iter().all(|&[x, y]| x > 0.0 && y > 0.0 && x + y <= 1.0) && white_inside && (0.08..=0.23).contains(&area) && !is(SRGB) && !is(REC2020)
}

/// The range of a monitor with this EDID, and whether it is the monitor's own (else Display P3).
fn range_of(edid: Option<&[u8]>) -> Option<(DisplaySpace, bool)> {
    let own = edid.and_then(edid_primaries).filter(|&p| plausible(p)).and_then(|[r, g, b]| {
        let xy = |[x, y]: [f64; 2]| lcc_color::Xy::new(x, y);
        let space = lcc_color::RgbSpace { name: "monitor", r: xy(r), g: xy(g), b: xy(b), white: lcc_color::D65 };
        // (the id keys renders: it names these primaries)
        let id = [r, g, b].iter().flatten().fold(0xcbf2_9ce4_8422_2325u64, |h, v| (h ^ v.to_bits()).wrapping_mul(0x0100_0000_01b3));
        DisplaySpace::new(space.to_space(&lcc_color::REC2020), id)
    });
    match own {
        Some(space) => Some((space, true)),
        None => DisplaySpace::of(OutputSpace::DisplayP3, 0x5033).map(|space| (space, false)),
    }
}

/// Where the monitor with device interface path `path` (`\\?\DISPLAY#id#instance#{class}`) keeps its EDID.
fn edid_key(path: &str) -> Option<String> {
    let mut parts = path.split('#');
    let (bus, id, instance) = (parts.next()?, parts.next()?, parts.next()?);
    let safe = |s: &str| !s.is_empty() && !s.contains('\\') && s != "..";
    (bus.ends_with("DISPLAY") && safe(id) && safe(instance))
        .then(|| format!("SYSTEM\\CurrentControlSet\\Enum\\DISPLAY\\{id}\\{instance}\\Device Parameters"))
}

/// How long an answer about a monitor's mode is used before Windows is asked again.
const ASK_EVERY: Duration = Duration::from_secs(1);

/// The last answer about the window's monitor: which one, when it was asked, and its range (`None`: not in HDR mode).
#[derive(Default)]
struct Answers {
    last: Option<(u64, Instant, Option<DisplaySpace>)>,
}

impl Answers {
    /// The range for the window's `monitor` at `now`. `ask` is called for another monitor than last time, and else
    /// once the answer is [`ASK_EVERY`] old; it gets the range already read for this monitor. The second value is
    /// `Some` for an answer from memory: how long until it is due to be asked again.
    fn get(
        &mut self,
        monitor: Option<u64>,
        now: Instant,
        ask: impl FnOnce(u64, Option<DisplaySpace>) -> Option<DisplaySpace>,
    ) -> (Option<DisplaySpace>, Option<Duration>) {
        let Some(monitor) = monitor else {
            return (self.last.and_then(|(_, _, space)| space), None);
        };
        let mut known = None;
        if let Some((_, asked, space)) = self.last.filter(|(m, ..)| *m == monitor) {
            if let Some(left) = ASK_EVERY.checked_sub(now.saturating_duration_since(asked)).filter(|left| !left.is_zero()) {
                return (space, Some(left));
            }
            known = space;
        }
        let space = ask(monitor, known);
        self.last = Some((monitor, now, space));
        (space, None)
    }
}

/// The reader, called every frame. Per frame only the window's monitor is asked; its mode when that monitor changes
/// and else at most once a second, and its range when it is first seen in HDR mode.
#[cfg(windows)]
pub struct HdrGamut {
    window: isize,
    ctx: eframe::egui::Context,
    answers: Answers,
}

#[cfg(windows)]
impl HdrGamut {
    /// For the window with handle `window`, drawn by `ctx`.
    pub fn new(window: isize, ctx: eframe::egui::Context) -> Self {
        Self { window, ctx, answers: Answers::default() }
    }

    /// The range of the monitor showing the window while it is in HDR mode, else `None`.
    pub fn space(&mut self) -> Option<DisplaySpace> {
        let monitor = lcc_winmonitor::monitor_of_window(self.window);
        let (space, due) = self.answers.get(monitor, Instant::now(), |monitor, known| {
            if lcc_winmonitor::hdr(monitor) != Some(true) {
                return None;
            }
            known.or_else(|| read_range(monitor))
        });
        // a switch of HDR may fall between two asks: one more frame when the answer is due, so that an old one
        // doesn't stay on screen until something else redraws. (egui draws a frame early: the margin.)
        if let Some(left) = due {
            self.ctx.request_repaint_after(left + Duration::from_millis(50));
        }
        space
    }
}

/// The range of `monitor`, from its EDID.
#[cfg(windows)]
fn read_range(monitor: u64) -> Option<DisplaySpace> {
    let edid = lcc_winmonitor::device_path(monitor).as_deref().and_then(edid_key).and_then(|key| {
        let key = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).open_subkey(key).ok()?;
        key.get_raw_value("EDID").ok().map(|v| v.bytes)
    });
    let (space, own) = range_of(edid.as_deref())?;
    log::info!("display: HDR views fitted to {}", if own { "the monitor's range (EDID)" } else { "Display P3 (no usable EDID)" });
    Some(space)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A base block with these primaries.
    fn edid(p: Primaries) -> Vec<u8> {
        let mut e = vec![0u8; 128];
        e[1..7].fill(0xff);
        let ten = p.map(|c| c.map(|v| (v * 1024.0).round() as u16));
        let [[rx, ry], [gx, gy], [bx, by]] = ten;
        e[25] = ((rx & 3) << 6 | (ry & 3) << 4 | (gx & 3) << 2 | (gy & 3)) as u8;
        e[26] = ((bx & 3) << 6 | (by & 3) << 4) as u8;
        for (i, v) in [rx, ry, gx, gy, bx, by].into_iter().enumerate() {
            e[27 + i] = (v >> 2) as u8;
        }
        e[127] = 0u8.wrapping_sub(e.iter().fold(0u8, |a, &b| a.wrapping_add(b)));
        e
    }

    const WIDE: Primaries = [[0.680, 0.310], [0.240, 0.705], [0.145, 0.052]];

    #[test]
    fn the_primaries_are_read_to_ten_bits() {
        let got = edid_primaries(&edid(WIDE)).unwrap();
        for (a, b) in got.iter().flatten().zip(WIDE.iter().flatten()) {
            assert!((a - b).abs() <= 0.5 / 1024.0, "{got:?}");
        }
    }

    #[test]
    fn a_plausible_edid_is_the_range() {
        let (space, own) = range_of(Some(&edid(WIDE))).unwrap();
        assert!(own);
        // wider than sRGB: its red lies outside
        assert!(space.to_linear_srgb()[0][0] > 1.1);
        assert_ne!(space.id, range_of(Some(&edid([[0.670, 0.310], WIDE[1], WIDE[2]]))).unwrap().0.id);
    }

    #[test]
    fn without_a_plausible_edid_the_range_is_display_p3() {
        let mut broken = edid(WIDE);
        broken[30] ^= 1;
        let swapped = [WIDE[1], WIDE[0], WIDE[2]];
        let tiny = [[0.40, 0.34], [0.31, 0.40], [0.26, 0.28]];
        for (what, e) in [
            ("none", None),
            ("short", Some(vec![0; 16])),
            ("bad checksum", Some(broken)),
            ("zeroes", Some(edid([[0.0; 2]; 3]))),
            ("sRGB placeholder", Some(edid(SRGB))),
            ("Rec.2020 placeholder", Some(edid(REC2020))),
            ("red and green swapped", Some(edid(swapped))),
            ("too small", Some(edid(tiny))),
        ] {
            let (space, own) = range_of(e.as_deref()).unwrap();
            assert!(!own, "{what}");
            assert_eq!(space.from_working, DisplaySpace::of(OutputSpace::DisplayP3, 1).unwrap().from_working, "{what}");
        }
    }

    #[test]
    fn the_edid_key_comes_from_the_device_path() {
        let path = r"\\?\DISPLAY#ABC1234#5&1a2b&0&UID4352#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
        assert_eq!(edid_key(path).as_deref(), Some(r"SYSTEM\CurrentControlSet\Enum\DISPLAY\ABC1234\5&1a2b&0&UID4352\Device Parameters"));
        for bad in ["", r"\\?\DISPLAY#ABC", r"\\?\USB#a#b", r"\\?\DISPLAY#..#b", r"\\?\DISPLAY#a\b#c"] {
            assert_eq!(edid_key(bad), None, "{bad}");
        }
    }

    fn p3() -> DisplaySpace {
        DisplaySpace::of(OutputSpace::DisplayP3, 7).unwrap()
    }

    /// One frame: `monitor` at `ms` after `start`, in HDR mode or not. Counts the asks.
    fn frame(a: &mut Answers, asks: &mut u32, start: Instant, ms: u64, monitor: u64, hdr: bool) -> (bool, bool) {
        let (space, due) = a.get(Some(monitor), start + Duration::from_millis(ms), |_, known| {
            *asks += 1;
            hdr.then(|| known.unwrap_or_else(p3))
        });
        (space.is_some(), due.is_some())
    }

    #[test]
    fn frames_within_a_second_ask_for_the_mode_once() {
        for hdr in [true, false] {
            let (mut a, mut asks, start) = (Answers::default(), 0, Instant::now());
            assert_eq!(frame(&mut a, &mut asks, start, 0, 1, hdr), (hdr, false));
            for i in 1..60 {
                assert_eq!(frame(&mut a, &mut asks, start, i * 16, 1, hdr), (hdr, true), "from memory, \"not HDR\" too");
            }
            assert_eq!(asks, 1);
            assert_eq!(frame(&mut a, &mut asks, start, 1000, 1, hdr), (hdr, false));
            assert_eq!(asks, 2);
        }
    }

    #[test]
    fn another_monitor_is_asked_at_once() {
        let (mut a, mut asks, start) = (Answers::default(), 0, Instant::now());
        assert_eq!(frame(&mut a, &mut asks, start, 0, 1, true), (true, false));
        assert_eq!(frame(&mut a, &mut asks, start, 16, 2, false), (false, false));
        assert_eq!(frame(&mut a, &mut asks, start, 32, 1, true), (true, false));
        assert_eq!(asks, 3);
    }

    #[test]
    fn a_switch_of_mode_on_the_same_monitor_is_followed_both_ways() {
        let (mut a, mut asks, start) = (Answers::default(), 0, Instant::now());
        assert_eq!(frame(&mut a, &mut asks, start, 0, 1, false), (false, false));
        // switched on: the answer from memory is still the old one and says when it is due
        assert_eq!(frame(&mut a, &mut asks, start, 500, 1, true), (false, true));
        assert_eq!(frame(&mut a, &mut asks, start, 1050, 1, true), (true, false));
        assert_eq!(frame(&mut a, &mut asks, start, 1500, 1, false), (true, true));
        assert_eq!(frame(&mut a, &mut asks, start, 2100, 1, false), (false, false));
    }
}
