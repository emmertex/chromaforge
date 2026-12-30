//! Print colour: Print Adjustment (brightness and contrast that change the print only, to make up
//! for prints that come out darker or flatter than the screen) and the conversion of the photos
//! into the printer profile ([`lcc_codecs::printer`]), at 8 or 16 bits per channel.
//!
//! Order: Print Adjustment on the display-encoded sRGB photo, then the printer profile. Both run
//! on the photos the engine rendered for the print, after print sharpening.
//!
//! Print Adjustment curve (on display-encoded 0..1 values, endpoints fixed, monotone):
//! brightness `b ∈ [−1, 1]` is a power curve `v^(2^(−b))`; contrast `k ∈ [−1, 1]` blends towards
//! (or away from) the S-curve `3v² − 2v³`: `v + k·(s(v) − v)`, whose slope `1 + k·(s′ − 1)` stays
//! positive for |k| ≤ 1.
//!
//! Sources: own design.

use std::sync::Arc;

use lcc_codecs::printer::PrinterTransform;
pub use lcc_codecs::printer::profile_channels;
use lcc_layout::render::Rgb16;
use lcc_raster::Rgba8;

use crate::{PrintColor, PrintError, PrintIntent, Result};

/// Largest printer profile read (bytes).
pub const MAX_PROFILE_BYTES: u64 = lcc_codecs::display::MAX_PROFILE_BYTES as u64;

/// The Print Adjustment curve value of display-encoded `v` (0..1).
pub fn adjust_value(v: f32, brightness: f32, contrast: f32) -> f32 {
    let b = if brightness.is_finite() { (brightness / 100.0).clamp(-1.0, 1.0) } else { 0.0 };
    let k = if contrast.is_finite() { (contrast / 100.0).clamp(-1.0, 1.0) } else { 0.0 };
    let v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
    let v = v.powf(2f32.powf(-b));
    let s = v * v * (3.0 - 2.0 * v);
    (v + k * (s - v)).clamp(0.0, 1.0)
}

/// Everything [`PrintColor`] does to a photo, ready to apply.
#[derive(Clone, Debug, Default)]
pub struct ColorJob {
    /// 256-entry 8-bit Print Adjustment table and its 16-bit form (4096 steps), when on.
    curve8: Option<Vec<u8>>,
    curve16: Option<Vec<f32>>,
    transform: Option<PrinterTransform>,
    /// The printer profile, to tag the photos with in the output.
    pub profile: Option<Arc<Vec<u8>>>,
    /// The printer profile's description.
    pub profile_name: Option<String>,
}

const CURVE16_STEPS: usize = 4096;

impl ColorJob {
    /// The job for `color`; `profile` is the printer profile's bytes when `color.profile` is set.
    pub fn new(color: &PrintColor, profile: Option<Vec<u8>>) -> Result<ColorJob> {
        let adjust = color.adjust && (color.brightness != 0.0 || color.contrast != 0.0);
        let (curve8, curve16) = if adjust {
            let c8 = (0..256).map(|i| (adjust_value(i as f32 / 255.0, color.brightness, color.contrast) * 255.0).round() as u8).collect();
            let c16 = (0..=CURVE16_STEPS).map(|i| adjust_value(i as f32 / CURVE16_STEPS as f32, color.brightness, color.contrast)).collect();
            (Some(c8), Some(c16))
        } else {
            (None, None)
        };
        let (transform, profile) = match profile {
            Some(bytes) => {
                let intent = match color.intent {
                    PrintIntent::Perceptual => lcc_codecs::printer::PrintIntent::Perceptual,
                    PrintIntent::Relative => lcc_codecs::printer::PrintIntent::Relative,
                };
                let t = PrinterTransform::new(&bytes, intent, color.black_point_compensation)
                    .map_err(|e| PrintError::Invalid(format!("printer profile: {e}")))?;
                (Some(t), Some(Arc::new(bytes)))
            }
            None => (None, None),
        };
        let profile_name = transform.as_ref().and_then(|t| t.description.clone());
        Ok(ColorJob { curve8, curve16, transform, profile, profile_name })
    }

    /// Reads the printer profile `color.profile` names (if any) and builds the job.
    pub fn load(color: &PrintColor) -> Result<ColorJob> {
        let bytes = match color.profile.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            // the size cap holds while reading: a device or FIFO reports no size
            Some(path) => Some(lcc_readcap::read_with(std::path::Path::new(path), MAX_PROFILE_BYTES, lcc_readcap::Follow::Links).map_err(|e| {
                let why = match e {
                    lcc_readcap::ReadError::TooLarge(_) => "too large for an ICC profile".to_string(),
                    e => e.to_string(),
                };
                PrintError::Invalid(format!("printer profile {path}: {why}"))
            })?),
            None => None,
        };
        ColorJob::new(color, bytes)
    }

    /// `true` when applying changes nothing.
    pub fn is_identity(&self) -> bool {
        self.curve8.is_none() && self.transform.is_none()
    }

    /// Applies the adjustment and the profile to an 8-bit photo.
    pub fn apply8(&self, img: &mut Rgba8) {
        if self.is_identity() {
            return;
        }
        for p in &mut img.data {
            if let Some(c) = &self.curve8 {
                for v in &mut p[..3] {
                    *v = c.get(usize::from(*v)).copied().unwrap_or(*v);
                }
            }
            if let Some(t) = &self.transform {
                let o = t.apply([f32::from(p[0]) / 255.0, f32::from(p[1]) / 255.0, f32::from(p[2]) / 255.0]);
                for k in 0..3 {
                    p[k] = (o[k] * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    /// Applies the adjustment and the profile to a 16-bit photo.
    pub fn apply16(&self, img: &mut Rgb16) {
        if self.is_identity() {
            return;
        }
        let curve = |v: f32| -> f32 {
            let Some(c) = &self.curve16 else { return v };
            let f = v.clamp(0.0, 1.0) * CURVE16_STEPS as f32;
            let i = (f.floor() as usize).min(CURVE16_STEPS - 1);
            let t = f - i as f32;
            match (c.get(i), c.get(i + 1)) {
                (Some(a), Some(b)) => a + (b - a) * t,
                _ => v,
            }
        };
        for px in img.data.as_chunks_mut::<3>().0 {
            let mut v = [0f32; 3];
            for k in 0..3 {
                v[k] = curve(f32::from(px[k]) / 65535.0);
            }
            if let Some(t) = &self.transform {
                v = t.apply(v);
            }
            for k in 0..3 {
                px[k] = (v[k] * 65535.0).round().clamp(0.0, 65535.0) as u16;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjustment_curve_keeps_endpoints_and_is_monotone() {
        for (b, c) in [(0.0, 0.0), (50.0, 0.0), (-100.0, 0.0), (0.0, 100.0), (0.0, -100.0), (100.0, 100.0), (-100.0, -100.0)] {
            assert!(adjust_value(0.0, b, c) < 1e-6 && (adjust_value(1.0, b, c) - 1.0).abs() < 1e-6, "{b} {c}");
            let mut last = -1.0;
            for i in 0..=100 {
                let v = adjust_value(i as f32 / 100.0, b, c);
                assert!(v >= last - 1e-6, "{b} {c} at {i}");
                last = v;
            }
        }
        assert!(adjust_value(0.5, 50.0, 0.0) > 0.55, "brightness lifts midtones");
        assert!(adjust_value(0.25, 0.0, 50.0) < 0.25 && adjust_value(0.75, 0.0, 50.0) > 0.75, "contrast spreads");
        assert!(adjust_value(f32::NAN, f32::NAN, f32::INFINITY).is_finite());
    }

    #[test]
    fn job_adjusts_8_and_16_bit_alike_and_off_is_identity() {
        let off = ColorJob::new(&PrintColor { adjust: true, ..PrintColor::default() }, None).unwrap();
        assert!(off.is_identity());
        let c = PrintColor { adjust: true, brightness: 40.0, contrast: 20.0, ..PrintColor::default() };
        let job = ColorJob::new(&c, None).unwrap();
        let mut a = Rgba8::new(1, 1);
        a.data[0] = [100, 128, 200, 255];
        job.apply8(&mut a);
        let mut d = Rgb16 { width: 1, height: 1, data: vec![100 * 257, 128 * 257, 200 * 257] };
        job.apply16(&mut d);
        for k in 0..3 {
            assert!((i32::from(a.data[0][k]) - i32::from(d.data[k] / 257)).abs() <= 1, "{:?} vs {:?}", a.data[0], d.data);
        }
        assert!(a.data[0][1] > 128);
    }

    #[test]
    fn printer_profile_converts_and_bad_profiles_are_errors() {
        let p = lcc_codecs::icc::write_named(lcc_codecs::space::NamedSpace::AdobeRgb);
        let job = ColorJob::new(&PrintColor::default(), Some(p)).unwrap();
        assert!(job.profile.is_some());
        let mut a = Rgba8::new(1, 1);
        a.data[0] = [0, 255, 0, 255];
        job.apply8(&mut a);
        assert!(a.data[0][0] > 100 && a.data[0][2] > 30, "{:?}", a.data[0]);
        assert!(ColorJob::new(&PrintColor::default(), Some(b"nope".to_vec())).is_err());
        let missing = PrintColor { profile: Some("/nonexistent/printer.icc".into()), ..PrintColor::default() };
        assert!(ColorJob::load(&missing).is_err());
        assert!(ColorJob::load(&PrintColor::default()).unwrap().is_identity());
        let blank = PrintColor { profile: Some("   ".into()), ..PrintColor::default() };
        assert!(ColorJob::load(&blank).unwrap().is_identity(), "a blank path is no profile");
    }

    /// The profile is read through a cap that holds: at the largest size the bytes are parsed, a byte over is
    /// refused unread, and what is not a plain file is never opened.
    #[test]
    fn a_profile_path_is_read_with_a_cap() {
        let dir = std::env::temp_dir().join(format!("lcc-print-profile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let load = |path: &std::path::Path| {
            let c = PrintColor { profile: Some(path.to_string_lossy().into_owned()), ..PrintColor::default() };
            ColorJob::load(&c).unwrap_err().to_string()
        };
        let sized = |name: &str, len: u64| {
            let p = dir.join(name);
            std::fs::File::create(&p).unwrap().set_len(len).unwrap();
            p
        };
        let at = load(&sized("at.icc", MAX_PROFILE_BYTES));
        assert!(!at.contains("too large"), "{at}");
        let over = load(&sized("over.icc", MAX_PROFILE_BYTES + 1));
        // the read cap's own message: the parser has a size check of its own behind it
        assert!(over.contains("too large for an ICC profile"), "{over}");
        assert!(load(&dir).contains("not a regular file"), "{}", load(&dir));
        #[cfg(unix)]
        {
            let device = load(std::path::Path::new("/dev/null"));
            assert!(device.contains("not a regular file"), "{device}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn print_adjustment_is_applied_only_when_on() {
        let c = PrintColor { adjust: false, brightness: 40.0, contrast: 20.0, ..PrintColor::default() };
        assert!(ColorJob::new(&c, None).unwrap().is_identity());
        for c in [PrintColor { brightness: 40.0, ..c.clone() }, PrintColor { contrast: 20.0, brightness: 0.0, ..c.clone() }] {
            assert!(!ColorJob::new(&PrintColor { adjust: true, ..c }, None).unwrap().is_identity());
        }
    }

    #[test]
    fn brightness_and_contrast_stop_at_100() {
        for v in [0.1, 0.3, 0.8] {
            assert_eq!(adjust_value(v, 150.0, 0.0), adjust_value(v, 100.0, 0.0));
            assert_eq!(adjust_value(v, -150.0, 0.0), adjust_value(v, -100.0, 0.0));
            assert_eq!(adjust_value(v, 0.0, 150.0), adjust_value(v, 0.0, 100.0));
            assert_eq!(adjust_value(v, 0.0, -150.0), adjust_value(v, 0.0, -100.0));
            assert!(adjust_value(v, 99.0, 0.0) < adjust_value(v, 100.0, 0.0), "99 is under the limit");
        }
        // the ends of the 16-bit table
        let job = ColorJob::new(&PrintColor { adjust: true, brightness: 30.0, ..PrintColor::default() }, None).unwrap();
        let mut d = Rgb16 { width: 1, height: 1, data: vec![0, 65534, 65535] };
        job.apply16(&mut d);
        assert!(d.data[0] == 0 && d.data[1] >= 65533 && d.data[2] == 65535, "{:?}", d.data);
    }

    #[test]
    fn a_profile_converts_8_and_16_bit_alike() {
        let p = lcc_codecs::icc::write_named(lcc_codecs::space::NamedSpace::AdobeRgb);
        let job = ColorJob::new(&PrintColor::default(), Some(p)).unwrap();
        let mut a = Rgba8::new(1, 1);
        a.data[0] = [30, 220, 90, 255];
        job.apply8(&mut a);
        let mut d = Rgb16 { width: 1, height: 1, data: vec![30 * 257, 220 * 257, 90 * 257] };
        job.apply16(&mut d);
        assert_ne!(d.data, vec![30 * 257, 220 * 257, 90 * 257], "the profile was applied to the 16-bit photo");
        for k in 0..3 {
            assert!((i32::from(a.data[0][k]) - i32::from(d.data[k] / 257)).abs() <= 1, "{:?} vs {:?}", a.data[0], d.data);
        }
    }

    /// Black point compensation belongs to Relative Colorimetric: a profile whose black is dull has a black point
    /// to compensate under that intent and none under Perceptual.
    #[test]
    fn each_intent_reaches_the_printer_transform() {
        let mut p = moxcms::ColorProfile::new_from_slice(&lcc_codecs::icc::write_named(lcc_codecs::space::NamedSpace::Srgb)).unwrap();
        let dull = moxcms::ToneReprCurve::Lut((0..=255u32).map(|i| (3000 + i * (65535 - 3000) / 255) as u16).collect());
        (p.red_trc, p.green_trc, p.blue_trc) = (Some(dull.clone()), Some(dull.clone()), Some(dull));
        let bytes = p.encode().unwrap();
        let black = |intent| {
            let c = PrintColor { intent, black_point_compensation: true, ..PrintColor::default() };
            ColorJob::new(&c, Some(bytes.clone())).unwrap().transform.map(|t| t.black_point)
        };
        assert!(black(PrintIntent::Relative).is_some_and(|b| b > 0.0), "{:?}", black(PrintIntent::Relative));
        assert_eq!(black(PrintIntent::Perceptual), Some(0.0));
    }
}
