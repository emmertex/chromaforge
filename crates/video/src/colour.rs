//! Stream colour description and Y'CbCr → linear Rec.709 RGB (HDR tone-mapped to SDR).

use filmcraft_color::{ColorInfo, Gamut, Matrix, Primaries, REFERENCE_WHITE_NITS, Range, ToneMap, Transfer};
use filmcraft_frame::VideoFrame;
use lcc_raster::Rgb32f;

/// Nominal peak of HLG displays / PQ masters without metadata, cd/m².
const HDR_PEAK_NITS: f64 = 1000.0;

/// H.273 colour code points from one source (the `colr` box or the VUI).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Codes {
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    /// None when the source doesn't say (QuickTime `nclc`).
    pub full_range: Option<bool>,
}

fn primaries_from_code(c: u16) -> Option<Primaries> {
    match c {
        1 => Some(Primaries::Bt709),
        5 => Some(Primaries::Bt601_625),
        6 | 7 => Some(Primaries::Bt601_525),
        9 => Some(Primaries::Bt2020),
        11 | 12 => Some(Primaries::P3D65),
        _ => None,
    }
}

pub fn apply(color: &mut ColorInfo, c: Codes) {
    let small = |v: u16| u8::try_from(v).ok();
    if let Some(p) = primaries_from_code(c.primaries) {
        color.primaries = p;
    }
    if let Some(t) = small(c.transfer).and_then(Transfer::from_code) {
        color.transfer = t;
    }
    if let Some(m) = small(c.matrix).and_then(Matrix::from_code) {
        color.matrix = m;
    }
    if let Some(full) = c.full_range {
        color.range = if full { Range::Full } else { Range::Limited };
    }
}

/// The colour of a stream: size-based defaults, overridden by the bitstream's VUI, overridden by
/// the container's `colr` box (unknown or "unspecified" code points keep the earlier value).
pub fn resolve(width: u32, height: u32, vui: Option<Codes>, colr: Option<Codes>) -> ColorInfo {
    let mut color = ColorInfo { matrix: filmcraft_frame::default_matrix(width, height), ..ColorInfo::REC709 };
    for c in [vui, colr].into_iter().flatten() {
        apply(&mut color, c);
    }
    color
}

pub fn is_hdr(c: &ColorInfo) -> bool {
    matches!(c.transfer, Transfer::Pq | Transfer::Hlg)
}

/// Largest whole-number decimation factor that keeps the longer side at least `max_side` (1 =
/// full size). The decimated frame is then at or above `max_side` and is scaled down to it
/// exactly by the caller ([`crate::native`]); the other way round (rounding the factor up) left
/// the frame anywhere from `max_side / 2` to `max_side`, which every caller then had to upscale.
pub fn decimation(width: u32, height: u32, max_side: Option<u32>) -> usize {
    let long = width.max(height).max(1);
    match max_side {
        Some(m) if m > 0 && long > m => (long / m).max(1) as usize,
        _ => 1,
    }
}

/// Convert a decoded frame to linear Rec.709 RGB, box-decimated by `n`.
pub fn to_rgb(frame: &VideoFrame, n: usize) -> Rgb32f {
    let color = frame.color;
    // premultiplied linear RGBA in the source primaries; alpha is 1 for camera video
    let (w, h, rgba) = frame.to_linear_f32_decimated(n);
    let src = Gamut::from_primaries(color.primaries);
    let gamut: Option<[[f32; 3]; 3]> = (src != Gamut::Bt709).then(|| {
        let m = filmcraft_color::spaces::gamut_matrix(src, Gamut::Bt709);
        m.map(|row| row.map(|v| v as f32))
    });
    let white = REFERENCE_WHITE_NITS as f32;
    let (kr, kb) = Matrix::Bt2020Ncl.kr_kb();
    let tone = is_hdr(&color).then(|| ToneMap::new(HDR_PEAK_NITS, REFERENCE_WHITE_NITS));
    let mut data = Vec::with_capacity(w.saturating_mul(h));
    for px in rgba.as_chunks::<4>().0 {
        let mut c = [px[0], px[1], px[2]];
        match color.transfer {
            // filmcraft decodes PQ with 1.0 = 100 cd/m²; working units have 1.0 = reference white
            Transfer::Pq => c = c.map(|v| v * 100.0 / white),
            // HLG decodes to scene light; BT.2100 OOTF (γ 1.2 on a 1000 cd/m² display)
            Transfer::Hlg => {
                let ys = (kr * c[0] + (1.0 - kr - kb) * c[1] + kb * c[2]).max(0.0);
                let k = HDR_PEAK_NITS as f32 * ys.powf(0.2) / white;
                c = c.map(|v| v * k);
            }
            _ => {}
        }
        if let Some(m) = &gamut {
            c = filmcraft_color::spaces::apply3(m, c);
        }
        c = c.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
        if let Some(t) = &tone {
            c = t.apply(c);
        }
        data.push(c);
    }
    data.resize(w.saturating_mul(h), [0.0; 3]);
    Rgb32f { width: w, height: h, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colr_wins_then_vui_then_defaults() {
        let d = resolve(640, 480, None, None);
        assert_eq!((d.matrix, d.range), (Matrix::Bt601, Range::Limited));
        let hd = resolve(1920, 1080, None, None);
        assert_eq!(hd.matrix, Matrix::Bt709);
        let vui = Codes { primaries: 9, transfer: 18, matrix: 9, full_range: Some(true) };
        let c = resolve(1920, 1080, Some(vui), None);
        assert_eq!((c.primaries, c.transfer, c.matrix, c.range), (Primaries::Bt2020, Transfer::Hlg, Matrix::Bt2020Ncl, Range::Full));
        let colr = Codes { primaries: 1, transfer: 1, matrix: 1, full_range: None };
        let c = resolve(1920, 1080, Some(vui), Some(colr));
        assert_eq!((c.primaries, c.transfer, c.matrix, c.range), (Primaries::Bt709, Transfer::Bt709, Matrix::Bt709, Range::Full));
        // unspecified (2) and out-of-range codes keep the earlier value
        let junk = Codes { primaries: 2, transfer: 999, matrix: 65535, full_range: None };
        assert_eq!(resolve(1920, 1080, Some(vui), Some(junk)).transfer, Transfer::Hlg);
    }

    /// The factor never takes the frame below `max_side`: 2560 px at `max_side` 1920 used to be
    /// decimated by 2 to 1280.
    #[test]
    fn decimation_keeps_the_frame_at_or_above_max_side() {
        assert_eq!(decimation(2560, 1440, Some(1920)), 1);
        assert_eq!(decimation(3840, 2160, Some(1920)), 2);
        // at, just below and just above a multiple: 3840 / 1280 = 3 exactly
        assert_eq!(decimation(3840, 2160, Some(1280)), 3);
        assert_eq!(decimation(3840, 2160, Some(1281)), 2);
        assert_eq!(decimation(3840, 2160, Some(1279)), 3);
        // the longer side decides, not the width
        assert_eq!(decimation(1080, 1920, Some(960)), 2);
        // at or under max_side, no limit, a zero limit, an empty frame: full size
        assert_eq!(decimation(1920, 1080, Some(1920)), 1);
        assert_eq!(decimation(1920, 1080, Some(1921)), 1);
        assert_eq!(decimation(1920, 1080, None), 1);
        assert_eq!(decimation(1920, 1080, Some(0)), 1);
        assert_eq!(decimation(0, 0, Some(64)), 1);
        for long in [1u32, 17, 1920, 4096, 8192, u32::MAX] {
            for m in [1u32, 7, 64, 1920, u32::MAX] {
                let n = decimation(long, 1, Some(m)) as u64;
                assert!(n >= 1 && (u64::from(long) / n >= u64::from(m).min(u64::from(long))), "{long} {m} {n}");
            }
        }
    }

    fn yuv444(code: u8, transfer: Transfer, matrix: Matrix, primaries: Primaries, range: Range) -> VideoFrame {
        use std::sync::Arc;
        let data = filmcraft_frame::PixelData::Yuv8 {
            planes: [Arc::new(vec![code]), Arc::new(vec![128]), Arc::new(vec![128])],
            chroma: filmcraft_frame::Chroma::C444,
            alpha: None,
        };
        VideoFrame {
            width: 1,
            height: 1,
            data,
            color: ColorInfo { transfer, primaries, matrix, range },
            par: (1, 1),
            pts: filmcraft_time::Tick::ZERO,
        }
    }

    fn grey(v: u8, transfer: Transfer, range: Range) -> [f32; 3] {
        to_rgb(&yuv444(v, transfer, Matrix::Bt2020Ncl, Primaries::Bt2020, range), 1).data[0]
    }

    /// HLG and PQ diffuse white land on the same, slightly rolled-off SDR level (the BT.2390 EETF
    /// maps a 1000 cd/m2 master into the 203 cd/m2 reference white), the curve is monotonic and
    /// never leaves 0..=1, and black stays black. A pixel here is real Y'CbCr: an RGB frame is
    /// linearised as sRGB whatever its transfer, so it would not test the HDR decode at all.
    #[test]
    fn hdr_reference_white_is_the_same_for_hlg_and_pq() {
        // HLG reference white is a 75 % signal; PQ's is 203 cd/m2, signal 0.5807 (code 148 of 255)
        let hlg = grey(191, Transfer::Hlg, Range::Full)[1];
        let pq = grey(148, Transfer::Pq, Range::Full)[1];
        assert!((0.70..=0.85).contains(&hlg), "HLG white {hlg}");
        assert!((hlg - pq).abs() < 0.02, "HLG {hlg} vs PQ {pq}");
        for (transfer, name) in [(Transfer::Hlg, "HLG"), (Transfer::Pq, "PQ")] {
            let ramp: Vec<f32> = (0..=255u8).map(|c| grey(c, transfer, Range::Full)[1]).collect();
            assert_eq!(ramp[0], 0.0, "{name} black");
            let dips: Vec<(usize, f32, f32)> =
                ramp.windows(2).enumerate().filter(|(_, w)| w[1] < w[0] - 1e-4).map(|(i, w)| (i, w[0], w[1])).collect();
            assert!(dips.is_empty(), "{name} not monotonic: {dips:?}");
            assert!(ramp.iter().all(|v| (0.0..=1.0 + 1e-4).contains(v)), "{name} out of range");
            // the top of the signal range ends at SDR white
            assert!(ramp[255] > 0.99, "{name} peak {}", ramp[255]);
            // shadows are not lifted: a quarter of the signal is far below diffuse white
            assert!(ramp[64] < 0.1, "{name} shadow {}", ramp[64]);
        }
        // limited range: the HLG reference white 75 % of the 16..235 code range is 180
        let hlg_limited = grey(180, Transfer::Hlg, Range::Limited)[1];
        assert!((hlg_limited - hlg).abs() < 0.03, "limited {hlg_limited} vs full {hlg}");
        // a signal above PQ's coded peak of the master clips to white
        assert!(grey(255, Transfer::Pq, Range::Full).iter().all(|&c| c <= 1.0 + 1e-4));
    }

    /// An SDR frame is linearised as BT.709 video does it, honouring the matrix (BT.601 vs BT.709)
    /// and range: expectations computed here from the matrices' Kr / Kb, not from the converter.
    #[test]
    fn sdr_matrix_and_range_are_applied() {
        let to_srgb_linear = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        // Y'CbCr (limited) = (126, 128, 200): a strong Cr
        let expect = |kr: f32, kb: f32| {
            let (y, cb, cr) = ((126.0 - 16.0) / 219.0, 0.0f32, (200.0 - 128.0) / 224.0);
            let r = y + 2.0 * (1.0 - kr) * cr;
            let b = y + 2.0 * (1.0 - kb) * cb;
            let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
            [r, g, b].map(|v| to_srgb_linear(v.clamp(0.0, 1.0)))
        };
        let frame = |matrix, range| {
            let data = filmcraft_frame::PixelData::Yuv8 {
                planes: [std::sync::Arc::new(vec![126]), std::sync::Arc::new(vec![128]), std::sync::Arc::new(vec![200])],
                chroma: filmcraft_frame::Chroma::C444,
                alpha: None,
            };
            let color = ColorInfo { matrix, range, ..ColorInfo::REC709 };
            VideoFrame { width: 1, height: 1, data, color, par: (1, 1), pts: filmcraft_time::Tick::ZERO }
        };
        for (matrix, kr, kb) in [(Matrix::Bt601, 0.299, 0.114), (Matrix::Bt709, 0.2126, 0.0722)] {
            let got = to_rgb(&frame(matrix, Range::Limited), 1).data[0];
            let want = expect(kr, kb);
            for c in 0..3 {
                assert!((got[c] - want[c]).abs() < 0.01, "{matrix:?} channel {c}: {got:?} vs {want:?}");
            }
        }
        // the two matrices really differ on this colour (the test would pass on a swapped pair otherwise)
        let (a, b) = (expect(0.299, 0.114), expect(0.2126, 0.0722));
        assert!((a[1] - b[1]).abs() > 0.02, "{a:?} {b:?}");
        // limited vs full range on neutral chroma: 128 is (128-16)/219 and 128/255 of the way up
        let mid = |range| to_rgb(&yuv444(128, Transfer::Bt709, Matrix::Bt709, Primaries::Bt709, range), 1).data[0][1];
        assert!((mid(Range::Limited) - to_srgb_linear((128.0 - 16.0) / 219.0)).abs() < 0.005);
        assert!((mid(Range::Full) - to_srgb_linear(128.0 / 255.0)).abs() < 0.005);
        // limited range clips below black and above white, full range does not
        let ends = |code, range| to_rgb(&yuv444(code, Transfer::Bt709, Matrix::Bt709, Primaries::Bt709, range), 1).data[0][1];
        assert_eq!((ends(0, Range::Limited), ends(255, Range::Limited)), (0.0, 1.0));
        assert!(ends(16, Range::Full) > 0.001 && ends(235, Range::Full) < 0.99);
    }

    /// Wide-gamut primaries are converted to Rec.709 (out-of-gamut channels clip at 0): the columns
    /// of the BT.2020 -> BT.709 (ITU-R BT.2087) and Display P3 -> BT.709 matrices.
    #[test]
    fn wide_gamut_primaries_become_rec709() {
        let rgb = |primaries, r: u8, g: u8, b: u8| {
            let mut f = VideoFrame::rgba8(1, 1, vec![r, g, b, 255]);
            f.color = ColorInfo { primaries, ..ColorInfo::REC709 };
            to_rgb(&f, 1).data[0]
        };
        let close = |got: [f32; 3], want: [f32; 3]| (0..3).all(|c| (got[c] - want[c]).abs() < 0.01);
        let (got, want) = (rgb(Primaries::Bt2020, 255, 0, 0), [1.6605, 0.0, 0.0]);
        assert!(close(got, want), "2020 red {got:?}");
        let (got, want) = (rgb(Primaries::Bt2020, 0, 255, 0), [0.0, 1.1329, 0.0]);
        assert!(close(got, want), "2020 green {got:?}");
        let (got, want) = (rgb(Primaries::P3D65, 255, 0, 0), [1.2249, 0.0, 0.0]);
        assert!(close(got, want), "P3 red {got:?}");
        let (got, want) = (rgb(Primaries::P3D65, 0, 255, 0), [0.0, 1.0419, 0.0]);
        assert!(close(got, want), "P3 green {got:?}");
        // white stays white in every gamut, and Rec.709 is untouched
        for p in [Primaries::Bt709, Primaries::Bt2020, Primaries::P3D65, Primaries::Bt601_525, Primaries::Bt601_625] {
            let w = rgb(p, 255, 255, 255);
            assert!(close(w, [1.0; 3]), "{p:?} white {w:?}");
        }
        assert_eq!(rgb(Primaries::Bt709, 255, 0, 0), [1.0, 0.0, 0.0]);
    }
}
