//! Fujifilm RAF from the FinePix bodies before the X series (SuperCCD HR / SR / SR Pro), whose raw block is a
//! bare sample array instead of a TIFF with a raw IFD.
//!
//! Sources: the ExifTool FujiFilm tag-name documentation (RAF header records `0x0100` RawImageFullSize, `0x0121`
//! RawImageSize, `0x0130` FujiLayout, `0x2ff0` WB_GRGBLevels) and our own black-box analysis of the CC0 samples on
//! raw.pixls.us (E550, E900, F700, S2Pro, S3Pro, S5Pro, S5000, S5200, S5600, S6000fd, S6500fd, S7000, S9500,
//! S9600); the layout was cross-read in prose from published decoder descriptions, no code copied (fork-only per the
//! raw-decoder reference policy):
//!
//! - The strip is exactly `RawImageFullSize` (rows × columns) 16-bit words: little-endian 14-bit samples, except
//!   the S2Pro (big-endian 12-bit). The byte order is chosen from the data (the reading with the smaller median).
//! - SuperCCD photosites sit on a lattice turned 45°. `FujiLayout` byte 0 bit 7 picks one of two storage orders;
//!   byte 1 bit 3 clear means the data is on that rotated lattice (set: an ordinary upright Bayer array).
//!   - Layout 0: each stored row holds `2 × fw` sites (`fw` = RawImageSize width / 2); site (row, col) lies at
//!     (r, c) = (fw − 1 + row − col/2, row + (col + 1)/2) of a square grid.
//!   - Layout 1: stored rows come in pairs that interleave along one diagonal; each holds `fw` sites and
//!     (row, col) lies at (r, c) = (fw − 1 − col + row/2, col + (row + 1)/2); RawImageSize height counts row pairs.
//!   - The used area is centred in the stored one, its offsets rounded down to even (keeps the CFA phase).
//! - On that grid the colours form a Bayer mosaic, GBRG at (0, 0) (`fw` is even on every sample), found by
//!   correlating each phase's chromaticity with the camera JPEG. The S2Pro stores a used area of 2880 × 2144 in
//!   layout 0 turned a quarter, so its image is rotated 90° clockwise for display.
//! - The grid is demosaiced and resampled on the 45° diagonals (bilinear, √½ pixel steps) to an upright camera-RGB
//!   image of `fw·√2 × (grid − fw)·√2` pixels.
//! - S3Pro / S5Pro (SR Pro) store the low-sensitivity "R" photosites as a second frame after the first; the first
//!   (the "S" photosites) is the image. SR bodies that interleave S and R rows in one frame (F700, S20Pro) are refused.
//! - SuperCCD EXR bodies without a raw IFD (S200EXR, S205EXR) set `FujiLayout` byte 1 bit 3: their strip is an
//!   ordinary upright mosaic. RGGB at (0, 0) and the centred `RawImageSize` window were read from dcraw 9.28's Fujifilm
//!   branch (`identify()`: default filters, `left_margin = (raw_width - width) >> 2 << 1`) as a reference and
//!   checked on the CC0 S200EXR sample (per-phase means, neighbour differences, camera-JPEG correlation).
//! - The bit depth comes from the body (12 for the S2Pro, 14 for the others listed above), never from the samples: a
//!   frame with nothing above 4095 is only dark. A body not listed is taken as 14-bit unless its brightest sample is
//!   exactly the 12-bit ceiling, 4095.

use super::raf::{Header, pair, record};
use super::{active_rows, white_from_data};
use crate::demosaic::{Method, demosaic};
use crate::{BlackLevel, Cfa, ColorData, Mode, Normalized, OpcodeLists, RawData, RawError, RawFormat, RawImage, Rect, Result};
use lcc_geom::Orientation;
use rayon::prelude::*;

const FULL_SIZE: u16 = 0x0100;
const IMAGE_SIZE: u16 = 0x0121;
const LAYOUT: u16 = 0x0130;
const WB_GRGB: u16 = 0x2ff0;

/// Whether `h` describes a pre-X SuperCCD file (sizes and layout records, no raw IFD).
pub(crate) fn applies(h: &Header) -> bool {
    pair(h, FULL_SIZE).is_some() && record(h, LAYOUT).is_some()
}

/// Upper bound on the cells of the square grid the lattice is demosaiced on, at about 20 bytes a cell: the largest
/// SuperCCD (S100FS) needs about 23 million. It also keeps the upright output (at most 1.5 samples a cell) within
/// [`crate::MAX_SAMPLES`] on every target.
const MAX_GRID_CELLS: usize = 1 << 26;

/// Upper bound on grid cells per stored site. A sensor's diamond fills about half its square (2.0 to 2.2 on the bodies
/// above); a long thin "lattice" would make a huge grid out of a tiny strip.
const MAX_CELLS_PER_SITE: usize = 4;

/// The storage geometry of the used area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Geometry {
    layout1: bool,
    /// Sites per diagonal of the grid (half the RawImageSize width).
    fw: usize,
    rows: usize,
    cols: usize,
    top: usize,
    left: usize,
    /// Side of the square grid holding every site.
    grid: usize,
}

impl Geometry {
    fn new(layout1: bool, full: (usize, usize), image: (usize, usize)) -> Result<Geometry> {
        let (rh, rw) = full;
        let (ih, iw) = image;
        let fw = iw / 2;
        let (rows, cols) = if layout1 { (ih.saturating_mul(2), fw) } else { (ih, iw) };
        // layout 0 stores 2 x fw sites a row, so an odd width would put its last column off the grid
        if fw < 2 || rows < 2 || rows > rh || cols > rw || (!layout1 && cols != 2 * fw) {
            return Err(RawError::Corrupt(format!("SuperCCD RAF: {iw}x{ih} image in a {rw}x{rh} strip")));
        }
        let (top, left) = (((rh - rows) >> 2) << 1, ((rw - cols) >> 2) << 1);
        // r ≤ fw − 1 + (rows − 1) and c ≤ (rows − 1) + fw (layout 0); r, c ≤ fw + rows / 2 (layout 1)
        let grid = if layout1 { fw + rows / 2 + 1 } else { fw + rows };
        let cells = grid.checked_mul(grid).filter(|&n| n <= MAX_GRID_CELLS).ok_or(RawError::Limit("SuperCCD RAF: image too large"))?;
        if cells > rows.saturating_mul(cols).saturating_mul(MAX_CELLS_PER_SITE) {
            return Err(RawError::Corrupt(format!("SuperCCD RAF: a {iw}x{ih} image is not the shape of a sensor")));
        }
        Ok(Geometry { layout1, fw, rows, cols, top, left, grid })
    }

    /// Grid position of stored site (row, col) of the used area.
    #[inline]
    fn site(&self, row: usize, col: usize) -> (usize, usize) {
        if self.layout1 { (self.fw - 1 - col + (row >> 1), col + ((row + 1) >> 1)) } else { (self.fw - 1 + row - (col >> 1), row + ((col + 1) >> 1)) }
    }

    /// Output size: the diamond's inscribed upright rectangle.
    fn output(&self) -> (usize, usize) {
        let s = std::f64::consts::SQRT_2;
        ((self.fw as f64 * s) as usize, ((self.grid - 1).saturating_sub(self.fw) as f64 * s) as usize)
    }
}

/// Read `n` 16-bit samples in the byte order whose middle samples have the smaller median.
fn samples(src: &[u8]) -> Vec<u16> {
    let words = src.as_chunks::<2>().0;
    let median = |le: bool| {
        let mid = words.len() / 2;
        let mut v: Vec<u16> = words
            .iter()
            .skip(mid.saturating_sub(32_768))
            .take(65_536)
            .map(|w| if le { u16::from_le_bytes(*w) } else { u16::from_be_bytes(*w) })
            .collect();
        v.sort_unstable();
        v.get(v.len() / 2).copied().unwrap_or(0)
    };
    let le = median(true) <= median(false);
    words.par_iter().map(|w| if le { u16::from_le_bytes(*w) } else { u16::from_be_bytes(*w) }).collect()
}

/// The bodies besides the S2Pro whose samples were seen to be 14-bit (names without spaces).
const FOURTEEN_BIT: [&str; 13] = [
    "FinePixE550",
    "FinePixE900",
    "FinePixF700",
    "FinePixS3Pro",
    "FinePixS5Pro",
    "FinePixS5000",
    "FinePixS5200",
    "FinePixS5600",
    "FinePixS6000fd",
    "FinePixS6500fd",
    "FinePixS7000",
    "FinePixS9500",
    "FinePixS9600",
];

/// The sample width of a body: by name for the ones measured. An unlisted body is 14-bit like all of those but the
/// S2Pro, unless its brightest sample sits exactly on the 12-bit ceiling (a clipped 12-bit frame; a dark 14-bit one
/// stops there only by chance).
fn bit_depth(camera: &str, samples: &[u16]) -> u32 {
    let name = camera.replace(' ', "");
    if name.eq_ignore_ascii_case("FinePixS2Pro") {
        12
    } else if FOURTEEN_BIT.iter().any(|b| name.eq_ignore_ascii_case(b)) || samples.iter().max() != Some(&4095) {
        14
    } else {
        12
    }
}

pub(crate) fn decode(h: &Header, raw: &[u8], camera: &str, mode: Mode) -> Result<RawImage> {
    let full = pair(h, FULL_SIZE).ok_or_else(|| RawError::Corrupt("RAF without RawImageFullSize".into()))?;
    let layout = record(h, LAYOUT).unwrap_or_default();
    let (b0, b1) = (layout.first().copied().unwrap_or(0), layout.get(1).copied().unwrap_or(0));
    if b1 & 8 != 0 {
        return decode_upright(h, raw, full, mode);
    }
    let s2pro = camera.replace(' ', "").eq_ignore_ascii_case("FinePixS2Pro");
    // the S2Pro's RawImageSize describes the output, not the stored area
    let image = if s2pro { (2144, 2880) } else { pair(h, IMAGE_SIZE).ok_or_else(|| RawError::Corrupt("RAF without RawImageSize".into()))? };
    let g = Geometry::new(b0 & 0x80 != 0, full, image)?;
    let n = full.0.checked_mul(full.1).filter(|n| *n <= crate::MAX_SAMPLES).ok_or(RawError::Limit("image too large"))?;
    let src =
        raw.get(..n * 2).ok_or_else(|| RawError::Unsupported(format!("Fujifilm RAF: strip of {} bytes for {}x{}", raw.len(), full.1, full.0)))?;
    let px = samples(src);
    let used = |row: usize, col: usize| px.get((row + g.top) * full.1 + col + g.left).copied().unwrap_or(0);
    let dual = dual_rows(&g, &used);
    let (ow, oh) = if dual.is_some() { (g.cols, g.rows / 2) } else { g.output() };
    if ow < 8 || oh < 8 {
        return Err(RawError::Corrupt("SuperCCD RAF: empty image".into()));
    }
    crate::checked_samples(&[ow, oh, 3])?;

    let mut data = Vec::new();
    let bits = bit_depth(camera, &px);
    if let (Mode::Full, Some(s_row)) = (mode, dual) {
        let s_px: Vec<u16> = (0..oh).flat_map(|k| (0..ow).map(move |j| (k, j))).map(|(k, j)| used(2 * k + s_row, j)).collect();
        let white = white_from_data(&s_px, bits).max(1.0);
        data = sr_upright(&s_px, ow, oh, white);
    } else if mode == Mode::Full {
        let used_px: Vec<u16> = (0..g.rows).flat_map(|r| (0..g.cols).map(move |c| (r, c))).map(|(r, c)| used(r, c)).collect();
        let white = white_from_data(&used_px, bits).max(1.0);
        let mut grid = vec![0f32; g.grid * g.grid];
        for row in 0..g.rows {
            for col in 0..g.cols {
                let (r, c) = g.site(row, col);
                if let (Some(cell), Some(&v)) = (grid.get_mut(r * g.grid + c), used_px.get(row * g.cols + col)) {
                    *cell = f32::from(v) / white;
                }
            }
        }
        drop(used_px);
        let mosaic = Normalized {
            width: g.grid,
            height: g.grid,
            cpp: 1,
            data: grid,
            cfa: Some(Cfa::bayer_static(if g.fw % 2 == 0 { "GBRG" } else { "RGGB" })),
        };
        let rgb = demosaic(&mosaic, Method::Ppg);
        drop(mosaic);
        data = rotate(&rgb, g.fw as f64, ow, oh);
    }

    let wb = wb_grgb(h);
    let mut metadata = h.jpeg.map(lcc_meta::extract).unwrap_or_default();
    // keep the full output as the image; trim the resampled edge where the diamond's corners blur
    let active = Rect::new(2, 2, ow - 4, oh - 4);
    metadata.width = Some(active.width as u32);
    metadata.height = Some(active.height as u32);
    // the S2Pro's quarter turn brings the sensor to the camera JPEG's frame; the camera's own orientation comes after it
    let camera = metadata.orientation.unwrap_or(Orientation::Normal);
    let orientation = if s2pro { Orientation::Rotate90.then(camera) } else { camera };
    let img = RawImage {
        format: RawFormat::Raf,
        width: ow,
        height: oh,
        cpp: 3,
        data: RawData::U16(data),
        cfa: None,
        bits,
        black: BlackLevel::uniform(0.0),
        white: vec![65535.0],
        active_area: active,
        crop: Rect::new(0, 0, active.width, active.height),
        orientation,
        color: ColorData::default(),
        wb_multipliers: wb,
        linearized: false,
        opcodes: OpcodeLists::default(),
        metadata,
        lens_metadata: Default::default(),
        pixel_aspect: 1.0,
    };
    img.validate_for(mode)?;
    Ok(img)
}

/// The SuperCCD EXR bodies without a raw IFD (S200EXR / S205EXR): `FujiLayout` byte 1 bit 3 set, the strip a plain
/// upright RGGB mosaic of `RawImageFullSize` little-endian 14-bit words, the image `RawImageSize` wide and centred
/// (left offset rounded down to even), black 512.
fn decode_upright(h: &Header, raw: &[u8], full: (usize, usize), mode: Mode) -> Result<RawImage> {
    let (fh, fw) = full;
    let n = fh.checked_mul(fw).filter(|n| *n <= crate::MAX_SAMPLES).ok_or(RawError::Limit("image too large"))?;
    if fw < 8 || fh < 8 {
        return Err(RawError::Corrupt("upright RAF: empty image".into()));
    }
    let src = raw
        .get(..n.checked_mul(2).ok_or(RawError::Limit("image too large"))?)
        .ok_or_else(|| RawError::Unsupported(format!("Fujifilm RAF: strip of {} bytes for {fw}x{fh}", raw.len())))?;
    let (ih, iw) = pair(h, IMAGE_SIZE).filter(|(ih, iw)| *ih <= fh && *iw <= fw && *ih >= 8 && *iw >= 8).unwrap_or((fh, fw));
    let active = Rect::new(((fw - iw) / 2) & !1, ((fh - ih) / 2) & !1, iw, ih);
    let data = match mode {
        Mode::Full => samples(src),
        Mode::Header => Vec::new(),
    };
    let white = match mode {
        Mode::Full => white_from_data(&active_rows(&data, fw, active), 14).max(UPRIGHT_BLACK + 1.0),
        Mode::Header => 16383.0,
    };
    let mut metadata = h.jpeg.map(lcc_meta::extract).unwrap_or_default();
    metadata.width = Some(active.width as u32);
    metadata.height = Some(active.height as u32);
    let orientation = metadata.orientation.unwrap_or(Orientation::Normal);
    let img = RawImage {
        format: RawFormat::Raf,
        width: fw,
        height: fh,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Some(Cfa::bayer_static("RGGB")),
        bits: 14,
        black: BlackLevel::uniform(UPRIGHT_BLACK),
        white: vec![white],
        active_area: active,
        crop: Rect::new(0, 0, active.width, active.height),
        orientation,
        color: ColorData::default(),
        wb_multipliers: wb_grgb(h),
        linearized: false,
        opcodes: OpcodeLists::default(),
        metadata,
        lens_metadata: Default::default(),
        pixel_aspect: 1.0,
    };
    img.validate_for(mode)?;
    Ok(img)
}

/// Black level of the upright EXR strip: the dark floor of the S200EXR sample centres there in every CFA channel.
const UPRIGHT_BLACK: f32 = 512.0;

fn wb_grgb(h: &Header) -> Option<[f32; 3]> {
    let (gl, r) = pair(h, WB_GRGB)?;
    let d = record(h, WB_GRGB)?;
    let b = u16::from_be_bytes([*d.get(6)?, *d.get(7)?]);
    (gl > 0 && r > 0 && b > 0).then(|| [r as f32 / gl as f32, 1.0, f32::from(b) / gl as f32])
}

/// SR bodies interleave sensitive (S) and small (R) photosites by stored row, the R rows several stops lower: the
/// parity of the S rows, or `None` for a single-sensitivity lattice.
fn dual_rows(g: &Geometry, used: &impl Fn(usize, usize) -> u16) -> Option<usize> {
    let (mut even, mut odd) = (0u64, 0u64);
    for row in (g.rows / 4..3 * g.rows / 4).step_by(2) {
        for col in (g.cols / 4..3 * g.cols / 4).step_by(3) {
            even += u64::from(used(row, col));
            odd += u64::from(used(row + 1, col));
        }
    }
    if even > 4 * odd.max(1) {
        Some(0)
    } else if odd > 4 * even.max(1) {
        Some(1)
    } else {
        None
    }
}

/// Colour of S photosite (row k, column j) of an SR body: every other S row is green, the rows between alternate
/// red and blue with the phase flipping every second one (measured against the camera JPEG on the F700).
fn sr_colour(k: usize, j: usize) -> usize {
    if k & 1 == 1 {
        1
    } else if ((k >> 1) ^ j) & 1 == 0 {
        0
    } else {
        2
    }
}

/// The S photosites of an SR body form an upright lattice (each S row is one image row): fill the two missing colours
/// of each with the mean of that colour in its 3 × 3 neighbourhood, scaled so `white` maps to 65535.
fn sr_upright(s: &[u16], w: usize, h: usize, white: f32) -> Vec<u16> {
    let mut out = vec![0u16; w * h * 3];
    out.par_chunks_mut(w * 3).enumerate().for_each(|(k, line)| {
        for (j, px) in line.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let (mut sum, mut n) = ([0f32; 3], [0f32; 3]);
            for kk in k.saturating_sub(1)..(k + 2).min(h) {
                for jj in j.saturating_sub(1)..(j + 2).min(w) {
                    let c = sr_colour(kk, jj);
                    sum[c] += f32::from(s.get(kk * w + jj).copied().unwrap_or(0));
                    n[c] += 1.0;
                }
            }
            let own = sr_colour(k, j);
            for c in 0..3 {
                let v = if c == own { f32::from(s.get(k * w + j).copied().unwrap_or(0)) } else { sum[c] / n[c].max(1.0) };
                px[c] = (v / white).clamp(0.0, 1.0).mul_add(65535.0, 0.5) as u16;
            }
        }
    });
    out
}

/// Resample the demosaiced grid on its diagonals: output (x, y) reads grid (r, c) = (fw + (y − x)·√½, (y + x)·√½).
fn rotate(rgb: &crate::Rgb32f, fw: f64, ow: usize, oh: usize) -> Vec<u16> {
    let step = std::f64::consts::FRAC_1_SQRT_2;
    let (gw, gh) = (rgb.width, rgb.height);
    let at = |r: usize, c: usize| rgb.data.get(r * gw + c).copied().unwrap_or([0.0; 3]);
    let mut out = vec![0u16; ow * oh * 3];
    out.par_chunks_mut(ow * 3).enumerate().for_each(|(y, line)| {
        for (x, px) in line.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let r = fw + (y as f64 - x as f64) * step;
            let c = (y as f64 + x as f64) * step;
            let (r0, c0) = (r.floor().clamp(0.0, (gh.saturating_sub(2)) as f64), c.floor().clamp(0.0, (gw.saturating_sub(2)) as f64));
            let (fr, fc) = ((r - r0).clamp(0.0, 1.0) as f32, (c - c0).clamp(0.0, 1.0) as f32);
            let (r0, c0) = (r0 as usize, c0 as usize);
            let (a, b, d, e) = (at(r0, c0), at(r0, c0 + 1), at(r0 + 1, c0), at(r0 + 1, c0 + 1));
            for k in 0..3 {
                let top = a[k] + (b[k] - a[k]) * fc;
                let bottom = d[k] + (e[k] - d[k]) * fc;
                let v = top + (bottom - top) * fr;
                px[k] = (v.clamp(0.0, 1.0) * 65535.0).round() as u16;
            }
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_fill_the_grid_once() {
        for layout1 in [false, true] {
            let image = if layout1 { (6, 16) } else { (12, 16) };
            let full = if layout1 { (12, 8) } else { (12, 16) };
            let g = Geometry::new(layout1, full, image).unwrap();
            let mut seen = vec![0u8; g.grid * g.grid];
            for row in 0..g.rows {
                for col in 0..g.cols {
                    let (r, c) = g.site(row, col);
                    assert!(r < g.grid && c < g.grid, "{layout1}: ({row}, {col}) -> ({r}, {c}) outside {}", g.grid);
                    seen[r * g.grid + c] += 1;
                }
            }
            assert!(seen.iter().all(|&n| n <= 1), "{layout1}: a grid cell holds two sites");
            assert_eq!(seen.iter().filter(|&&n| n == 1).count(), g.rows * g.cols);
        }
    }

    #[test]
    fn hostile_sizes_are_errors() {
        assert!(Geometry::new(false, (10, 10), (20, 20)).is_err());
        assert!(Geometry::new(true, (0, 0), (0, 0)).is_err());
        assert!(Geometry::new(true, (4, 1), (2, 2)).is_err());
    }

    fn header<'a>(records: Vec<(u16, &'a [u8])>, raw: &'a [u8]) -> Header<'a> {
        Header { jpeg: None, records, records_damaged: false, raw: Some(raw) }
    }

    /// A flat grey lattice in either layout turns into a flat upright RGB image; short strips, missing records and
    /// absurd sizes are errors, never panics.
    #[test]
    fn synthetic_lattices_decode_flat_and_hostile_ones_fail() {
        let wb: &[u8] = &[0, 80, 0, 160, 0, 80, 0, 120];
        for (layout, full, image) in [([0x01u8, 0x02], [0u8, 64, 0, 72], [0u8, 64, 0, 64]), ([0x80, 0x81], [0, 128, 0, 36], [0, 64, 0, 64])] {
            let n = usize::from(full[1]) * usize::from(full[3]);
            let strip: Vec<u8> = (0..n).flat_map(|_| 1000u16.to_le_bytes()).collect();
            let h = header(vec![(FULL_SIZE, &full), (IMAGE_SIZE, &image), (LAYOUT, &layout), (WB_GRGB, wb)], &strip);
            let img = decode(&h, &strip, "FinePix Test", Mode::Full).unwrap();
            assert_eq!((img.cpp, img.wb_multipliers), (3, Some([2.0, 1.0, 1.5])));
            let RawData::U16(d) = &img.data else { panic!() };
            let a = img.active_area;
            let mid = ((a.y + a.height / 2) * img.width + a.x + a.width / 2) * 3;
            let px = &d[mid..mid + 3];
            assert!(px.iter().all(|&v| v.abs_diff(px[0]) <= 1 && v > 0), "{layout:?}: {px:?}");
            assert_eq!(decode(&h, &strip, "", Mode::Header).unwrap().info(), img.info(), "{layout:?}");
            assert!(decode(&h, &strip[..strip.len() / 2], "", Mode::Full).is_err());
            let none = header(vec![(FULL_SIZE, &full), (LAYOUT, &layout)], &strip);
            assert!(decode(&none, &strip, "", Mode::Full).is_err());
        }
        let huge: &[u8] = &[0xff, 0xff, 0xff, 0xff];
        let h = header(vec![(FULL_SIZE, huge), (IMAGE_SIZE, huge), (LAYOUT, &[0, 0])], &[]);
        assert!(decode(&h, &[], "", Mode::Full).is_err());
    }

    fn pairs(rows: usize, cols: usize) -> [u8; 4] {
        let ([a, b], [c, d]) = ((rows as u16).to_be_bytes(), (cols as u16).to_be_bytes());
        [a, b, c, d]
    }

    fn words(v: &[u16]) -> Vec<u8> {
        v.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    /// Decode a lattice of `full` stored samples of which `image` is the RawImageSize.
    fn lattice(layout: [u8; 2], full: (usize, usize), image: (usize, usize), samples: &[u16], camera: &str, mode: Mode) -> Result<RawImage> {
        let (f, i, strip) = (pairs(full.0, full.1), pairs(image.0, image.1), words(samples));
        let h = header(vec![(FULL_SIZE, &f), (IMAGE_SIZE, &i), (LAYOUT, &layout)], &strip);
        decode(&h, &strip, camera, mode)
    }

    /// Measured bodies are decided by name; only an unlisted one looks at its samples, and only for a brightest sample
    /// exactly at the 12-bit ceiling.
    #[test]
    fn an_unlisted_body_is_12_bit_only_at_the_12_bit_ceiling() {
        assert_eq!(bit_depth("FinePix F810", &[0, 4094]), 14);
        assert_eq!(bit_depth("FinePix F810", &[0, 4095]), 12);
        assert_eq!(bit_depth("FinePix F810", &[0, 4096]), 14);
        assert_eq!(bit_depth("FinePix F810", &[]), 14);
        for listed in FOURTEEN_BIT {
            assert_eq!(bit_depth(listed, &[4095]), 14, "{listed}");
        }
        assert_eq!(bit_depth("FinePix S5 Pro", &[4095]), 14);
        for s2 in ["FinePix S2Pro", "FINEPIX S2 PRO"] {
            assert_eq!(bit_depth(s2, &[16383]), 12, "{s2}");
        }
    }

    fn rgb_at(img: &RawImage, x: usize, y: usize) -> [u16; 3] {
        let RawData::U16(d) = &img.data else { panic!() };
        let at = (y * img.width + x) * 3;
        [d[at], d[at + 1], d[at + 2]]
    }

    fn near(got: [u16; 3], want: [f64; 3], tolerance: f64) -> bool {
        got.iter().zip(want).all(|(&g, w)| (f64::from(g) - w / 16383.0 * 65535.0).abs() <= tolerance)
    }

    /// A tiny strip must not buy a huge grid: the reproduced file (768 KB, 32000 x 12) is refused from its headers,
    /// and so is a tenth of it.
    #[test]
    fn a_long_thin_lattice_is_refused() {
        for rows in [32000usize, 3200] {
            let size = pairs(rows, 12);
            let records: [(u16, &[u8]); 3] = [(FULL_SIZE, &size), (IMAGE_SIZE, &size), (LAYOUT, &[0, 0])];
            let bytes = crate::vendor::raf::tests::bare_raf(&records, &words(&vec![1000; rows * 12]));
            assert!(matches!(crate::probe_info(&bytes), Err(RawError::Corrupt(_) | RawError::Limit(_))), "{rows}");
            assert!(crate::decode(&bytes).is_err(), "{rows}");
        }
        let at = |fw: usize, rows: usize| Geometry::new(false, (rows, 2 * fw), (rows, 2 * fw));
        // grid cells against stored sites, at and just past four a site
        assert!(at(10, 2).is_ok());
        assert!(at(10, 58).is_ok());
        assert!(matches!(at(10, 59), Err(RawError::Corrupt(_))));
        // the absolute cap: a grid of side 8192 is the largest
        assert!(at(4096, 4096).is_ok());
        assert!(matches!(at(4096, 4097), Err(RawError::Limit(_))));
        // (16384 rows x 32768: an upright output of 1.6e9 samples)
        assert!(matches!(at(16384, 16384), Err(RawError::Limit(_))));
        // the largest bodies' own sizes stay well inside
        assert!(at(2736, 2060).is_ok());
    }

    /// An odd width in layout 0 has a column that maps off the grid: an error (it used to panic in debug builds).
    #[test]
    fn an_odd_width_in_layout_0_is_an_error() {
        assert!(matches!(lattice([1, 0], (64, 72), (64, 65), &[1000; 64 * 72], "", Mode::Full), Err(RawError::Corrupt(_))));
        assert!(Geometry::new(false, (10, 17), (10, 17)).is_err());
        assert!(Geometry::new(false, (10, 17), (10, 16)).is_ok());
        // layout 1 holds fw sites a row, so the odd column is just outside the used area
        let g = Geometry::new(true, (20, 9), (10, 17)).unwrap();
        assert!((0..g.rows).all(|r| (0..g.cols).all(|c| {
            let (r, c) = g.site(r, c);
            r < g.grid && c < g.grid
        })));
    }

    /// The bit depth is the body's: a dark frame is dark, not stretched by the samples it happens to hold.
    #[test]
    fn bit_depth_comes_from_the_body_not_the_samples() {
        let mut samples = vec![1000u16; 64 * 72];
        let decode = |s: &[u16]| {
            let img = lattice([1, 2], (64, 72), (64, 64), s, "FinePix S5000", Mode::Full).unwrap();
            let a = img.active_area;
            (img.bits, rgb_at(&img, a.x + a.width / 2, a.y + a.height / 2))
        };
        let dark = decode(&samples);
        assert_eq!(dark.0, 14);
        assert!(near(dark.1, [1000.0; 3], 2.0), "{dark:?}");
        samples[10 * 72 + 10] = 8000;
        assert_eq!(decode(&samples), dark);
        let s2pro = lattice([0, 0], (2144, 2880), (64, 64), &vec![1000; 2144 * 2880], "FinePix S2 Pro", Mode::Header).unwrap();
        assert_eq!(s2pro.bits, 12);
    }

    /// The S2Pro's quarter turn is followed by the orientation the camera recorded, not replaced by it or replacing it.
    #[test]
    fn s2pro_turn_composes_with_the_camera_orientation() {
        let (full, image, strip) = (pairs(2144, 2880), pairs(64, 64), words(&vec![1000; 2144 * 2880]));
        for (exif, want) in [(1u8, Orientation::Rotate90), (6, Orientation::Rotate180), (8, Orientation::Normal)] {
            // a JPEG of just an Exif Orientation
            let mut jpeg = b"\xff\xd8\xff\xe1\0\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
            jpeg.extend_from_slice(&[exif, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xd9]);
            assert_eq!(lcc_meta::extract(&jpeg).orientation, Orientation::from_exif(u16::from(exif)).into());
            // (the RawImageSize record is for the other body: the S2Pro's area is fixed)
            let mut h = header(vec![(FULL_SIZE, &full), (IMAGE_SIZE, &image), (LAYOUT, &[0, 0])], &strip);
            h.jpeg = Some(&jpeg);
            assert_eq!(decode(&h, &strip, "FinePix S2Pro", Mode::Header).unwrap().orientation, want, "Exif {exif}");
            assert_eq!(decode(&h, &strip, "FinePix S3Pro", Mode::Header).unwrap().orientation, Orientation::from_exif(u16::from(exif)));
        }
    }

    /// The stored samples of a `rows` x `cols` lattice (`full` = used area), each valued by its place on the square
    /// grid, placed as the module doc says.
    fn grid_samples(layout1: bool, fw: usize, rows: usize, value: impl Fn(usize, usize) -> u16) -> Vec<u16> {
        let cols = if layout1 { fw } else { 2 * fw };
        let site = |row: usize, col: usize| {
            if layout1 { (fw - 1 - col + row / 2, col + row.div_ceil(2)) } else { (fw - 1 + row - col / 2, row + col.div_ceil(2)) }
        };
        (0..rows * cols).map(|i| site(i / cols, i % cols)).map(|(r, c)| value(r, c)).collect()
    }

    fn grid_image(layout1: bool, fw: usize, value: impl Fn(usize, usize) -> u16) -> RawImage {
        let rows = 64;
        let (full, image, layout) = if layout1 { ((rows, fw), (rows / 2, 2 * fw), [0x80, 1]) } else { ((rows, 2 * fw), (rows, 2 * fw), [1, 2]) };
        lattice(layout, full, image, &grid_samples(layout1, fw, rows, value), "", Mode::Full).unwrap()
    }

    /// The grid's mosaic is GBRG for an even `fw` and RGGB for an odd one: each colour painted on its own grid
    /// sites comes out as that colour.
    #[test]
    fn grid_colour_phase() {
        const R: u16 = 3000;
        const G: u16 = 2000;
        const B: u16 = 1000;
        for (layout1, fw) in [(false, 32), (false, 33), (true, 32), (true, 33)] {
            let cell = if fw % 2 == 0 { [[G, B], [R, G]] } else { [[R, G], [G, B]] };
            let img = grid_image(layout1, fw, |r, c| cell[r % 2][c % 2]);
            for (x, y) in [(img.width / 2, img.height / 2), (img.width / 2 - 5, img.height / 2 + 7)] {
                let got = rgb_at(&img, x, y);
                assert!(near(got, [R.into(), G.into(), B.into()], 3.0), "layout1 {layout1} fw {fw}: {got:?}");
            }
        }
    }

    /// The upright image runs along the grid's diagonals: a ramp across it stays a left-to-right one, a ramp down it
    /// a top-to-bottom one, at one output pixel per 1/sqrt(2) of a grid step.
    #[test]
    fn grid_is_turned_upright() {
        for layout1 in [false, true] {
            for across in [true, false] {
                let fw = 32;
                let img = grid_image(layout1, fw, |r, c| {
                    let along = if across { c as f64 - r as f64 + fw as f64 } else { c as f64 + r as f64 - fw as f64 };
                    (2000.0 + 40.0 * along * std::f64::consts::FRAC_1_SQRT_2).round() as u16
                });
                let (cx, cy) = (img.width / 2, img.height / 2);
                for d in [0, 8] {
                    let (x, y, p) = if across { (cx - 4 + d, cy, cx - 4 + d) } else { (cx, cy - 4 + d, cy - 4 + d) };
                    let want = 2000.0 + 40.0 * p as f64;
                    let got = rgb_at(&img, x, y);
                    assert!(near(got, [want; 3], 100.0), "layout1 {layout1} across {across} at {p}: {got:?} for {want}");
                }
            }
        }
    }

    /// SR bodies: the S rows (either parity) are the image, green on every other one and red and blue alternating
    /// between, the R rows unused.
    #[test]
    fn sr_lattice_takes_the_s_rows_and_their_colours() {
        for parity in [0, 1] {
            let samples: Vec<u16> = (0..64 * 64)
                .map(|i| {
                    let (row, j) = (i / 64, i % 64);
                    let k = row / 2;
                    match (row % 2 == parity, k % 2 == 1, ((k >> 1) ^ j) % 2 == 0) {
                        (false, ..) => 100,
                        (true, true, _) => 4000,
                        (true, false, true) => 6000,
                        (true, false, false) => 2000,
                    }
                })
                .collect();
            let img = lattice([1, 2], (64, 64), (64, 64), &samples, "FinePix F700", Mode::Full).unwrap();
            assert_eq!((img.width, img.height), (64, 32));
            for y in 0..32 {
                for x in 0..64 {
                    assert!(near(rgb_at(&img, x, y), [6000.0, 4000.0, 2000.0], 1.0), "parity {parity} ({x}, {y}): {:?}", rgb_at(&img, x, y));
                }
            }
        }
    }

    /// One row parity has to be more than four times as bright to count as the S rows.
    #[test]
    fn s_rows_need_more_than_four_times_the_signal() {
        let g = Geometry::new(false, (64, 64), (64, 64)).unwrap();
        let dual = |even: u16, odd: u16| dual_rows(&g, &|row, _| if row % 2 == 0 { even } else { odd });
        assert_eq!(dual(400, 100), None);
        assert_eq!(dual(401, 100), Some(0));
        assert_eq!(dual(100, 400), None);
        assert_eq!(dual(100, 401), Some(1));
        assert_eq!(dual(0, 0), None);
    }

    fn upright(fh: usize, fw: usize, image: (usize, usize), samples: &[u16], mode: Mode) -> Result<RawImage> {
        let (f, i, strip) = (pairs(fh, fw), pairs(image.0, image.1), words(samples));
        let wb: &[u8] = &[0, 80, 0, 160, 0, 80, 0, 120];
        let h = header(vec![(FULL_SIZE, &f), (IMAGE_SIZE, &i), (LAYOUT, &[0, 8]), (WB_GRGB, wb)], &strip);
        decode(&h, &strip, "FinePix S200EXR", mode)
    }

    /// The S200EXR's strip is an upright RGGB mosaic with black 512, its image window centred on even offsets.
    #[test]
    fn upright_exr_mosaic() {
        let samples: Vec<u16> = (0..20 * 24).map(|i| 600 + i).collect();
        let img = upright(20, 24, (12, 18), &samples, Mode::Full).unwrap();
        assert_eq!((img.width, img.height, img.cpp, img.bits), (24, 20, 1, 14));
        assert_eq!(img.cfa.as_ref().unwrap().name(), "RGGB");
        assert_eq!((img.black.mean(), img.white[0]), (512.0, 16383.0));
        assert_eq!(img.active_area, Rect::new(2, 4, 18, 12));
        assert_eq!(img.data, RawData::U16(samples.clone()));
        assert_eq!(img.wb_multipliers, Some([2.0, 1.0, 1.5]));
        assert_eq!(upright(20, 24, (12, 18), &samples, Mode::Header).unwrap().info(), img.info());
        assert!(matches!(upright(20, 24, (12, 18), &samples[1..], Mode::Full), Err(RawError::Unsupported(_))));
        // a RawImageSize from 8 up to the stored size is the window; anything else leaves the whole strip
        for (image, area) in [
            ((20, 24), Rect::new(0, 0, 24, 20)),
            ((8, 8), Rect::new(8, 6, 8, 8)),
            ((7, 18), Rect::new(0, 0, 24, 20)),
            ((12, 7), Rect::new(0, 0, 24, 20)),
            ((21, 18), Rect::new(0, 0, 24, 20)),
            ((12, 25), Rect::new(0, 0, 24, 20)),
        ] {
            assert_eq!(upright(20, 24, image, &samples, Mode::Header).unwrap().active_area, area, "{image:?}");
        }
        assert!(upright(8, 8, (8, 8), &samples[..64], Mode::Full).is_ok());
        assert!(matches!(upright(7, 8, (8, 8), &samples[..56], Mode::Full), Err(RawError::Corrupt(_))));
        assert!(matches!(upright(8, 7, (8, 8), &samples[..56], Mode::Full), Err(RawError::Corrupt(_))));
    }

    #[test]
    fn upright_white_level_is_taken_from_the_image_window() {
        let samples: Vec<u16> = (0..64 * 64)
            .map(|i| match (i % 64, i / 64) {
                (x, y) if !(4..60).contains(&x) || !(4..60).contains(&y) => 16000,
                (_, 10..14) => 12000,
                _ => 3000,
            })
            .collect();
        let img = upright(64, 64, (56, 56), &samples, Mode::Full).unwrap();
        assert!((11900.0..=12000.0).contains(&img.white[0]), "{}", img.white[0]);
    }
}
