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
fn raw_with_lens(s: &mut Session, k: f64, preview_only: bool) -> PhotoId {
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: "/nowhere/a.nef".into() }, "a.nef", "NEF", SIZE.0, SIZE.1, "now");
    p.kind = MediaKind::Raw;
    p.embedded_lens = Some(Box::new(lens(k)));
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
