//! Output encoding: the colour space (primaries + transfer curve) and sample format a render is
//! delivered in. Previews are 8-bit sRGB, or 8-bit in a monitor's own primaries when the frontend
//! has a display profile ([`DisplaySpace`]); exports may ask for a wide-gamut space and/or 16-bit or
//! linear float samples.
//!
//! The per-pixel stage works in scene-linear Rec.2020 and ends by converting to the target's
//! primaries, gamut mapping into the *target* gamut, and encoding. Tone curves and grain operate on
//! sRGB-curve-encoded values of the target primaries (identical to the sRGB path when the target is
//! sRGB); afterwards the values are re-encoded with the target's own curve.

use lcc_color::{ADOBE_RGB, DISPLAY_P3, Mat3, PROPHOTO, REC2020, RgbSpace, SRGB};
use serde::{Deserialize, Serialize};

/// The RGB space an image is rendered into.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutputSpace {
    #[default]
    Srgb,
    DisplayP3,
    /// Primaries and gamma of the published Adobe RGB (1998) specification ("compatible": our own
    /// profile, built from the published numbers).
    AdobeRgb,
    ProPhoto,
    Rec2020,
}

/// The encoding curve of an [`OutputSpace`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OutputTrc {
    /// IEC 61966-2-1 (sRGB, Display P3).
    Srgb,
    /// Pure power law: encoded = linear^(1/g).
    Gamma(f32),
    /// ITU-R BT.709 / BT.2020 OETF.
    Rec709,
}

impl OutputTrc {
    /// Linear → encoded (input clamped to 0..1).
    pub fn encode(self, v: f32) -> f32 {
        let v = v.clamp(0.0, 1.0);
        match self {
            OutputTrc::Srgb => lcc_color::transfer::linear_to_srgb(v),
            OutputTrc::Gamma(g) => v.powf(1.0 / g),
            OutputTrc::Rec709 => {
                if v < 0.018 {
                    v * 4.5
                } else {
                    1.099 * v.powf(0.45) - 0.099
                }
            }
        }
    }

    /// Encoded → linear (input clamped to 0..1).
    pub fn decode(self, e: f32) -> f32 {
        let e = e.clamp(0.0, 1.0);
        match self {
            OutputTrc::Srgb => lcc_color::transfer::srgb_to_linear(e),
            OutputTrc::Gamma(g) => e.powf(g),
            OutputTrc::Rec709 => {
                if e < 0.081 {
                    e / 4.5
                } else {
                    ((e + 0.099) / 1.099).powf(1.0 / 0.45)
                }
            }
        }
    }

    /// Code for the GPU kernel: 0 sRGB, 1 gamma, 2 Rec.709.
    pub fn code(self) -> (u32, f32) {
        match self {
            OutputTrc::Srgb => (0, 1.0),
            OutputTrc::Gamma(g) => (1, g),
            OutputTrc::Rec709 => (2, 1.0),
        }
    }
}

impl OutputSpace {
    pub const ALL: [OutputSpace; 5] = [OutputSpace::Srgb, OutputSpace::DisplayP3, OutputSpace::AdobeRgb, OutputSpace::ProPhoto, OutputSpace::Rec2020];

    pub fn rgb_space(self) -> RgbSpace {
        match self {
            OutputSpace::Srgb => SRGB,
            OutputSpace::DisplayP3 => DISPLAY_P3,
            OutputSpace::AdobeRgb => ADOBE_RGB,
            OutputSpace::ProPhoto => PROPHOTO,
            OutputSpace::Rec2020 => REC2020,
        }
    }

    pub fn trc(self) -> OutputTrc {
        match self {
            OutputSpace::Srgb | OutputSpace::DisplayP3 => OutputTrc::Srgb,
            OutputSpace::AdobeRgb => OutputTrc::Gamma(563.0 / 256.0),
            OutputSpace::ProPhoto => OutputTrc::Gamma(1.8),
            OutputSpace::Rec2020 => OutputTrc::Rec709,
        }
    }

    /// User-facing name.
    pub fn label(self) -> &'static str {
        match self {
            OutputSpace::Srgb => "sRGB",
            OutputSpace::DisplayP3 => "Display P3",
            OutputSpace::AdobeRgb => "Adobe RGB (1998) compatible",
            OutputSpace::ProPhoto => "ProPhoto RGB",
            OutputSpace::Rec2020 => "Rec. 2020",
        }
    }

    pub fn parse(s: &str) -> Option<OutputSpace> {
        let k: String = s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
        Some(match k.as_str() {
            "srgb" => OutputSpace::Srgb,
            "displayp3" | "p3" => OutputSpace::DisplayP3,
            "adobergb" | "adobergb1998" | "adobergb1998compatible" | "widegamutrgb" => OutputSpace::AdobeRgb,
            "prophoto" | "prophotorgb" | "rommrgb" => OutputSpace::ProPhoto,
            "rec2020" | "bt2020" | "itur2020" => OutputSpace::Rec2020,
            _ => return None,
        })
    }

    /// Linear Rec.2020 → linear target RGB (Bradford-adapted for D50 targets), row-major.
    pub fn from_working(self) -> [[f32; 3]; 3] {
        REC2020.to_space(&self.rgb_space()).to_f32()
    }

    /// Luminance weights of the target's linear RGB, as the gamut mapper uses them. sRGB keeps the
    /// rounded BT.709 weights the pipeline has always used (byte-identical previews and exports).
    pub fn luma(self) -> [f32; 3] {
        match self {
            OutputSpace::Srgb => [0.2126, 0.7152, 0.0722],
            o => o.rgb_space().luma().map(|v| v as f32),
        }
    }
}

/// A monitor's RGB as a preview target (from its ICC display profile): previews render into the
/// display's own primaries, gamut mapped into the display's gamut, encoded with the sRGB curve.
/// The frontend then takes that encoding to the display's real device values
/// (`lcc_codecs::display`). Exports never use it.
#[derive(Clone, Copy, Debug)]
pub struct DisplaySpace {
    /// Linear display RGB ← linear Rec.2020 (the inverse of the matrix [`DisplaySpace::new`] takes).
    pub from_working: [[f32; 3]; 3],
    /// Linear Rec.2020 ← linear display RGB (the matrix [`DisplaySpace::new`] took): what reads a pixel drawn
    /// into the display's primaries back as a working-space colour.
    pub to_working: [[f32; 3]; 3],
    /// Luminance weights of the display's linear RGB (gamut mapping).
    pub luma: [f32; 3],
    /// Identifies the display profile (part of render keys).
    pub id: u64,
}

impl DisplaySpace {
    /// From the display's linear RGB → linear Rec.2020 matrix (display white → (1, 1, 1)).
    /// `None` for a singular or non-finite matrix.
    pub fn new(to_working: Mat3, id: u64) -> Option<DisplaySpace> {
        let from = to_working.inverse()?;
        let luma = REC2020.to_xyz().mul(&to_working).0[1];
        let all = to_working.0.iter().chain(from.0.iter()).flatten().chain(luma.iter());
        if all.clone().any(|v| !v.is_finite()) || (luma.iter().sum::<f64>() - 1.0).abs() > 1e-3 {
            return None;
        }
        Some(DisplaySpace { from_working: from.to_f32(), to_working: to_working.to_f32(), luma: luma.map(|v| v as f32), id })
    }

    /// Linear sRGB ← linear display RGB: an HDR view rendered into this display's primaries is handed to the window
    /// as these values, negative where a colour lies outside sRGB (scRGB).
    pub fn to_linear_srgb(&self) -> [[f32; 3]; 3] {
        let from_working = REC2020.to_space(&SRGB).to_f32();
        std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| from_working[r][k] * self.to_working[k][c]).sum()))
    }

    /// A display that is exactly `space`'s primaries (tests, and the sRGB identity).
    pub fn of(space: OutputSpace, id: u64) -> Option<DisplaySpace> {
        DisplaySpace::new(space.rgb_space().to_space(&REC2020), id)
    }
}

impl PartialEq for DisplaySpace {
    fn eq(&self, o: &Self) -> bool {
        self.id == o.id
    }
}

impl Eq for DisplaySpace {}

/// Soft proofing: render as if the result were converted to `space` (colours outside its gamut
/// are mapped into it, then shown in the render's own space), optionally painting what the
/// destination can't hold (`dest_warning`, red) and what the display can't show
/// (`display_warning`, blue) — Lightroom's destination and monitor gamut warnings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Proof {
    pub space: OutputSpace,
    pub dest_warning: bool,
    pub display_warning: bool,
    /// An output-device profile to proof against instead of `space` (a printer / paper profile):
    /// the id [`register_proof_profile`] gave its table; 0 = none. An id with no table is ignored.
    #[serde(skip_serializing_if = "is_zero_id")]
    pub profile: u64,
}

fn is_zero_id(v: &u64) -> bool {
    *v == 0
}

/// A soft-proof table for an output-device profile, built by the caller's CMS: `n³` entries over
/// working-space (linear Rec.2020) RGB encoded with the sRGB curve, index `(r * n + g) * n + b`,
/// each the colour the device reproduces (linear Rec.2020, paper white already applied when the
/// proof simulates paper and ink) and, in `[3]`, how far outside the device gamut the colour is
/// (0 inside; above [`PROOF_GAMUT_TOLERANCE`] counts as outside).
#[derive(Clone, Debug, PartialEq)]
pub struct ProofLut {
    n: usize,
    data: Vec<[f32; 4]>,
}

/// Gamut distance (sRGB-curve code values, 0..1) above which a colour is out of the proof gamut.
pub const PROOF_GAMUT_TOLERANCE: f32 = 0.02;

impl ProofLut {
    /// `None` unless `data` holds `n³` finite entries with `2 ≤ n ≤ 129`.
    pub fn new(n: usize, data: Vec<[f32; 4]>) -> Option<ProofLut> {
        let ok = (2..=129).contains(&n) && data.len() == n * n * n && data.iter().flatten().all(|v| v.is_finite());
        ok.then_some(ProofLut { n, data })
    }

    /// The proofed colour and gamut distance of working-space `rgb` (trilinear).
    pub fn sample(&self, rgb: [f32; 3]) -> ([f32; 3], f32) {
        let m = (self.n - 1) as f32;
        let f = rgb.map(|v| lcc_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0)) * m);
        let i0 = f.map(|v| (v.floor() as usize).min(self.n - 2));
        let t = [f[0] - i0[0] as f32, f[1] - i0[1] as f32, f[2] - i0[2] as f32];
        let mut acc = [0.0f32; 4];
        for corner in 0..8usize {
            let b = [corner >> 2 & 1, corner >> 1 & 1, corner & 1];
            let w: f32 = (0..3).map(|k| if b[k] == 1 { t[k] } else { 1.0 - t[k] }).product();
            let idx = ((i0[0] + b[0]) * self.n + i0[1] + b[1]) * self.n + i0[2] + b[2];
            if let Some(e) = self.data.get(idx) {
                for k in 0..4 {
                    acc[k] += e[k] * w;
                }
            }
        }
        ([acc[0], acc[1], acc[2]], acc[3])
    }
}

/// Proof tables by id (a few: the profiles a session proofs against).
static PROOF_PROFILES: std::sync::Mutex<Vec<(u64, std::sync::Arc<ProofLut>)>> = std::sync::Mutex::new(Vec::new());
const PROOF_PROFILES_KEPT: usize = 8;

/// Make `lut` available to renders as [`Proof::profile`] `id` (any nonzero number that identifies
/// the profile and its options, e.g. a hash). Returns `id` (`1` for `0`).
pub fn register_proof_profile(id: u64, lut: ProofLut) -> u64 {
    let id = id.max(1);
    let mut v = PROOF_PROFILES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    insert_proof_profile(&mut v, id, lut);
    id
}

/// `lut` as `id` (the newest), replacing a table already there under `id`, and only the newest
/// [`PROOF_PROFILES_KEPT`] kept.
fn insert_proof_profile(v: &mut Vec<(u64, std::sync::Arc<ProofLut>)>, id: u64, lut: ProofLut) {
    v.retain(|(k, _)| *k != id);
    v.push((id, std::sync::Arc::new(lut)));
    let extra = v.len().saturating_sub(PROOF_PROFILES_KEPT);
    v.drain(..extra);
}

/// The table registered as `id`.
pub fn proof_profile(id: u64) -> Option<std::sync::Arc<ProofLut>> {
    if id == 0 {
        return None;
    }
    let v = PROOF_PROFILES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    v.iter().find(|(k, _)| *k == id).map(|(_, l)| l.clone())
}

/// Warning colours (sRGB-encoded): destination gamut red, display gamut blue.
pub const PROOF_DEST_WARNING: [f32; 3] = [1.0, 0.0, 0.0];
pub const PROOF_DISPLAY_WARNING: [f32; 3] = [0.0, 0.25, 1.0];

/// [`Proof`] as the per-pixel stage uses it.
#[derive(Clone, Debug)]
pub struct ProofParams {
    /// The output-device table (replaces `to_proof` / `proof_to_out` when present).
    pub table: Option<std::sync::Arc<ProofLut>>,
    /// Linear Rec.2020 → linear proof RGB, its luminance weights, linear proof → linear output RGB.
    pub to_proof: [[f32; 3]; 3],
    pub luma: [f32; 3],
    pub proof_to_out: [[f32; 3]; 3],
    pub dest_warning: bool,
    pub display_warning: bool,
}

impl Proof {
    pub fn key(self) -> u64 {
        ((self.space as u64 + 1) | (self.dest_warning as u64) << 8 | (self.display_warning as u64) << 9) ^ self.profile.rotate_left(16)
    }

    pub fn params(self, out: OutputSpace) -> ProofParams {
        ProofParams {
            table: proof_profile(self.profile),
            to_proof: self.space.from_working(),
            luma: self.space.luma(),
            proof_to_out: self.space.rgb_space().to_space(&out.rgb_space()).to_f32(),
            dest_warning: self.dest_warning,
            display_warning: self.display_warning,
        }
    }

    /// [`Self::params`] for a render into a display's primaries: the display warning then shows
    /// what *this* display can't show.
    pub fn params_display(self, d: &DisplaySpace) -> ProofParams {
        let proof_to_working = self.space.rgb_space().to_space(&REC2020).to_f32();
        ProofParams { proof_to_out: mul33(&d.from_working, &proof_to_working), ..self.params(OutputSpace::Srgb) }
    }
}

fn mul33(a: &[[f32; 3]; 3], b: &[[f32; 3]; 3]) -> [[f32; 3]; 3] {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}

/// Sample format of a render.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutputDepth {
    /// 8-bit display-encoded ([`crate::Rendered::image`] only).
    #[default]
    U8,
    /// 16-bit display-encoded RGB in [`crate::Rendered::deep`].
    U16,
    /// 32-bit float *linear* RGB (target primaries, 0..1) in [`crate::Rendered::deep`].
    F32Linear,
    /// 32-bit float linear RGB (target primaries) of the HDR render: SDR white = 1, highlights up
    /// to [`lcc_develop::Hdr::peak`]. With HDR off this is [`OutputDepth::F32Linear`].
    F32Hdr,
}

/// High-bit-depth RGB samples (3 per pixel, interleaved, row-major).
#[derive(Clone, Debug, PartialEq)]
pub enum DeepSamples {
    U16(Vec<u16>),
    F32(Vec<f32>),
}

/// A high-bit-depth render ([`OutputDepth::U16`] / [`OutputDepth::F32Linear`]).
#[derive(Clone, Debug, PartialEq)]
pub struct DeepImage {
    pub width: usize,
    pub height: usize,
    pub space: OutputSpace,
    pub samples: DeepSamples,
}

impl DeepImage {
    /// The same image reduced to 8 bits, display-encoded with the space's curve.
    pub fn to_rgba8(&self) -> lcc_raster::Rgba8 {
        let mut out = lcc_raster::Rgba8::new(self.width, self.height);
        let trc = self.space.trc();
        let w = self.width;
        // (rows in parallel: the float arm is a `powf` per channel; samples fewer than the size
        // claims convert what is there and leave the rest of the row, and the rows after it, as they are)
        lcc_raster::par_rows(&mut out.data, w, |y, row| match &self.samples {
            DeepSamples::U16(v) => {
                let from = v.get(y.saturating_mul(w).saturating_mul(3)..).unwrap_or_default();
                for (p, c) in row.iter_mut().zip(from.as_chunks::<3>().0) {
                    *p = [c[0], c[1], c[2]].map(|x| ((x as u32 * 255 + 32767) / 65535) as u8).into_rgba();
                }
            }
            DeepSamples::F32(v) => {
                let from = v.get(y.saturating_mul(w).saturating_mul(3)..).unwrap_or_default();
                for (p, c) in row.iter_mut().zip(from.as_chunks::<3>().0) {
                    *p = [c[0], c[1], c[2]].map(|x| (trc.encode(x) * 255.0 + 0.5) as u8).into_rgba();
                }
            }
        });
        out
    }

    /// Crop to `[x0, x0+w) × [y0, y0+h)` (clamped to the image).
    pub fn crop(&self, x0: usize, y0: usize, w: usize, h: usize) -> Self {
        let x0 = x0.min(self.width);
        let y0 = y0.min(self.height);
        let w = w.min(self.width - x0);
        let h = h.min(self.height - y0);
        fn rows<T: Copy>(v: &[T], width: usize, x0: usize, y0: usize, w: usize, h: usize) -> Vec<T> {
            let mut out = Vec::with_capacity(w.saturating_mul(h).saturating_mul(3));
            for y in y0..y0 + h {
                let at = y.saturating_mul(width).saturating_add(x0).saturating_mul(3);
                out.extend_from_slice(v.get(at..at.saturating_add(3 * w)).unwrap_or_default());
            }
            out
        }
        let samples = match &self.samples {
            DeepSamples::U16(v) => DeepSamples::U16(rows(v, self.width, x0, y0, w, h)),
            DeepSamples::F32(v) => DeepSamples::F32(rows(v, self.width, x0, y0, w, h)),
        };
        Self { width: w, height: h, space: self.space, samples }
    }
}

trait IntoRgba {
    fn into_rgba(self) -> [u8; 4];
}

impl IntoRgba for [u8; 3] {
    fn into_rgba(self) -> [u8; 4] {
        [self[0], self[1], self[2], 255]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trcs_invert() {
        for o in OutputSpace::ALL {
            let t = o.trc();
            for i in 0..=100 {
                let x = i as f32 / 100.0;
                assert!((t.decode(t.encode(x)) - x).abs() < 1e-5, "{o:?} {x}");
            }
        }
    }

    #[test]
    fn white_maps_to_white() {
        for o in OutputSpace::ALL {
            let m = o.from_working();
            for row in m {
                assert!((row.iter().sum::<f32>() - 1.0).abs() < 1e-4, "{o:?}");
            }
            assert!((o.luma().iter().sum::<f32>() - 1.0).abs() < 1e-4);
        }
    }

    // ---- ProofLut ----

    fn zeros(n: usize) -> Vec<[f32; 4]> {
        vec![[0.0; 4]; n * n * n]
    }

    /// The size bounds: a table is 2..=129 entries a side (a 1-entry cube has nothing to
    /// interpolate; 129 is the largest cube a profile builder makes), `n³` entries, all finite.
    #[test]
    fn a_proof_table_takes_two_to_129_entries_a_side() {
        assert!(ProofLut::new(0, Vec::new()).is_none(), "0 a side");
        assert!(ProofLut::new(1, zeros(1)).is_none(), "1 a side");
        assert!(ProofLut::new(2, zeros(2)).is_some(), "2 a side");
        assert!(ProofLut::new(129, zeros(129)).is_some(), "129 a side");
        assert!(ProofLut::new(130, zeros(130)).is_none(), "130 a side");
        // the entry count must be n³
        let mut short = zeros(3);
        short.pop();
        assert!(ProofLut::new(3, short).is_none(), "one entry short");
        let mut long = zeros(3);
        long.push([0.0; 4]);
        assert!(ProofLut::new(3, long).is_none(), "one entry over");
        // and finite
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut d = zeros(3);
            d[13][3] = bad;
            assert!(ProofLut::new(3, d).is_none(), "{bad} entry");
        }
    }

    /// A table whose entry at node `(i, j, k)` is `[r, g / 2, b / 4, r]` of the node's code values
    /// (`i / (n - 1)` …): trilinear sampling of it gives back those linear functions of the code value.
    fn ramp(n: usize) -> ProofLut {
        let m = (n - 1) as f32;
        let mut d = Vec::new();
        for i in 0..n {
            for j in 0..n {
                for k in 0..n {
                    let (r, g, b) = (i as f32 / m, j as f32 / m, k as f32 / m);
                    d.push([r, g * 0.5, b * 0.25, r]);
                }
            }
        }
        ProofLut::new(n, d).expect("a valid table")
    }

    /// Sampling is trilinear over the sRGB-encoded working colour: each output channel follows its
    /// own input channel (not another's), between nodes too, whatever the table's size.
    #[test]
    fn sampling_a_proof_table_follows_each_channel_between_the_nodes() {
        let enc = |v: f32| lcc_color::transfer::linear_to_srgb(v);
        for n in [2usize, 3, 5, 17] {
            let lut = ramp(n);
            for rgb in [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [0.18, 0.5, 0.9], [0.9, 0.02, 0.33], [0.5, 0.5, 0.5]] {
                let (c, gamut) = lut.sample(rgb);
                let want = [enc(rgb[0]), enc(rgb[1]) * 0.5, enc(rgb[2]) * 0.25];
                for k in 0..3 {
                    assert!((c[k] - want[k]).abs() < 1e-4, "n {n} {rgb:?} channel {k}: {} vs {}", c[k], want[k]);
                }
                assert!((gamut - enc(rgb[0])).abs() < 1e-4, "n {n} {rgb:?} gamut distance {gamut}");
            }
        }
        // outside 0..1 is held at the edge, not read past the table
        let lut = ramp(4);
        assert_eq!(lut.sample([2.0, -1.0, 0.5]), lut.sample([1.0, 0.0, 0.5]));
        // a hostile sample point still answers (no panic)
        let _ = lut.sample([f32::NAN, f32::INFINITY, f32::NEG_INFINITY]);
    }

    /// The registry keeps the newest eight tables: the ninth drops the oldest, registering an id again
    /// replaces its table and makes it the newest.
    #[test]
    fn the_proof_registry_keeps_the_newest_eight() {
        let tiny = |x: f32| ProofLut::new(2, vec![[x; 4]; 8]).expect("a valid table");
        let mut v = Vec::new();
        for id in 1..=8u64 {
            insert_proof_profile(&mut v, id, tiny(id as f32));
        }
        let ids = |v: &Vec<(u64, std::sync::Arc<ProofLut>)>| v.iter().map(|(k, _)| *k).collect::<Vec<_>>();
        assert_eq!(ids(&v), (1..=8).collect::<Vec<_>>(), "eight tables all stay");
        insert_proof_profile(&mut v, 9, tiny(9.0));
        assert_eq!(ids(&v), (2..=9).collect::<Vec<_>>(), "the ninth drops the oldest only");
        // an id registered again is replaced, not added twice, and becomes the newest
        insert_proof_profile(&mut v, 5, tiny(50.0));
        assert_eq!(ids(&v), vec![2, 3, 4, 6, 7, 8, 9, 5]);
        assert_eq!(v.last().map(|(_, l)| l.sample([0.0; 3]).1), Some(50.0), "the new table is the one kept");
        insert_proof_profile(&mut v, 10, tiny(10.0));
        assert_eq!(ids(&v), vec![3, 4, 6, 7, 8, 9, 5, 10], "the re-registered id outlives the older ones");
        // id 0 means "none": it registers as 1 and is never found as 0
        assert_eq!(register_proof_profile(0, tiny(1.0)), 1);
        assert!(proof_profile(0).is_none());
    }

    // ---- DeepImage ----

    fn deep_u16(w: usize, h: usize, samples: Vec<u16>) -> DeepImage {
        DeepImage { width: w, height: h, space: OutputSpace::Srgb, samples: DeepSamples::U16(samples) }
    }

    /// 16-bit samples reduce to 8 bits by rounding to the nearest code (65535 / 255 = 257 steps a
    /// code), over every 16-bit value; the companion is opaque.
    #[test]
    fn sixteen_bit_samples_round_to_the_nearest_eight_bit_code() {
        let mut v: Vec<u16> = (0..=u16::MAX).collect();
        while !v.len().is_multiple_of(3) {
            v.push(0);
        }
        let n = v.len() / 3;
        let img = deep_u16(n, 1, v.clone());
        let out = img.to_rgba8();
        assert_eq!(out.data.len(), n);
        for (p, c) in out.data.iter().zip(v.chunks(3)) {
            for k in 0..3 {
                let want = (c[k] as f64 / 257.0).round() as u8;
                assert_eq!(p[k], want, "16-bit {}", c[k]);
            }
            assert_eq!(p[3], 255, "opaque");
        }
    }

    /// Float samples are display-encoded with the space's curve and rounded to the nearest code,
    /// in every output space; out-of-range samples hold at the ends.
    #[test]
    fn float_samples_encode_and_round_to_the_nearest_eight_bit_code() {
        for space in OutputSpace::ALL {
            let trc = space.trc();
            let xs: Vec<f32> = (0..=2000).map(|i| i as f32 / 2000.0).collect();
            let mut samples: Vec<f32> = xs.iter().flat_map(|x| [*x, *x, *x]).collect();
            // out of range and not a number
            samples.extend([2.0, 2.0, 2.0, -1.0, -1.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY]);
            let n = samples.len() / 3;
            let img = DeepImage { width: n, height: 1, space, samples: DeepSamples::F32(samples) };
            let out = img.to_rgba8();
            for (p, x) in out.data.iter().zip(&xs) {
                let exact = trc.encode(*x) * 255.0;
                assert!((p[0] as f32 - exact).abs() <= 0.5 + 1e-3, "{space:?} {x}: code {} for {exact}", p[0]);
                assert_eq!(p[0], p[1]);
                assert_eq!(p[3], 255);
            }
            let tail = &out.data[xs.len()..];
            assert_eq!(tail[0][0], 255, "{space:?}: above 1 is white");
            assert_eq!(tail[1][0], 0, "{space:?}: below 0 is black");
            assert_eq!(out.data[0][0], 0);
            assert_eq!(out.data[xs.len() - 1][0], 255);
        }
    }

    /// Samples fewer than the size claims convert what is there and leave the rest, without panicking.
    #[test]
    fn a_short_deep_image_converts_what_it_has() {
        let img = deep_u16(4, 2, vec![65535; 3 * 5]);
        let out = img.to_rgba8();
        assert_eq!(out.data.len(), 8);
        assert!(out.data[..5].iter().all(|p| p[..3] == [255, 255, 255]));
        assert!(out.data[5..].iter().all(|p| p[..3] == [0, 0, 0]));
        assert!(deep_u16(0, 0, Vec::new()).to_rgba8().data.is_empty());
    }

    /// Rows convert side by side but each pixel lands where it came from: a many-row image of
    /// distinct pixels, 16-bit and float, matches a plain pixel-by-pixel reduction.
    #[test]
    fn deep_rows_convert_into_their_own_pixels() {
        let (w, h) = (37usize, 29usize);
        let u: Vec<u16> = (0..w * h * 3).map(|i| ((i * 2749) % 65536) as u16).collect();
        let out = deep_u16(w, h, u.clone()).to_rgba8();
        assert_eq!((out.width, out.height), (w, h));
        for (i, p) in out.data.iter().enumerate() {
            for k in 0..3 {
                assert_eq!(p[k], (u[i * 3 + k] as f64 / 257.0).round() as u8, "pixel {i} channel {k}");
            }
        }
        let f: Vec<f32> = (0..w * h * 3).map(|i| ((i * 31) % 1000) as f32 / 999.0).collect();
        let img = DeepImage { width: w, height: h, space: OutputSpace::AdobeRgb, samples: DeepSamples::F32(f.clone()) };
        let trc = OutputSpace::AdobeRgb.trc();
        for (i, p) in img.to_rgba8().data.iter().enumerate() {
            for k in 0..3 {
                let exact = trc.encode(f[i * 3 + k]) * 255.0;
                assert!((p[k] as f32 - exact).abs() <= 0.5 + 1e-3, "pixel {i} channel {k}: {} for {exact}", p[k]);
            }
        }
    }

    /// 6 × 4, each sample its own pixel's coordinates: `x * 100 + y` in every channel.
    fn coords() -> DeepImage {
        let samples = (0..4).flat_map(|y| (0..6).flat_map(move |x| [x * 100 + y; 3])).collect::<Vec<u16>>();
        deep_u16(6, 4, samples)
    }

    fn pixels(d: &DeepImage) -> Vec<u16> {
        match &d.samples {
            DeepSamples::U16(v) => v.iter().step_by(3).copied().collect(),
            DeepSamples::F32(v) => v.iter().step_by(3).map(|f| *f as u16).collect(),
        }
    }

    /// A crop inside the image is those pixels; one reaching past an edge is cut to the image; one
    /// that starts outside, or asks for nothing, is empty.
    #[test]
    fn crop_takes_the_window_and_clamps_it_to_the_image() {
        let c = coords().crop(2, 1, 3, 2);
        assert_eq!((c.width, c.height), (3, 2));
        assert_eq!(pixels(&c), vec![201, 301, 401, 202, 302, 402]);
        // past the right and bottom edges
        let c = coords().crop(4, 3, 10, 10);
        assert_eq!((c.width, c.height), (2, 1));
        assert_eq!(pixels(&c), vec![403, 503]);
        // the whole image, and nothing
        assert_eq!(coords().crop(0, 0, 6, 4), coords());
        for (x, y, w, h) in [(6, 0, 3, 3), (0, 4, 3, 3), (1, 1, 0, 3), (1, 1, 3, 0), (99, 99, 1, 1)] {
            let c = coords().crop(x, y, w, h);
            assert_eq!(c.samples, DeepSamples::U16(Vec::new()), "crop {x},{y} {w}x{h}");
            assert_eq!(c.width * c.height, 0);
        }
    }

    /// A hostile crop rectangle (offsets and sizes at the top of `usize`) is clamped, not an
    /// underflow or an overflow, for 16-bit and float images alike.
    #[test]
    fn a_hostile_crop_rectangle_is_clamped_not_a_panic() {
        let f32_image =
            DeepImage { width: 6, height: 4, space: OutputSpace::Srgb, samples: DeepSamples::F32((0..6 * 4 * 3).map(|i| i as f32).collect()) };
        for img in [coords(), f32_image] {
            for (x, y, w, h) in [
                (usize::MAX, usize::MAX, usize::MAX, usize::MAX),
                (usize::MAX, 0, 1, 1),
                (0, usize::MAX, 1, 1),
                (0, 0, usize::MAX, usize::MAX),
                (3, 2, usize::MAX, usize::MAX),
                (usize::MAX - 1, 1, 2, usize::MAX),
            ] {
                let c = img.crop(x, y, w, h);
                assert!(c.width <= 6 && c.height <= 4, "crop {x},{y} {w}x{h} is {}x{}", c.width, c.height);
                let n = match &c.samples {
                    DeepSamples::U16(v) => v.len(),
                    DeepSamples::F32(v) => v.len(),
                };
                assert_eq!(n, c.width * c.height * 3, "samples match the size");
            }
        }
        // a short sample buffer is no worse
        assert_eq!(deep_u16(6, 4, vec![1; 10]).crop(0, 0, 6, 4).width, 6);
    }

    /// Cost of the 8-bit companion of a deep render at 24 MP (budget: an export ≤ 1 s per 24 MP):
    /// `cargo test -p lcc-pipeline --release to_rgba8_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "timing only; run by hand in release"]
    fn to_rgba8_cost() {
        let (w, h) = (6000usize, 4000usize);
        let f: Vec<f32> = (0..w * h * 3).map(|i| ((i % 9973) as f32) / 9972.0).collect();
        let u: Vec<u16> = (0..w * h * 3).map(|i| ((i * 7) % 65536) as u16).collect();
        let median = |img: &DeepImage| {
            let mut t: Vec<f64> = (0..5)
                .map(|_| {
                    let t0 = std::time::Instant::now();
                    std::hint::black_box(img.to_rgba8());
                    t0.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            t.sort_by(f64::total_cmp);
            t[2]
        };
        for (name, img) in [
            ("f32 sRGB", DeepImage { width: w, height: h, space: OutputSpace::Srgb, samples: DeepSamples::F32(f.clone()) }),
            ("f32 gamma", DeepImage { width: w, height: h, space: OutputSpace::ProPhoto, samples: DeepSamples::F32(f.clone()) }),
            ("f32 rec709", DeepImage { width: w, height: h, space: OutputSpace::Rec2020, samples: DeepSamples::F32(f) }),
            ("u16", DeepImage { width: w, height: h, space: OutputSpace::Srgb, samples: DeepSamples::U16(u) }),
        ] {
            eprintln!("to_rgba8 24 MP {name}: {:.0} ms", median(&img));
        }
    }
}
