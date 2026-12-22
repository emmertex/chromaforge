//! The lens a photo's render applies, as every frame drawn without rendering sees it: a raw shown from its embedded
//! preview is a rendered JPEG, and its render has no lens warp.

use std::sync::Arc;

use lcc_catalog::{MediaKind, Photo, PhotoId, Source};
use lcc_develop::{EmbeddedLens, EmbeddedWarp};
use lcc_geom::Point;

use crate::Session;
use crate::export::{ExportOptions, output_size};

const SIZE: (u32, u32) = (3000, 2000);

/// A strong distortion correction, the sign `k`.
fn lens(k: f64) -> EmbeddedLens {
    EmbeddedLens {
        warp: Some(EmbeddedWarp { planes: [[1.0, k, 0.0, 0.0, 0.0, 0.0]; 3], center: Point::new(0.5, 0.5), radius: 0.6 }),
        ..Default::default()
    }
}

/// A raw whose lens profile is on and whose crop is fitted inside the corrected picture, `preview_only` or developed.
pub(crate) fn raw_with_lens(s: &mut Session, k: f64, preview_only: bool) -> PhotoId {
    raw_holding(s, Some(k), preview_only)
}

/// [`raw_with_lens`] of a file whose embedded lens is `k` (`None`: the file has none).
fn raw_holding(s: &mut Session, k: Option<f64>, preview_only: bool) -> PhotoId {
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: "/nowhere/a.nef".into() }, "a.nef", "NEF", SIZE.0, SIZE.1, "now");
    p.kind = MediaKind::Raw;
    p.embedded_lens = k.map(|k| Box::new(lens(k)));
    p.preview_only = preview_only.then(|| "embedded preview".to_string());
    let mut d = (*p.develop).clone();
    d.optics.lens_profile = true;
    d.geometry.constrain_crop = true;
    p.develop = Arc::new(d);
    s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

/// The size queries and the frame masks, dust and blemishes convert positions through draw the lens the render has: the
/// file's, for a raw developed from its sensor data; none for one shown from its embedded preview (its render has no
/// lens warp, so an export sized for a lens-shrunk crop, or a mask attached through a warp, would not match it).
#[test]
fn a_raw_shown_from_its_preview_has_no_lens_in_its_frames_as_in_its_render() {
    let full = (f64::from(SIZE.0), f64::from(SIZE.1));
    let mut shrunk = 0;
    for k in [-0.08, 0.08] {
        let mut s = Session::new();
        let developed = raw_with_lens(&mut s, k, false);
        let preview = raw_with_lens(&mut s, k, true);
        let size_of = |s: &Session, id| {
            let p = s.catalog.photo(id).unwrap();
            let native = output_size(p, &ExportOptions::default());
            (native, crate::media::source_info(p).lens.is_some())
        };
        let (dev_size, dev_has_lens) = size_of(&s, developed);
        let (prev_size, prev_has_lens) = size_of(&s, preview);
        assert!(dev_has_lens && !prev_has_lens, "k {k}: the render's source carries the lens only for the developed raw");
        // the preview-only raw's export is its whole picture: its render has no lens to shrink the crop
        assert_eq!(prev_size, (SIZE.0 as usize, SIZE.1 as usize), "k {k}: the size of the picture its render draws");
        // the mask frame has no warp to attach through either: the corrected picture is the photo
        let dev_frame = s.mask_frame(developed, &s.develop_of(developed).unwrap()).unwrap();
        let prev_frame = s.mask_frame(preview, &s.develop_of(preview).unwrap()).unwrap();
        assert!(prev_frame.warp.is_none(), "k {k}: no lens warp in the frame of a render that has none");
        assert_eq!(prev_frame.native_size(), full);
        if dev_size.0 < prev_size.0 {
            // (one sign of the correction pulls the crop in; both agree on what the render draws)
            shrunk += 1;
            assert!(dev_frame.warp.is_some(), "k {k}");
        }
    }
    assert!(shrunk >= 1, "one sign of the correction shrinks the developed raw's crop");
}

/// Every other frame drawn without rendering reads the lens through the one rule too: a placement of a raw shown
/// from its embedded preview (its render has no lens warp) is the placement of the same photo with no lens, while
/// a developed raw with the lens is placed through the warp.
#[test]
fn a_placement_of_a_preview_only_raw_has_no_lens_warp() {
    let mut differs = 0;
    for k in [-0.08, 0.08] {
        let mut s = Session::new();
        let developed = raw_with_lens(&mut s, k, false);
        let preview = raw_with_lens(&mut s, k, true);
        let place = |p: &Photo| crate::placement::Placement::of(p, &p.develop, true);
        let (dev, prev) = (s.catalog.photo(developed).unwrap(), s.catalog.photo(preview).unwrap());
        let mut lensless = (**prev).clone();
        lensless.embedded_lens = None;
        assert_eq!(place(prev), place(&lensless), "k {k}: a render with no lens warp is placed as one with no lens");
        if place(dev) != place(&lensless) {
            differs += 1;
        }
    }
    assert!(differs >= 1, "the developed raw's placement reads its lens (one sign of the correction pulls the crop in)");
}

/// The frame the commands that convert positions between the render and the photo draw it through (cable detection, the
/// removal selection's reads, a generative fill's mask spot: all [`crate::media::render_frame`]) has the render's lens: the
/// file's for a raw developed from its sensor data, none for one shown from its embedded preview. The commands call this
/// one function, so this is the rule for each of them; the ones whose frame reaches the result without rendering
/// (the generative-fill plan, the edge fill) are tested through the command next.
#[test]
fn the_frame_the_commands_draw_the_render_through_has_the_renders_lens() {
    let mut differs = 0;
    for k in [-0.08, 0.08] {
        let mut s = Session::new();
        let (developed, preview, bare) = (raw_with_lens(&mut s, k, false), raw_with_lens(&mut s, k, true), raw_holding(&mut s, None, true));
        let frame = |id| crate::media::render_frame(s.catalog.photo(id).unwrap());
        assert_eq!(frame(preview), frame(bare), "k {k}: a render with no lens warp is framed as one with no lens");
        assert!(frame(preview).warp.is_none(), "k {k}");
        if frame(developed) != frame(bare) {
            differs += 1;
            assert!(frame(developed).warp.is_some(), "k {k}");
        }
    }
    assert!(differs >= 1, "the developed raw's frame reads its lens");
}

/// What a generative fill would send for a spot of a raw shown from its embedded preview is what it would send for the
/// same photo with no lens (its render has no lens warp to place the spot through); for a developed raw it is placed
/// through the warp.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_generative_fill_plan_of_a_preview_only_raw_has_no_lens_warp() {
    use lcc_develop::{Spot, SpotMode};
    let spot = Spot {
        mode: SpotMode::Fill,
        points: vec![Point::new(0.7, 0.35), Point::new(0.72, 0.36)],
        size: 0.01,
        feather: 30.0,
        opacity: 100.0,
        source_offset: None,
        auto: None,
        generated: None,
        selection: None,
    };
    for k in [-0.08, 0.08] {
        let mut s = Session::new();
        let (developed, preview, bare) = (raw_with_lens(&mut s, k, false), raw_with_lens(&mut s, k, true), raw_holding(&mut s, None, true));
        let plan = |s: &mut Session, id| {
            let mut d = (*s.develop_of(id).unwrap()).clone();
            d.spots = vec![spot.clone()];
            s.set_develop(id, d, "test").unwrap();
            crate::cmd::genfill::plan_json(s, id, 0, lcc_genfill::cloud::DEFAULT, 1, false).expect("the spot is on the photo").0
        };
        let (preview_plan, bare_plan) = (plan(&mut s, preview), plan(&mut s, bare));
        assert_eq!(preview_plan, bare_plan, "k {k}: a render with no lens warp is planned as one with no lens");
        assert_ne!(plan(&mut s, developed), bare_plan, "k {k}: a developed raw's spot is placed through its lens warp");
    }
}

/// Where an edge fill is wanted is asked of the render's frame: a crop extended past a raw developed with a lens that bends
/// its edges in has an area to fill, and the same crop of a raw shown from its embedded preview (a render with no lens
/// warp, whose crop reaches nothing past the picture) has none.
#[test]
fn an_edge_fill_of_a_preview_only_raw_has_no_lens_warp_to_fill_for() {
    let mut fillable = 0;
    for k in [-0.08, 0.08] {
        let mut s = Session::new();
        let (developed, preview) = (raw_with_lens(&mut s, k, false), raw_with_lens(&mut s, k, true));
        for id in [developed, preview] {
            let mut d = (*s.develop_of(id).unwrap()).clone();
            d.crop.extend = true;
            d.geometry.constrain_crop = false;
            s.set_develop(id, d, "test").unwrap();
        }
        let area = |s: &Session, id| {
            let p = s.catalog.photo(id).unwrap();
            crate::expand::fill_area(&p.develop, crate::media::render_lens(p), p.width as usize, p.height as usize)
        };
        assert_eq!(area(&s, preview), None, "k {k}: a render with no lens warp has nothing past its picture");
        let refused = s.edge_fill_start(preview, lcc_develop::EdgeFillKind::ContentAware, None);
        assert_eq!(refused.unwrap_err(), crate::expand::NOTHING_TO_FILL, "k {k}: the command asks the same frame");
        fillable += usize::from(area(&s, developed).is_some());
    }
    assert!(fillable >= 1, "one sign of the correction bends the developed raw's edges in: its crop has an area to fill");
}
