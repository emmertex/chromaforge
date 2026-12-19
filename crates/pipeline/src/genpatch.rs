//! Generative fill patches in the render (`docs/generative-fill.md`).
//!
//! A [`SpotMode::Generate`](lcc_develop::SpotMode::Generate) spot that has been generated
//! shows a [`PatchLayer`]: pixels of the photo's own (EXIF-oriented, as-shot, scene-linear) source,
//! placed in normalized source coordinates. It is composited first thing in the scene-linear
//! stage, right after the one geometric resample and before the raw's local tone map, white
//! balance, defringe, the other spots, red eye, noise reduction, exposure and everything after
//! them: those all apply to the patch as they apply to the photo. Sampling it through the frame's
//! own mapping (orientation, lens corrections, perspective, crop, the window of a zoomed view) is
//! the same as having pasted it into the source before that resample, so crops, rotations and
//! lens corrections done later carry it along.
//!
//! Each render then adds the sensor noise the patch lacks, measured around it in the image being
//! rendered ([`lcc_genfill::noise`]), so noise reduction treats it like the rest.

use std::sync::Arc;

use lcc_genfill::PatchLayer;
use lcc_genfill::patch::{SourcePos, composite};
use lcc_geom::Point;
use lcc_raster::Rgb32f;

use crate::geometry::{Frame, MappedRect};

/// Where a render finds the patch files of a photo (the engine reads them from the library).
pub trait PatchSource: Send + Sync {
    /// Variation `variant` of generation `id`; `None` when its file is missing or unreadable.
    fn patch(&self, id: &str, variant: u32) -> Option<Arc<PatchLayer>>;
    /// Variation `variant` of the fill `id` of a crop's area past the photo ([`edge_fill`]); the library keeps these
    /// apart from the spots' generations. By default where [`Self::patch`] finds them.
    fn edge_patch(&self, id: &str, variant: u32) -> Option<Arc<PatchLayer>> {
        self.patch(id, variant)
    }
}

/// A photo's patches, for [`crate::SourceInfo::generated`].
#[derive(Clone)]
pub struct GenStore(pub Arc<dyn PatchSource>);

impl std::fmt::Debug for GenStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GenStore")
    }
}

impl PartialEq for GenStore {
    fn eq(&self, o: &Self) -> bool {
        std::ptr::addr_eq(Arc::as_ptr(&self.0), Arc::as_ptr(&o.0))
    }
}

/// The patch each spot shows (`None` for spots that show none: not generative, not generated yet,
/// moved since, or whose file is missing).
pub fn shown(spots: &[lcc_develop::Spot], store: Option<&GenStore>) -> Vec<Option<Arc<PatchLayer>>> {
    spots.iter().map(|sp| sp.shown_gen().and_then(|g| store?.0.patch(&g.id, g.variant))).collect()
}

/// A point of the transformed image (normalized, as spots are) in source pixels (EXIF-oriented): through the frame's
/// lens and perspective warp, then back through its orientation ([`Frame::transformed_to_source`]).
pub fn transformed_to_source(frame: &Frame, p: Point) -> Point {
    let s = frame.transformed_to_source(p);
    Point::new(s.x * frame.src_w as f64, s.y * frame.src_h as f64)
}

/// The fill of the crop's area past the photo that a render of `s` shows ([`lcc_develop::DevelopSettings::edge_fill`],
/// issue #861): `None` when there is none, the crop no longer extends, or its file is missing.
pub fn edge_fill(s: &lcc_develop::DevelopSettings, store: Option<&GenStore>) -> Option<Arc<PatchLayer>> {
    let e = s.shown_edge_fill()?;
    store?.0.edge_patch(&e.fill.id, e.fill.variant)
}

/// Output pixel `(x, y)` of a `w × h` render of `frame` in the source (normalized), or `None` on
/// blank canvas (unless `past_edge`: a fill of that canvas is placed there too).
fn mapper(frame: &Frame, w: usize, h: usize, past_edge: bool) -> impl Fn(usize, usize) -> Option<SourcePos> + '_ {
    let o2t = frame.out_to_oriented(w, h);
    move |x, y| {
        let (g, gain) = frame.out_pixel_to_photo(&o2t, x, y, past_edge)?;
        let s = frame.photo_to_source(Point::new(g.x / frame.ow, g.y / frame.oh));
        (s.x.is_finite() && s.y.is_finite()).then_some(SourcePos { nx: s.x, ny: s.y, gain })
    }
}

/// A rectangle of the EXIF-oriented source (normalized `[x0, y0, x1, y1]`) as it shows in a `w × h` render of `frame`: the
/// rectangle goes through the user orientation (which keeps it a rectangle) and then through [`Frame::photo_rect_in_output`],
/// the one definition of the box a photo rectangle covers (its sides are walked: a lens or a perspective correction bends
/// them). `None` when the rectangle is not a number or no point of its outline can be placed.
fn source_rect_in_output(frame: &Frame, r: [f64; 4], w: usize, h: usize) -> Option<MappedRect> {
    let (a, b) = (frame.source_to_photo(Point::new(r[0], r[1])), frame.source_to_photo(Point::new(r[2], r[3])));
    if ![a.x, a.y, b.x, b.y].iter().all(|v| v.is_finite()) {
        return None;
    }
    frame.photo_rect_in_output([a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y)], w, h)
}

/// The boxes of the `w × h` output of `frame` (output pixels) that the generated patches `s` shows occupy, with the
/// fill of a crop's area past the photo: what a render must hold whole when it holds any of a patch, because the grain a
/// patch is given is fitted from the photo's own pixels over the patch's whole rectangle ([`apply`]: the pixels of the
/// rectangle the patch leaves unchanged, and their neighbours). A window that held only some of them fitted other noise (none,
/// when it lay inside the filled area), where the whole render and the export fit the same. The rectangle's edges are
/// walked (a lens bends them: [`source_rect_in_output`]); a point the warp cannot place makes the whole output the box.
pub fn patch_boxes(s: &lcc_develop::DevelopSettings, store: Option<&GenStore>, frame: &Frame, w: usize, h: usize) -> Vec<lcc_geom::Rect> {
    let mut layers: Vec<Arc<PatchLayer>> = shown(&s.spots, store).into_iter().flatten().collect();
    layers.extend(edge_fill(s, store));
    let all = lcc_geom::Rect::new(0.0, 0.0, w as f64, h as f64);
    layers
        .iter()
        .map(|layer| match source_rect_in_output(frame, layer.info.rect, w, h) {
            // (a pixel and the 3 x 3 neighbourhood the fit reads, and a pixel of slack for the rounding of the edges)
            Some(MappedRect { bounds: [x0, y0, x1, y1], complete: true }) => lcc_geom::Rect::new(x0, y0, x1, y1).inflate(2.0, 2.0),
            _ => all,
        })
        .collect()
}

/// Size of the coarse grid that finds the output pixels near a patch.
const BLOCK: usize = 8;

/// Composite `layer` into `img` (a `w × h` render of `frame`), then give it matching noise.
/// `seed` makes the noise of one generation its own.
pub fn apply_layer(img: &mut Rgb32f, layer: &PatchLayer, frame: &Frame, seed: u64) {
    apply(img, layer, frame, seed, false);
}

/// [`apply_layer`] for the fill of a crop's area past the photo ([`edge_fill`]): placed on the blank canvas too.
pub fn apply_edge_fill(img: &mut Rgb32f, layer: &PatchLayer, frame: &Frame, seed: u64) {
    apply(img, layer, frame, seed, true);
}

fn apply(img: &mut Rgb32f, layer: &PatchLayer, frame: &Frame, seed: u64, past_edge: bool) {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 {
        return;
    }
    let map = mapper(frame, w, h, past_edge);
    // source px per output px (the crop and window scale; the warp changes it only locally)
    let o2t = frame.out_to_oriented(w, h);
    let m = o2t.0;
    let k_out = (m[0] * m[3] - m[1] * m[2]).abs().sqrt();
    let [x0, y0, x1, y1] = layer.info.rect;
    let (sw, sh) = (frame.src_w.max(1) as f64, frame.src_h.max(1) as f64);
    let footprint = k_out * layer.rgb.width as f64 / ((x1 - x0) * sw).max(1e-9);
    // blocks whose corners come near the rectangle (padded by two blocks' worth of source)
    let pad = 2.0 * BLOCK as f64 * k_out / sw.min(sh);
    let near = |p: Option<SourcePos>| p.is_some_and(|p| p.nx >= x0 - pad && p.nx <= x1 + pad && p.ny >= y0 - pad && p.ny <= y1 + pad);
    let (bw, bh) = (w.div_ceil(BLOCK), h.div_ceil(BLOCK));
    let mut cands: Vec<usize> = Vec::new();
    for by in 0..bh {
        for bx in 0..bw {
            let (xa, ya) = (bx * BLOCK, by * BLOCK);
            let (xb, yb) = ((xa + BLOCK).min(w) - 1, (ya + BLOCK).min(h) - 1);
            if [(xa, ya), (xb, ya), (xa, yb), (xb, yb), ((xa + xb) / 2, (ya + yb) / 2)].into_iter().any(|(x, y)| near(map(x, y))) {
                for y in ya..=yb {
                    cands.extend((xa..=xb).map(|x| y * w + x));
                }
            }
        }
    }
    if cands.is_empty() {
        return;
    }
    let done = composite(img, layer, cands.iter().filter_map(|&i| map(i % w, i / w).map(|p| (i, p))), footprint);
    if done.changed.is_empty() {
        return;
    }
    // the noise the photo has around the patch, and what the patch already has of its own
    let Some(photo) = lcc_genfill::noise::estimate(img, &done.ring) else { return };
    let inner: Vec<usize> = done.changed.iter().filter(|(_, a)| *a >= 0.99).map(|(i, _)| *i).collect();
    let own = lcc_genfill::noise::estimate(img, &inner);
    // noise positions follow the whole output, so a windowed render matches the full one
    let (vx, vy) = frame.view.map_or((0, 0), |v| (v.x.max(0.0) as u64, v.y.max(0.0) as u64));
    lcc_genfill::noise::add(img, &done.changed, &photo, own.as_ref(), seed, |i| ((i / w) as u64 + vy) << 32 | ((i % w) as u64 + vx));
}

/// Seed of a generation's noise.
pub fn seed_of(id: &str, variant: u32) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ u64::from(variant);
    for b in id.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Boxes normalized to the EXIF-oriented source (faces) as boxes in output pixels of a `w × h`
/// render of `frame`, a little larger: each box, grown by a tenth of its size on every side, goes where the frame puts that
/// place of the source ([`source_rect_in_output`]), through the user orientation, the lens and perspective warp (a strong
/// Upright or Transform moves a face further than the margin, so the warp is not left out), the crop and the flips. A
/// face the warp cannot place completely keeps the box of the part it can place (the fill still keeps off what shows of
/// it); a face none of which it can place shows nowhere in the render and has no box.
pub fn avoid_boxes(boxes: &[[f64; 4]], frame: &Frame, w: usize, h: usize) -> Vec<[f32; 4]> {
    boxes
        .iter()
        .filter_map(|b| {
            let (mx, my) = ((b[2] - b[0]) * 0.1, (b[3] - b[1]) * 0.1);
            let [x0, y0, x1, y1] = source_rect_in_output(frame, [b[0] - mx, b[1] - my, b[2] + mx, b[3] + my], w, h)?.bounds;
            [x0, y0, x1, y1].iter().all(|v| v.is_finite()).then_some([x0 as f32, y0 as f32, x1 as f32, y1 as f32])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_develop::{DevelopSettings, GenFill, Spot, SpotMode};
    use lcc_genfill::PatchInfo;
    use lcc_raster::Plane;

    struct One(Arc<PatchLayer>);
    impl PatchSource for One {
        fn patch(&self, id: &str, _: u32) -> Option<Arc<PatchLayer>> {
            (id == "00000000000000aa").then(|| self.0.clone())
        }
    }

    /// A 400×300 source with a red "object" at 50 %, its patch (the grey that should be there).
    fn scene() -> (Rgb32f, GenStore, Spot) {
        scene_at(200.0, 150.0)
    }

    /// [`scene`] with the object at source pixel (`cx`, `cy`).
    fn scene_at(cx: f32, cy: f32) -> (Rgb32f, GenStore, Spot) {
        scene_sized(cx, cy, 25.0 / 400.0)
    }

    /// [`scene_at`] with the spot `size` (of the long edge) as given: the patch's own rectangle is the same, 80 px square.
    fn scene_sized(cx: f32, cy: f32, size: f64) -> (Rgb32f, GenStore, Spot) {
        let src =
            Rgb32f::from_fn(400, 300, |x, y| if (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy) < 20.0 { [0.8, 0.05, 0.05] } else { [0.18; 3] });
        let rgb = Rgb32f::from_fn(80, 80, |_, _| [0.18; 3]);
        let alpha = Plane::from_fn(80, 80, |x, y| if (x as f32 - 40.0).hypot(y as f32 - 40.0) < 30.0 { 1.0 } else { 0.0 });
        let (cx, cy) = (f64::from(cx), f64::from(cy));
        let info = PatchInfo {
            rect: [(cx - 40.0) / 400.0, (cy - 40.0) / 300.0, (cx + 40.0) / 400.0, (cy + 40.0) / 300.0],
            source_w: 400,
            source_h: 300,
            ..Default::default()
        };
        let layer = Arc::new(PatchLayer::new(info, rgb, alpha).unwrap());
        let mut spot = Spot { mode: SpotMode::Generate, points: vec![Point::new(cx / 400.0, cy / 300.0)], size, ..Default::default() };
        spot.generated = Some(GenFill { id: "00000000000000aa".into(), variants: 1, stroke: spot.stroke_key(), scale: 1.0, ..Default::default() });
        (src, GenStore(Arc::new(One(layer))), spot)
    }

    fn render(src: &Rgb32f, s: &DevelopSettings, store: Option<&GenStore>, w: usize) -> lcc_raster::Rgba8 {
        let info = crate::SourceInfo { generated: store.cloned(), ..Default::default() };
        let req = crate::RenderRequest::fit(w, w);
        crate::render(src, &info, s, &req).image
    }

    #[test]
    fn the_patch_replaces_the_object_at_every_size_and_rotation() {
        let (src, store, spot) = scene();
        for orientation in [lcc_geom::Orientation::Normal, lcc_geom::Orientation::Rotate90] {
            let s = DevelopSettings { spots: vec![spot.clone()], orientation, ..Default::default() };
            for w in [400, 120] {
                let img = render(&src, &s, Some(&store), w);
                let (cx, cy) = (img.width / 2, img.height / 2);
                let p = img.data[cy * img.width + cx];
                assert!(p[0].abs_diff(p[1]) < 12, "{orientation:?} {w}: the red object is gone ({p:?})");
                // without its patch file the spot changes nothing (no content-aware stand-in)
                let none = render(&src, &s, None, w);
                let q = none.data[cy * none.width + cx];
                assert!(q[0] > q[1] + 60, "the red object is still there: {q:?}");
            }
        }
    }

    /// The patch lands on the object it covers however the output is framed: with the output flipped, turned, or the
    /// photo warped by a lens or a keystone (the patch is in source coordinates; the chain from each output pixel to them is
    /// `Frame::out_pixel_to_photo`), an object away from the centre loses its red and nothing else changes colour.
    #[test]
    fn the_patch_covers_an_object_off_centre_under_flips_turns_and_warps() {
        let (src, store, spot) = scene_at(95.0, 80.0);
        let cases: [(&str, fn(&mut DevelopSettings)); 6] = [
            ("flip h", |s| s.crop.flip_h = true),
            ("flip v", |s| s.crop.flip_v = true),
            ("turned", |s| s.orientation = lcc_geom::Orientation::Rotate270),
            ("lens distortion", |s| s.optics.distortion = 80.0),
            ("keystone", |s| {
                s.geometry.vertical = 30.0;
                s.geometry.rotate = 4.0;
            }),
            ("flip h, turned, distortion", |s| {
                s.crop.flip_h = true;
                s.orientation = lcc_geom::Orientation::Rotate90;
                s.optics.distortion = -60.0;
            }),
        ];
        let red = |img: &lcc_raster::Rgba8| img.data.iter().filter(|p| p[0] > p[1].saturating_add(50)).count();
        for (name, edit) in cases {
            let mut s = DevelopSettings { spots: vec![spot.clone()], ..Default::default() };
            edit(&mut s);
            let (with, without) = (render(&src, &s, Some(&store), 400), render(&src, &s, None, 400));
            assert!(red(&without) > 1000, "{name}: the object is drawn without its patch ({} red pixels)", red(&without));
            assert!(red(&with) < 40, "{name}: the patch covers it ({} red pixels left of {})", red(&with), red(&without));
        }
    }

    /// `scene` with the sensor's grain on the source (a hash of the pixel: the same every run), `sigma` in linear light.
    fn grainy(mut src: Rgb32f, sigma: f32) -> Rgb32f {
        for (i, p) in src.data.iter_mut().enumerate() {
            for (c, v) in p.iter_mut().enumerate() {
                let h = (i as u64 * 3 + c as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40;
                *v += sigma * ((h % 2001) as f32 / 1000.0 - 1.0) * 1.732;
            }
        }
        src
    }

    /// A zoomed window's pixels are the whole render's: the grain a generated patch gets is fitted from the photo around it,
    /// and that fit has to come from the same pixels in a window as in the whole frame. A window inside the patch's filled
    /// area holds none of the pixels the fit measures (the patch's own unfilled ring), and one across its edge holds some of them: they gave a
    /// patch with no grain, and one with another level of it.
    #[test]
    fn a_windows_grain_on_a_patch_is_the_whole_renders() {
        let (src, store, spot) = scene_sized(200.0, 150.0, 6.0 / 400.0);
        let src = grainy(src, 0.01);
        let s = DevelopSettings { spots: vec![spot], ..Default::default() };
        let info = crate::SourceInfo { generated: Some(store), ..Default::default() };
        let render_win = |win: Option<crate::PixelWindow>| {
            let req = crate::RenderRequest { window: win, ..crate::RenderRequest::fit(400, 300) };
            crate::render(&src, &info, &s, &req).image
        };
        let whole = render_win(None);
        // the grain is really there in the whole render: the patch's pixels are not flat
        let spread = |img: &lcc_raster::Rgba8, x0: usize, y0: usize, w: usize, h: usize| {
            let v: Vec<f64> =
                (y0..y0 + h).flat_map(|y| (x0..x0 + w).map(move |x| (x, y))).map(|(x, y)| f64::from(img.data[y * img.width + x][1])).collect();
            let m = v.iter().sum::<f64>() / v.len() as f64;
            (v.iter().map(|a| (a - m).powi(2)).sum::<f64>() / v.len() as f64).sqrt()
        };
        assert!(spread(&whole, 190, 140, 20, 20) > 0.8, "the patch carries grain: {}", spread(&whole, 190, 140, 20, 20));
        // inside the filled area, across its edge, and a window around it
        for (name, win) in [
            ("inside the fill", crate::PixelWindow { x: 188, y: 138, w: 24, h: 24 }),
            ("across the patch's edge", crate::PixelWindow { x: 150, y: 120, w: 60, h: 60 }),
            ("the patch's corner", crate::PixelWindow { x: 215, y: 165, w: 60, h: 60 }),
        ] {
            let w = render_win(Some(win));
            let (mut max, mut sum) = (0u8, 0.0f64);
            for y in 0..win.h {
                for x in 0..win.w {
                    let (a, b) = (whole.data[(win.y + y) * 400 + win.x + x], w.data[y * win.w + x]);
                    for k in 0..3 {
                        max = max.max(a[k].abs_diff(b[k]));
                        sum += f64::from(a[k].abs_diff(b[k]));
                    }
                }
            }
            let mean = sum / (win.w * win.h * 3) as f64;
            assert!(max <= 2 && mean < 0.2, "{name}: the window differs from the whole render (max {max}, mean {mean:.3})");
        }
    }

    /// The box a render must hold of a patch is its rectangle in the output (two pixels of slack for the fit's neighbourhood
    /// and the edges' rounding), under flips, turns and a lens correction: every point of the rectangle's edge lies in it,
    /// and with no warp it is exactly the rectangle grown by the slack. A photo with no patch shown has no box.
    #[test]
    fn a_patch_box_is_its_rectangle_in_the_output() {
        let (_, store, spot) = scene_at(200.0, 150.0);
        let plain = DevelopSettings { spots: vec![spot.clone()], ..Default::default() };
        let frame = Frame::new(400, 300, &plain, true);
        let boxes = patch_boxes(&plain, Some(&store), &frame, 400, 300);
        assert_eq!(boxes.len(), 1);
        let b = boxes[0];
        assert!((b.x0 - 158.0).abs() < 1e-6 && (b.y0 - 108.0).abs() < 1e-6 && (b.x1 - 242.0).abs() < 1e-6 && (b.y1 - 192.0).abs() < 1e-6, "{b:?}");
        // no store, a spot that was never generated, and a store that holds nothing for it: no box
        assert!(patch_boxes(&plain, None, &frame, 400, 300).is_empty());
        let ungenerated = DevelopSettings { spots: vec![Spot { generated: None, ..spot.clone() }], ..Default::default() };
        assert!(patch_boxes(&ungenerated, Some(&store), &frame, 400, 300).is_empty());
        // flips mirror the box in the output; a lens bends the rectangle's edges, and the box holds them all
        for (name, edit) in [
            ("flip h", (|s: &mut DevelopSettings| s.crop.flip_h = true) as fn(&mut DevelopSettings)),
            ("flip v", |s| s.crop.flip_v = true),
            ("quarter turn", |s| s.orientation = lcc_geom::Orientation::Rotate90),
            ("lens distortion", |s| s.optics.distortion = 100.0),
            ("keystone", |s| s.geometry.vertical = 40.0),
        ] {
            let mut s = plain.clone();
            edit(&mut s);
            let frame = Frame::new(400, 300, &s, true);
            let (w, h) = frame.fit(400, 300);
            let boxes = patch_boxes(&s, Some(&store), &frame, w, h);
            assert_eq!(boxes.len(), 1, "{name}");
            let to_out = frame.source_to_out(w, h);
            for i in 0..=40 {
                let t = f64::from(i) / 40.0;
                let (x, y) = (0.4 + 0.2 * t, 110.0 / 300.0 + (80.0 / 300.0) * t);
                for p in [Point::new(x, 110.0 / 300.0), Point::new(x, 190.0 / 300.0), Point::new(0.4, y), Point::new(0.6, y)] {
                    let q = to_out(p).unwrap_or_else(|| panic!("{name}: {p:?} is placed"));
                    assert!(
                        q.x >= boxes[0].x0 && q.x <= boxes[0].x1 && q.y >= boxes[0].y0 && q.y <= boxes[0].y1,
                        "{name}: {q:?} outside {:?}",
                        boxes[0]
                    );
                }
            }
        }
        // off the middle, a flip puts the box on the other side
        let (_, store, spot) = scene_at(95.0, 80.0);
        let at = |flip_h: bool| {
            let mut s = DevelopSettings { spots: vec![spot.clone()], ..Default::default() };
            s.crop.flip_h = flip_h;
            let f = Frame::new(400, 300, &s, true);
            patch_boxes(&s, Some(&store), &f, 400, 300)[0]
        };
        let (a, b) = (at(false), at(true));
        assert!((a.x0 - 53.0).abs() < 1e-6 && (a.x1 - 137.0).abs() < 1e-6, "{a:?}");
        assert!((b.x0 - 263.0).abs() < 1e-6 && (b.x1 - 347.0).abs() < 1e-6 && (b.y0 - a.y0).abs() < 1e-9, "{b:?}");
    }

    /// The same for the fill of a crop extended past the photo: a window inside the blank area the fill covers holds none of
    /// the photo strip its grain is fitted from, and its fill had none while the whole render's has it.
    #[test]
    fn a_windows_grain_on_an_extended_crops_fill_is_the_whole_renders() {
        let src = grainy(Rgb32f::from_fn(400, 300, |_, _| [0.18; 3]), 0.01);
        // the fill covers the 100 px strip of the photo along the right edge and the 100 px of canvas past it
        let info = lcc_genfill::PatchInfo { rect: [0.75, 0.0, 1.25, 1.0], source_w: 400, source_h: 300, ..Default::default() };
        let layer = Arc::new(
            PatchLayer::new(info, Rgb32f::from_fn(200, 300, |_, _| [0.18; 3]), Plane::from_fn(200, 300, |x, _| if x >= 100 { 1.0 } else { 0.0 }))
                .unwrap(),
        );
        let mut s = DevelopSettings::default();
        s.crop.extend = true;
        s.crop.geometry.rect = lcc_geom::Rect::new(0.0, 0.0, 1.25, 1.0);
        s.edge_fill = Some(lcc_develop::EdgeFill {
            fill: GenFill { id: "00000000000000aa".into(), variants: 1, ..Default::default() },
            rect: [0.75, 0.0, 1.25, 1.0],
            ..Default::default()
        });
        let info = crate::SourceInfo { generated: Some(GenStore(Arc::new(One(layer)))), ..Default::default() };
        let render_win = |win: Option<crate::PixelWindow>| {
            let req = crate::RenderRequest { window: win, ..crate::RenderRequest::fit(500, 300) };
            crate::render(&src, &info, &s, &req).image
        };
        let whole = render_win(None);
        assert_eq!((whole.width, whole.height), (500, 300), "the crop is drawn past the photo");
        let spread = |img: &lcc_raster::Rgba8, x0: usize, y0: usize, w: usize, h: usize| {
            let v: Vec<f64> =
                (y0..y0 + h).flat_map(|y| (x0..x0 + w).map(move |x| (x, y))).map(|(x, y)| f64::from(img.data[y * img.width + x][1])).collect();
            let m = v.iter().sum::<f64>() / v.len() as f64;
            (v.iter().map(|a| (a - m).powi(2)).sum::<f64>() / v.len() as f64).sqrt()
        };
        assert!(spread(&whole, 420, 100, 40, 40) > 0.8, "the fill carries grain: {}", spread(&whole, 420, 100, 40, 40));
        for (name, win) in [
            ("inside the canvas", crate::PixelWindow { x: 420, y: 100, w: 40, h: 40 }),
            ("across the photo's edge", crate::PixelWindow { x: 380, y: 120, w: 60, h: 60 }),
        ] {
            let w = render_win(Some(win));
            let (mut max, mut sum) = (0u8, 0.0f64);
            for y in 0..win.h {
                for x in 0..win.w {
                    let (a, b) = (whole.data[(win.y + y) * 500 + win.x + x], w.data[y * win.w + x]);
                    for k in 0..3 {
                        max = max.max(a[k].abs_diff(b[k]));
                        sum += f64::from(a[k].abs_diff(b[k]));
                    }
                }
            }
            let mean = sum / (win.w * win.h * 3) as f64;
            assert!(max <= 2 && mean < 0.2, "{name}: the window differs from the whole render (max {max}, mean {mean:.3})");
        }
    }

    #[test]
    fn white_balance_and_exposure_still_apply_to_the_patch() {
        let (src, store, spot) = scene();
        let base = DevelopSettings { spots: vec![spot], ..Default::default() };
        let mut warm = base.clone();
        warm.light.exposure = 1.0;
        warm.wb.temp = 9000.0;
        warm.wb.tint = 20.0;
        let (a, b) = (render(&src, &base, Some(&store), 400), render(&src, &warm, Some(&store), 400));
        // the patch (centre) and the untouched photo (corner) change alike
        let (pc, pc2) = (a.data[150 * 400 + 200], b.data[150 * 400 + 200]);
        let (qc, qc2) = (a.data[20 * 400 + 20], b.data[20 * 400 + 20]);
        for c in 0..3 {
            let (dp, dq) = (i32::from(pc2[c]) - i32::from(pc[c]), i32::from(qc2[c]) - i32::from(qc[c]));
            assert!((dp - dq).abs() <= 6, "channel {c}: patch moved {dp}, photo {dq}");
        }
        assert!(pc2[0] > pc[0] + 20, "brighter and warmer");
    }

    #[test]
    fn a_moved_spot_does_not_show_its_old_patch() {
        let (_, store, mut spot) = scene();
        assert!(shown(std::slice::from_ref(&spot), Some(&store))[0].is_some());
        spot.points[0].x += 0.01;
        assert!(shown(std::slice::from_ref(&spot), Some(&store))[0].is_none());
    }

    #[test]
    fn source_mapping_inverts_orientation() {
        let s = DevelopSettings { orientation: lcc_geom::Orientation::Rotate90, ..Default::default() };
        let f = Frame::new(400, 300, &s, false);
        // the top-left of the rotated view is the bottom-left of the stored image
        let p = transformed_to_source(&f, Point::new(0.0, 0.0));
        assert!((p.x - 0.0).abs() < 1e-6 && (p.y - 300.0).abs() < 1e-6, "{p:?}");
    }

    /// A face box becomes a box in output pixels a tenth of its size larger on every side (the margin the fill keeps
    /// off a face), in any orientation; a box that is not a number excludes nothing.
    #[test]
    fn avoided_face_boxes_are_grown_by_a_tenth_on_each_side() {
        let (w, h) = (400usize, 300usize);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        // the box is 0.2 wide and 0.1 high: margins of 0.02 and 0.01 of the image
        let out = avoid_boxes(&[[0.2, 0.3, 0.4, 0.4]], &frame, w, h);
        assert_eq!(out.len(), 1);
        let want = [0.18 * 400.0, 0.29 * 300.0, 0.42 * 400.0, 0.41 * 300.0];
        for (g, e) in out[0].iter().zip(want) {
            assert!((f64::from(*g) - e).abs() < 0.05, "{:?} against {want:?}", out[0]);
        }
        // turned a quarter: the box moves with the picture, still a tenth larger on every side (the sides swap)
        let s = DevelopSettings { orientation: lcc_geom::Orientation::Rotate90, ..Default::default() };
        let turned = Frame::new(w, h, &s, true);
        let (tw, th) = (h, w);
        let o = avoid_boxes(&[[0.2, 0.3, 0.4, 0.4]], &turned, tw, th);
        let (bw, bh) = (f64::from(o[0][2] - o[0][0]), f64::from(o[0][3] - o[0][1]));
        assert!((bw / tw as f64 - 0.12).abs() < 1e-3 && (bh / th as f64 - 0.24).abs() < 1e-3, "{o:?}");
        // a box that is not a number excludes nothing: none given, or one with no area (the min / max skip a NaN)
        let hostile = avoid_boxes(&[[f64::NAN, 0.0, 1.0, 1.0], [0.0, 0.0, f64::INFINITY, 1.0]], &frame, w, h);
        assert!(hostile.iter().all(|b| !(b[0] < b[2] && b[1] < b[3])), "{hostile:?}");
    }

    /// A face's box follows the face through the lens correction, the keystone, the turns and the flips: the box is in
    /// the source's coordinates and the render has moved the content (a face box drawn through the orientation and the
    /// crop alone was displaced by the warp, past its tenth of margin).
    #[test]
    fn an_avoided_face_box_follows_the_face_through_the_warp() {
        let at = (310.0, 70.0);
        for (name, edit) in crate::tests_skin::warped_edits() {
            let mut s = DevelopSettings::default();
            edit(&mut s);
            let (frame, w, h, dot) = crate::tests_skin::dot_in_render(&s, at);
            // a box 40 px wide around the dot, in the source's own coordinates
            let b = [(at.0 - 20.0) / 400.0, (at.1 - 20.0) / 300.0, (at.0 + 20.0) / 400.0, (at.1 + 20.0) / 300.0];
            let out = avoid_boxes(&[b], &frame, w, h);
            assert_eq!(out.len(), 1, "{name}");
            let o = out[0];
            let c = ((f64::from(o[0]) + f64::from(o[2])) / 2.0, (f64::from(o[1]) + f64::from(o[3])) / 2.0);
            assert!(
                (c.0 - dot.x).hypot(c.1 - dot.y) < 3.0,
                "{name}: the box is centred at ({:.1}, {:.1}), the face is at ({:.1}, {:.1})",
                c.0,
                c.1,
                dot.x,
                dot.y
            );
            // (and it is about the face's size, a tenth larger each side, whatever the warp does to it)
            assert!(o[2] > o[0] && o[3] > o[1] && f64::from(o[2] - o[0]) > 30.0, "{name}: {o:?}");
        }
    }

    /// A patch smaller than a block of the coarse grid that finds the output pixels near it still lands, wherever it sits
    /// between the grid's sample points (the grid is padded by two blocks).
    #[test]
    fn a_patch_between_the_coarse_grids_samples_still_lands() {
        let (w, h) = (400usize, 300usize);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        // pixels 20..23 (x) by 20..23 (y): in the block 16..23, whose sample points sit at 16, 19, 23 (+ 0.5)
        let (x0, y0, x1, y1) = (20.0, 20.0, 23.0, 23.0);
        let info = PatchInfo { rect: [x0 / 400.0, y0 / 300.0, x1 / 400.0, y1 / 300.0], source_w: 400, source_h: 300, ..Default::default() };
        let layer = PatchLayer::new(info, Rgb32f::from_fn(3, 3, |_, _| [0.8, 0.1, 0.1]), Plane::from_fn(3, 3, |_, _| 1.0)).unwrap();
        let mut img = Rgb32f::from_fn(w, h, |_, _| [0.18; 3]);
        apply_layer(&mut img, &layer, &frame, 7);
        let p = img.get(21, 21);
        assert!(p[0] > 0.5 && p[1] < 0.3, "the patch is drawn: {p:?}");
        assert_eq!(img.get(40, 40), [0.18; 3], "and nothing far from it");
    }

    /// A render whose lens correction cannot be inverted at the photo's corners (the corners of a strongly corrected
    /// photo are pushed out of the output: no output pixel shows them), the output it is `w × h`, and its source mapping.
    fn corners_the_lens_cannot_place() -> (Frame, usize, usize) {
        let mut s = DevelopSettings::default();
        s.optics.distortion = 100.0;
        let frame = Frame::new(400, 300, &s, true);
        let to_out = frame.source_to_out(400, 300);
        // the precondition of the tests below: the corner is not placed, the middle is
        assert!(to_out(Point::new(0.0, 0.0)).is_none() && to_out(Point::new(0.5, 0.5)).is_some());
        (frame, 400, 300)
    }

    /// A patch whose rectangle the warp cannot place completely is read whole: its box is the whole output (a box of only
    /// the part that can be placed would hide the rest of the rectangle the grain is fitted over), where the same patch
    /// away from the corners gets a box that is just its rectangle.
    #[test]
    fn a_patch_the_warp_cannot_place_completely_has_the_whole_output_as_its_box() {
        let (frame, w, h) = corners_the_lens_cannot_place();
        let mut s = DevelopSettings::default();
        s.optics.distortion = 100.0;
        let all = lcc_geom::Rect::new(0.0, 0.0, w as f64, h as f64);
        // a patch in the top-left corner: its rectangle (5..85, 0..80 px) has an edge point the lens cannot place
        let (_, store, spot) = scene_at(45.0, 40.0);
        s.spots = vec![spot];
        let to_out = frame.source_to_out(w, h);
        assert!(to_out(Point::new(0.05, 0.0)).is_none(), "the corner patch's top edge is not placed");
        let boxes = patch_boxes(&s, Some(&store), &frame, w, h);
        assert_eq!(boxes, vec![all]);
        // the same patch in the middle of the photo is placed whole: a box smaller than the output, holding its edge
        let (_, store, spot) = scene_at(200.0, 150.0);
        s.spots = vec![spot];
        let boxes = patch_boxes(&s, Some(&store), &frame, w, h);
        assert_eq!(boxes.len(), 1);
        let b = boxes[0];
        assert!(b.x1 - b.x0 < 0.5 * w as f64 && b.y1 - b.y0 < 0.5 * h as f64, "{b:?}");
        let edge = to_out(Point::new(0.4, 0.5)).expect("placed");
        assert!(edge.x >= b.x0 && edge.x <= b.x1, "{edge:?} in {b:?}");
    }

    /// A face the warp can only partly place keeps the box of the part it can (the fill keeps off what shows of it:
    /// the face used to lose its protection altogether when one corner of its box was not placed); a face no part of which
    /// is placed shows nowhere, so has no box.
    #[test]
    fn an_avoided_face_the_warp_places_in_part_keeps_the_box_of_that_part() {
        let (frame, w, h) = corners_the_lens_cannot_place();
        let to_out = frame.source_to_out(w, h);
        // a face in the corner, reaching in: its far corner is placed, its near one (the photo's corner) is not
        let face = [0.0, 0.0, 0.3, 0.3];
        assert!(to_out(Point::new(0.0, 0.0)).is_none() && to_out(Point::new(0.33, 0.33)).is_some());
        let out = avoid_boxes(&[face], &frame, w, h);
        assert_eq!(out.len(), 1, "a face partly placed keeps a box: {out:?}");
        let o = out[0];
        assert!(o.iter().all(|v| v.is_finite()) && o[0] < o[2] && o[1] < o[3], "{o:?}");
        // the box holds the far corner of the face (grown by a tenth) where the warp puts it
        let far = to_out(Point::new(0.33, 0.33)).expect("placed");
        assert!(f64::from(o[0]) <= far.x && far.x <= f64::from(o[2]) && f64::from(o[1]) <= far.y && far.y <= f64::from(o[3]), "{far:?} in {o:?}");
        // a face wholly in the part the warp cannot place has no box (the unplaceable part is ragged, so find a face in it: a
        // tiny box (0.0004 of the photo) none of whose outline, grown by a tenth and walked in 24 steps a side, the warp can place)
        let outline_placed = |b: &[f64; 4]| {
            let (mx, my) = ((b[2] - b[0]) * 0.1, (b[3] - b[1]) * 0.1);
            let g = [b[0] - mx, b[1] - my, b[2] + mx, b[3] + my];
            (0..=24).any(|i| {
                let t = f64::from(i) / 24.0;
                let (x, y) = (g[0] + (g[2] - g[0]) * t, g[1] + (g[3] - g[1]) * t);
                [Point::new(x, g[1]), Point::new(x, g[3]), Point::new(g[0], y), Point::new(g[2], y)].iter().any(|p| to_out(*p).is_some())
            })
        };
        let nowhere = (0..30)
            .flat_map(|j| (0..30).map(move |i| (f64::from(i) * 0.01, f64::from(j) * 0.01)))
            .map(|(x, y)| [x - 0.0002, y - 0.0002, x + 0.0002, y + 0.0002])
            .find(|b| !outline_placed(b))
            .expect("the corner has a tiny box the warp cannot place at all");
        let out = avoid_boxes(&[nowhere, [0.45, 0.45, 0.55, 0.55]], &frame, w, h);
        assert_eq!(out.len(), 1, "{out:?}");
        let c = ((f64::from(out[0][0]) + f64::from(out[0][2])) / 2.0, (f64::from(out[0][1]) + f64::from(out[0][3])) / 2.0);
        assert!((c.0 - 200.0).abs() < 5.0 && (c.1 - 150.0).abs() < 5.0, "the middle face's box: {out:?}");
    }
}
