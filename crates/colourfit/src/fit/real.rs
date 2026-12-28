//! Real-pipeline decode (`files::load_bytes_with` + `lcc_pipeline::render` at baseline settings) for before/closed-loop/after validation.
use super::pipe;
use crate::{Error, Result};
use lcc_pipeline::{OutputDepth, OutputSpace, RenderRequest};
use rayon::prelude::*;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

/// Long edge of the renders (memory stays small: one decode per worker).
pub const EDGE: usize = 512;
/// The registry id the candidate renders under.
pub const CANDIDATE: &str = "dcp:colourfit-candidate";
/// Renders in flight at once (each holds a full raw decode while it runs).
const PARALLEL: usize = 4;

/// One render as display XYZ D50 (white Y = 1).
pub struct Rendered {
    pub(crate) w: usize,
    pub(crate) h: usize,
    pub(crate) data: Vec<[f64; 3]>,
}

impl Rendered {
    /// Mean of 3×3 pixels around normalised `pos` (`None` if out of bounds).
    pub fn at(&self, pos: [f32; 2]) -> Option<[f64; 3]> {
        if !pos.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)) || self.w == 0 || self.h == 0 {
            return None;
        }
        let cx = ((pos[0] * self.w as f32) as usize).min(self.w - 1);
        let cy = ((pos[1] * self.h as f32) as usize).min(self.h - 1);
        let mut acc = [0.0; 3];
        let mut n = 0.0;
        for y in cy.saturating_sub(1)..=(cy + 1).min(self.h - 1) {
            for x in cx.saturating_sub(1)..=(cx + 1).min(self.w - 1) {
                let p = self.data.get(y * self.w + x)?;
                for c in 0..3 {
                    acc[c] += p[c];
                }
                n += 1.0;
            }
        }
        let v = acc.map(|a| a / n);
        v.iter().all(|x| x.is_finite()).then_some(v)
    }
}

/// Whether the app applies the raw at `path`'s own lens corrections (`lens`, read from its data) when nobody has
/// asked: what decides whether a develop to be sampled, and a render to be read back, include them.
pub(crate) fn lens_on_by_default(path: &Path, lens: Option<&lcc_develop::EmbeddedLens>) -> bool {
    let format = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
    lcc_catalog::model::lens_correction_built_in(format, lens)
}

/// Whether the app applies a decoded raw's (`bytes`, read from `path`) own lens corrections by default.
pub(crate) fn lens_applied_by_default(path: &Path, bytes: &[u8], raw: &lcc_raw::RawImage) -> bool {
    let mut lens = lcc_engine::files::embedded_lens(&raw.info());
    if let Some(l) = &mut lens {
        // (a camera's correction does not start on for a frame that may not be its whole image area)
        l.on_by_default &= !lcc_raw::read_sensor_window(bytes, [raw.active_area.width, raw.active_area.height]).may_be_a_smaller_area();
    }
    lens_on_by_default(path, lens.as_ref())
}

/// The raw in `bytes` (read from `path`) as the app decodes a photo nobody has edited, with camera choice `camera`,
/// and whether its lens corrections are on for such a photo.
pub(crate) fn load(path: &Path, bytes: &[u8], edge: usize, camera: &str) -> Result<(lcc_raster::Rgb32f, lcc_pipeline::SourceInfo, bool)> {
    let options = lcc_engine::media::LoadOptions { camera: camera.to_string(), ..lcc_engine::media::LoadOptions::fresh_raw() };
    let (img, info) = lcc_engine::files::load_bytes_with(bytes, edge, options).map_err(Error)?;
    let lens = info.lens_from_file && lens_on_by_default(path, info.lens.as_ref());
    Ok((img, info, lens))
}

/// Render the raw at `path` with camera choice `camera` (`lc`, or [`CANDIDATE`] while it is installed).
pub fn render(path: &Path, camera: &str) -> Result<Rendered> {
    let bytes = crate::dataset::read_file(path).map_err(Error)?;
    let (img, info, lens) = load(path, &bytes, EDGE, camera)?;
    drop(bytes);
    let mut settings = pipe::settings();
    settings.optics.lens_profile = lens;
    let req = RenderRequest { depth: OutputDepth::F32Linear, space: OutputSpace::ProPhoto, ..RenderRequest::fit(EDGE, EDGE) };
    let (w, h, data) = pipe::render_to_xyz(&img, &info, &settings, &req)?;
    Ok(Rendered { w, h, data })
}

/// Run `f` with `dcp` installed as `CANDIDATE`, and take it out again however `f` ends. One candidate at a time;
/// profiles others import meanwhile stay.
pub fn with_candidate<T>(dcp: lcc_raw::dcp::Dcp, f: impl FnOnce() -> T) -> T {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    struct Remove;
    impl Drop for Remove {
        fn drop(&mut self) {
            install(None);
        }
    }
    let _remove = Remove;
    install(Some(dcp));
    f()
}

/// The imported profiles with the candidate replaced by `dcp`.
fn install(dcp: Option<lcc_raw::dcp::Dcp>) {
    let mut list: Vec<(String, lcc_raw::dcp::Dcp)> =
        lcc_raw::dcp::library().iter().filter(|(id, _)| id != CANDIDATE).map(|(id, d)| (id.clone(), (**d).clone())).collect();
    list.extend(dcp.map(|d| (CANDIDATE.to_string(), d)));
    lcc_raw::dcp::install_library(list);
}

/// Each listed raw rendered with `camera` and read at the given positions: `out[i][k]` is `paths[i]`'s colour at
/// `positions[i][k]`. Errors name the first raw that could not be rendered.
pub fn read_back(jobs: &[(&Path, Vec<[f32; 2]>)], camera: &str) -> Result<Vec<Vec<Option<[f64; 3]>>>> {
    let mut out = Vec::with_capacity(jobs.len());
    for chunk in jobs.chunks(PARALLEL) {
        let got: Vec<Result<Vec<Option<[f64; 3]>>>> = chunk
            .par_iter()
            .map(|(path, positions)| {
                let r = render(path, camera).map_err(|e| Error(format!("{}: {e}", crate::dataset::file_name(path))))?;
                Ok(positions.iter().map(|p| r.at(*p)).collect())
            })
            .collect();
        for g in got {
            out.push(g?);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_candidate_is_gone_afterwards_even_after_a_panic_and_others_are_kept() {
        let dcp = |name: &str| lcc_raw::dcp::Dcp { model: "X".into(), name: name.into(), copyright: String::new(), color: Default::default() };
        let ids = || lcc_raw::dcp::library().iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
        let out = std::panic::catch_unwind(|| with_candidate(dcp("boom"), || panic!("a render panicked")));
        assert!(out.is_err());
        assert!(!ids().contains(&CANDIDATE.to_string()), "{:?}", ids());
        // a profile imported while the candidate renders stays
        with_candidate(dcp("c"), || {
            let mut list: Vec<_> = lcc_raw::dcp::library().iter().map(|(id, d)| (id.clone(), (**d).clone())).collect();
            list.push(("dcp:imported".into(), dcp("imported")));
            lcc_raw::dcp::install_library(list);
        });
        assert!(ids().contains(&"dcp:imported".to_string()) && !ids().contains(&CANDIDATE.to_string()), "{:?}", ids());
        let kept: Vec<_> = lcc_raw::dcp::library().iter().filter(|(id, _)| id != "dcp:imported").map(|(id, d)| (id.clone(), (**d).clone())).collect();
        lcc_raw::dcp::install_library(kept);
    }

    #[test]
    fn reading_back_is_bounded_and_missing_raws_are_errors() {
        let r = Rendered { w: 4, h: 3, data: vec![[0.5, 0.4, 0.3]; 12] };
        assert_eq!(r.at([0.0, 0.0]), Some([0.5, 0.4, 0.3]));
        assert!(r.at([1.0, 1.0]).is_some());
        for bad in [[-0.1, 0.5], [0.5, 1.5], [f32::NAN, 0.5], [f32::INFINITY, 0.0]] {
            assert!(r.at(bad).is_none());
        }
        let empty = Rendered { w: 0, h: 0, data: Vec::new() };
        assert!(empty.at([0.5, 0.5]).is_none());
        assert!(read_back(&[(Path::new("/nonexistent/colourfit.raw"), vec![[0.5, 0.5]])], "lc").is_err());
    }
}
