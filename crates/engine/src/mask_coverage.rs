//! What a mask selects, as the render itself works it out. The mask thumbnails and the learning of remembered objects
//! read it from here, so neither prepares pixels of its own for the mask code (linear working pixels, their luminance,
//! the exposure, the source's mattes and the AI selections): a copy of that preparation selected other areas than the
//! render did.

use lcc_catalog::PhotoId;
use lcc_develop::{DevelopSettings, LocalAdjustments, Mask};
use lcc_pipeline::{MaskView, Overlay};
use lcc_raster::Plane;

use crate::Session;
use crate::media::{RenderJob, RenderResult};

/// A render of one mask's coverage ([`Session::mask_coverage_job`]).
pub struct MaskCoverageJob {
    job: RenderJob,
    /// The mask has no components: it selects nothing (and the view of a mask with none shows the photo).
    empty: bool,
}

/// What a [`MaskCoverageJob`] made.
pub struct MaskCoverage {
    /// The mask's strength at each pixel of the whole frame, 0..1.
    pub alpha: Result<Plane, String>,
    /// The render behind it, for [`Session::accept`]: the decoded source is kept for the next one.
    pub render: RenderResult,
}

impl MaskCoverageJob {
    pub fn run(self) -> MaskCoverage {
        let empty = self.empty;
        Self::read(self.job.run(), empty)
    }

    /// [`Self::run`] for something the photo's catalog keeps ([`RenderJob::run_for_edits`]).
    #[cfg(any(feature = "sam", test))]
    pub(crate) fn run_for_edits(self) -> MaskCoverage {
        let empty = self.empty;
        Self::read(self.job.run_for_edits(), empty)
    }

    fn read(render: RenderResult, empty: bool) -> MaskCoverage {
        let alpha = match &render.rendered {
            Ok(r) => {
                let (width, height) = (r.image.width, r.image.height);
                let data = r.image.data.iter().map(|p| if empty { 0.0 } else { f32::from(p[0]) / 255.0 }).collect();
                Ok(Plane { width, height, data })
            }
            Err(e) => Err(e.clone()),
        };
        MaskCoverage { alpha, render }
    }
}

/// `mask` reduced to what it selects: shown, at Amount 100, without its name, id or adjustments. Two masks alike in this
/// have the same coverage (a mask of one component and that component alone, say).
pub fn selection(mask: &Mask) -> Mask {
    Mask {
        id: 1,
        visible: true,
        invert: mask.invert,
        refine: mask.refine,
        feather: mask.feather,
        on_photo: mask.on_photo,
        components: mask.components.clone(),
        adjust: LocalAdjustments { amount: 100.0, ..Default::default() },
        ..Default::default()
    }
}

impl Session {
    /// What `mask` selects on photo `id` developed with `settings`, over the whole frame (uncropped) fitted to
    /// `edge`. The mask counts as shown, at Amount 100 and without its adjustments: what it selects, not what it does.
    pub fn mask_coverage_job(&mut self, id: PhotoId, edge: usize, settings: &DevelopSettings, mask: &Mask) -> Option<MaskCoverageJob> {
        let alone = selection(mask);
        let empty = alone.components.is_empty();
        let mut d = settings.clone();
        d.masks = vec![alone];
        let job = self.preview_job(id, edge, edge, false, &d)?;
        // (white where selected, black elsewhere; a diagnostic view is never kept as the photo's picture)
        let job = job.with_overlay(Overlay::Mask { id: 1, view: MaskView::WhiteOnBlack, color: [255; 3], opacity: 100 });
        Some(MaskCoverageJob { job, empty })
    }
}

#[cfg(test)]
mod tests {
    use lcc_develop::{MaskComponent, MaskOp, MaskShape};
    use lcc_geom::Point;
    use serde_json::json;

    use super::*;

    fn mask(shape: Option<MaskShape>) -> Mask {
        let components = shape.map(|shape| MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape });
        Mask { id: 7, components: components.into_iter().collect(), ..Default::default() }
    }

    fn alpha(s: &mut Session, m: &Mask, for_edits: bool) -> Plane {
        let id = s.active().expect("a photo");
        let d = (*s.develop_of(id).unwrap_or_default()).clone();
        let job = s.mask_coverage_job(id, 96, &d, m).expect("the photo");
        let made = if for_edits { job.run_for_edits() } else { job.run() };
        s.accept(&made.render);
        made.alpha.expect("rendered")
    }

    fn at(a: &Plane, x: f64, y: f64) -> f32 {
        a.data[(y * a.height as f64) as usize * a.width + (x * a.width as f64) as usize]
    }

    /// The coverage is the render's own mask: a gradient ramps over the whole frame, a tone picked with the Luminance
    /// Range picker is selected where it was picked, a hidden mask at Amount 0 still shows what it selects, and a mask
    /// with no components selects nothing (not the photo, which its overlay would show).
    #[test]
    fn coverage_is_what_the_render_selects() {
        let mut s = Session::with_demo();
        let ramp = mask(Some(MaskShape::Linear { start: Point::new(0.25, 0.5), end: Point::new(0.75, 0.5) }));
        for for_edits in [false, true] {
            let a = alpha(&mut s, &ramp, for_edits);
            assert_eq!(a.width.max(a.height), 96);
            assert!(at(&a, 0.1, 0.5) > 0.98 && at(&a, 0.9, 0.5) < 0.02, "{for_edits}: {} {}", at(&a, 0.1, 0.5), at(&a, 0.9, 0.5));
            assert!((at(&a, 0.5, 0.5) - 0.5).abs() < 0.05, "{}", at(&a, 0.5, 0.5));
        }
        let mut hidden = ramp.clone();
        (hidden.visible, hidden.adjust.amount) = (false, 0.0);
        assert!(at(&alpha(&mut s, &hidden, false), 0.1, 0.5) > 0.98);
        assert!(alpha(&mut s, &mask(None), false).data.iter().all(|v| *v == 0.0));

        s.execute("mask.add", &json!({"kind": "luminanceRange", "lo": 0.0, "hi": 0.0})).expect("added");
        s.execute("mask.sampleLuminance", &json!({"x": 0.5, "y": 0.5})).expect("picked");
        let id = s.active().expect("a photo");
        let picked = s.develop_of(id).expect("settings").masks[0].clone();
        let a = alpha(&mut s, &picked, true);
        assert!(at(&a, 0.5, 0.5) > 0.9, "the picked tone is selected where it was picked: {}", at(&a, 0.5, 0.5));
    }
}
