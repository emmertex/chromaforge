//! The colour range HDR views are fitted to (Windows, a monitor in HDR mode).
//!
//! The range is the monitor's own primaries, from its EDID (`HKLM\SYSTEM\CurrentControlSet\Enum\DISPLAY\…\Device
//! Parameters`, value `EDID`, read through `winreg`'s safe API). Not from DXGI's `GetDesc1`: with an HDR profile
//! installed Windows answers with that profile's primaries, which can be sRGB placeholders. Without a plausible EDID
//! the range is Display P3. The profile itself is not applied here: Windows does that.
//!
//! Sources: VESA E-EDID 1.4 (chromaticity coordinates, bytes 25–34); Win32 docs.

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

/// The reader, asked every frame: the range is read again when the window's monitor or its mode changes.
#[cfg(windows)]
pub struct HdrGamut {
    window: isize,
    read: Option<(u64, DisplaySpace)>,
}

#[cfg(windows)]
impl HdrGamut {
    /// For the window with handle `window`.
    pub fn new(window: isize) -> Self {
        Self { window, read: None }
    }

    /// The range of the monitor showing the window while it is in HDR mode, else `None`.
    pub fn space(&mut self) -> Option<DisplaySpace> {
        let Some(monitor) = lcc_winmonitor::monitor_of_window(self.window) else {
            return self.read.map(|(_, space)| space);
        };
        if lcc_winmonitor::hdr(monitor) != Some(true) {
            self.read = None;
            return None;
        }
        if let Some((_, space)) = self.read.filter(|(m, _)| *m == monitor) {
            return Some(space);
        }
        let edid = lcc_winmonitor::device_path(monitor).as_deref().and_then(edid_key).and_then(|key| {
            let key = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).open_subkey(key).ok()?;
            key.get_raw_value("EDID").ok().map(|v| v.bytes)
        });
        let (space, own) = range_of(edid.as_deref())?;
        log::info!("display: HDR views fitted to {}", if own { "the monitor's range (EDID)" } else { "Display P3 (no usable EDID)" });
        self.read = Some((monitor, space));
        Some(space)
    }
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
}
