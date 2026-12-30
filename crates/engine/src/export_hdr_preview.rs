//! What a preview on an HDR screen shows of an HDR file: for a gain map file the SDR picture and the export's own
//! gain map, weighed for the screen as a viewer weighs it; for a file that holds only HDR, its float picture.
//! HDR is worked out for the part on screen alone. JPEG compression is not simulated.
//!
//! Sources: ISO 21496-1 (the weight of a gain map for a screen's headroom); own design.

use lcc_codecs::gainmap::{self, GainImage, GainMapMeta};
use lcc_pipeline::{DeepSamples, OutputSpace};
use lcc_raster::{Rgb32f, Rgba8};

use crate::export::{ExportOptions, ExportPreview};

/// The HDR side of a preview's picture, kept in the file's colour space.
pub enum HdrLayer {
    /// The gain map that goes with the SDR picture.
    Gain { map: GainImage, meta: GainMapMeta },
    /// The picture of a file that holds only HDR: linear light, SDR white = 1, as half floats.
    Float { width: usize, height: usize, samples: Vec<[half::f16; 3]> },
}

impl HdrLayer {
    /// The SDR picture of `preview` (rendered under `o`, in `o`'s output space) and, for an HDR file whose HDR
    /// rendition was kept, its HDR side.
    pub fn split(preview: ExportPreview, o: &ExportOptions, check: &dyn Fn() -> Result<(), String>) -> Result<(Rgba8, Option<HdrLayer>), String> {
        let ExportPreview { sdr, hdr, .. } = preview;
        let Some(hdr) = hdr else { return Ok((sdr, None)) };
        if o.gain_map() {
            let (map, meta) = crate::export::gain_map_of(&sdr, &hdr, o, o.format == crate::export::ExportFormat::Jpeg, check)?;
            return Ok((sdr, Some(HdrLayer::Gain { map, meta })));
        }
        check()?;
        let DeepSamples::F32(v) = &hdr.samples else { return Ok((sdr, None)) };
        let samples = v.as_chunks::<3>().0.iter().map(|p| p.map(half::f16::from_f32)).collect();
        Ok((sdr, Some(HdrLayer::Float { width: hdr.width, height: hdr.height, samples })))
    }

    /// Part `region` (`[x, y, w, h]` as fractions of the picture) at `part`'s size, for a screen with `headroom`: linear
    /// floats, 3 per pixel, in the screen's colours ([`to_screen`]). `part` is that region of the SDR picture, still in
    /// the file's colour space `space`.
    pub fn screen_part(&self, part: &Rgba8, region: [f32; 4], space: OutputSpace, headroom: f32) -> Result<Vec<f32>, String> {
        let (w, h) = (part.width, part.height);
        let mut out = match self {
            HdrLayer::Gain { map, meta } => {
                let trc = space.trc();
                let lut: [f32; 256] = std::array::from_fn(|v| trc.decode(v as f32 / 255.0));
                let at = |v: u8| lut.get(usize::from(v)).copied().unwrap_or(0.0);
                let mut lin: Vec<[f32; 3]> = part.data.iter().map(|p| [at(p[0]), at(p[1]), at(p[2])]).collect();
                gainmap::apply_part(&mut lin, w, h, region, map, meta, meta.weight(headroom)).map_err(|e| e.to_string())?;
                lin
            }
            HdrLayer::Float { width, height, samples } => {
                let cut = |from: f32, len: f32, of: usize| {
                    let a = ((from * of as f32).round().max(0.0) as usize).min(of.saturating_sub(1));
                    let b = (((from + len) * of as f32).round().max(0.0) as usize).clamp(a + 1, of.max(a + 1));
                    (a, b)
                };
                let ((x0, x1), (y0, y1)) = (cut(region[0], region[2], *width), cut(region[1], region[3], *height));
                let mut data = Vec::with_capacity((x1 - x0).saturating_mul(y1 - y0));
                for y in y0..y1 {
                    let row = samples.get(y * width + x0..y * width + x1).ok_or("HDR picture has fewer pixels than its size")?;
                    data.extend(row.iter().map(|p| p.map(half::f16::to_f32)));
                }
                let cut = Rgb32f { width: x1 - x0, height: y1 - y0, data };
                if (cut.width, cut.height) == (w, h) {
                    cut.data
                } else {
                    lcc_raster::resample::resize(&cut, w, h, lcc_raster::resample::Filter::Bilinear).data
                }
            }
        };
        to_screen(space, &mut out);
        Ok(out.into_flattened())
    }
}

/// The one place where HDR colours of a file's space become what the window's HDR texture takes: linear sRGB, SDR
/// white = 1, colours outside sRGB cut off. A window that takes more colours changes it here.
fn to_screen(space: OutputSpace, px: &mut [[f32; 3]]) {
    let m = lcc_color::RgbSpace::to_space(&space.rgb_space(), &lcc_color::SRGB).to_f32();
    lcc_raster::par_rows(px, 1024, |_, row| {
        for p in row {
            let c = *p;
            *p = m.map(|r| {
                let v = r[0] * c[0] + r[1] * c[1] + r[2] * c[2];
                if v.is_finite() { v.max(0.0) } else { 0.0 }
            });
        }
    });
}
