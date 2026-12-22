//! Cable remover commands (`docs/cable-remover.md`): `spot.cableDetect` adds each detected wire/cable as a Cable spot
//! (dabs along the line); `spot.cableSnap` snaps a brushed stroke onto the line it follows. Both run on a render of
//! the photo as it looks now; the resulting spots are ordinary Cable spots (move, delete, resize, undo).

use lcc_develop::{Spot, SpotMode};
use lcc_geom::Point;
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, f64_or, has_active};
use crate::{PhotoId, Result, Session};

/// Longest edge of the detector's render; a cable is a few px wide here even on a 60 MP photo.
const DETECT_EDGE: usize = 2560;
/// Most cables one click turns into spots (strongest first).
const MAX_CABLES: usize = 12;

/// The photo as it looks now at [`DETECT_EDGE`], linear luma, plus the pixel -> normalised coords map.
fn luma_render(s: &mut Session, id: PhotoId) -> Result<(usize, usize, Vec<f32>, lcc_geom::Affine)> {
    let mut job = s.render_job(id, DETECT_EDGE, DETECT_EDGE, false, false).ok_or_else(|| bad("spot.cableDetect", "no photo"))?;
    job.key ^= 0x6361_626c_6573_0001;
    let img = job.run().rendered.map_err(|e| bad("spot.cableDetect", e.to_string()))?.image;
    let (w, h) = (img.width, img.height);
    let luma: Vec<f32> = img
        .data
        .iter()
        .map(|p| {
            let v: f32 = (0.2126 * f32::from(p[0]) + 0.7152 * f32::from(p[1]) + 0.0722 * f32::from(p[2])) / 255.0;
            v.clamp(0.0, 1.0).powf(2.2)
        })
        .collect();
    let p = s.catalog.photo(id).ok_or_else(|| bad("spot.cableDetect", "no photo"))?;
    Ok((w, h, luma, crate::media::render_frame(p).out_to_norm(w, h)))
}

/// Cable spot whose dabs follow `cable` (render px), spaced just under one radius.
fn spot_of(cable: &lcc_cable::Cable, w: usize, h: usize, to_norm: &lcc_geom::Affine) -> Option<Spot> {
    let long = w.max(h) as f32;
    // fill hole = the dabs' discs: line half width + soft-edge margin (the render grows it a bit more, as for any fill)
    let radius = (cable.half_width * 1.25 + 2.0).max(2.0);
    // dabs close enough to keep the edge between two straight
    let step = (radius * 0.5).max(1.0);
    let line = lcc_cable::resample(&cable.points, step);
    let points: Vec<Point> =
        line.iter().take(lcc_develop::MAX_SPOT_POINTS).map(|q| to_norm.apply(Point::new(f64::from(q.0), f64::from(q.1)))).collect();
    if points.len() < 2 {
        return None;
    }
    Some(Spot {
        mode: SpotMode::Cable,
        points,
        size: f64::from(radius / long),
        // solid edge: a feathered one shows the cable's own edge
        feather: 0.0,
        opacity: 100.0,
        source_offset: None,
        auto: None,
        generated: None,
        selection: None,
    })
}

fn add_spots(s: &mut Session, id: PhotoId, spots: Vec<Spot>, label: &str) -> Result<usize> {
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    let first = d.spots.len();
    let room = lcc_develop::MAX_SPOTS.saturating_sub(first);
    d.spots.extend(spots.into_iter().take(room));
    let n = d.spots.len();
    if n == first {
        return Err(bad("spot.cableDetect", "the photo already has the most spots it can hold"));
    }
    s.set_develop(id, d, label)?;
    s.active_spot = Some(n - 1);
    s.spot_picked = None;
    Ok(n - first)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "spot.cableDetect",
            "Remove Cables",
            [],
            None,
            "{point?: [x,y] normalised (only the cable nearest this point), minLength?: fraction of the long edge (0.06)}: find the wires, cables and cords in the photo (thin lines of any colour, over sky, bokeh or floor) and add each as an editable Cable spot that rebuilds the line from the photo's own surroundings with matching grain; one undo step → {found, lengths: [px at the working size], size: [w,h]}. Nothing found is an error that changes nothing.",
            has_active,
            |s, p| {
                let c = "spot.cableDetect";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let (w, h, luma, to_norm) = luma_render(s, id)?;
                let params = lcc_cable::Params {
                    min_len: f64_or(p, "minLength", f64::from(lcc_cable::Params::default().min_len)).clamp(0.01, 0.5) as f32,
                    ..lcc_cable::Params::default()
                };
                let mut found = lcc_cable::detect(w, h, &luma, &params);
                if let Some(q) = p.get("point").and_then(Value::as_array).filter(|a| a.len() >= 2) {
                    let (nx, ny) = (q[0].as_f64().unwrap_or(0.5), q[1].as_f64().unwrap_or(0.5));
                    // render pixel under the normalised point
                    let px = to_norm.inverse().unwrap_or(lcc_geom::Affine::IDENTITY).apply(Point::new(nx, ny));
                    let near = |cb: &lcc_cable::Cable| {
                        cb.points
                            .iter()
                            .map(|o| ((f64::from(o.0) - px.x).powi(2) + (f64::from(o.1) - px.y).powi(2)).sqrt())
                            .fold(f64::INFINITY, f64::min)
                    };
                    found.sort_by(|a, b| near(a).total_cmp(&near(b)));
                    found.truncate(1);
                }
                found.truncate(MAX_CABLES);
                let spots: Vec<Spot> = found.iter().filter_map(|cb| spot_of(cb, w, h, &to_norm)).collect();
                if spots.is_empty() {
                    return Err(bad(c, "no cables found (a thin line has to show against what is behind it)"));
                }
                let lengths: Vec<f32> = found.iter().map(lcc_cable::Cable::length).collect();
                let n = add_spots(s, id, spots, "Remove Cables")?;
                Ok(json!({"found": n, "lengths": lengths, "size": [w, h]}))
            }
        ),
        cmd!(
            "spot.cableSnap",
            "Snap Stroke to Cable",
            [],
            None,
            "{points: [[x,y],…] normalised (a brushed stroke along a cable), radius?: px at the working size the stroke may be off the cable (14)}: the Cable spot that follows the line under the stroke, as spot.cableDetect makes it; a stroke that is not along a line becomes a Cable spot of the stroke itself; one undo step → {index, snapped: bool}",
            has_active,
            |s, p| {
                let c = "spot.cableSnap";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let pts: Vec<Point> = p
                    .get("points")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|q| Some(Point::new(q.get(0)?.as_f64()?, q.get(1)?.as_f64()?))).collect())
                    .unwrap_or_default();
                if pts.len() < 2 {
                    return Err(bad(c, "give at least two points along the cable"));
                }
                let (w, h, luma, to_norm) = luma_render(s, id)?;
                let inv = to_norm.inverse().unwrap_or(lcc_geom::Affine::IDENTITY);
                let stroke: Vec<(f32, f32)> = pts.iter().map(|q| inv.apply(*q)).map(|q| (q.x as f32, q.y as f32)).collect();
                let radius = f64_or(p, "radius", 14.0).clamp(2.0, 60.0) as f32;
                let (cable, snapped) = match lcc_cable::snap(w, h, &luma, &stroke, radius) {
                    Some(cb) => (cb, true),
                    None => (lcc_cable::Cable { points: stroke, half_width: 1.5, strength: 0.0 }, false),
                };
                let spot = spot_of(&cable, w, h, &to_norm).ok_or_else(|| bad(c, "the stroke is too short"))?;
                let n = add_spots(s, id, vec![spot], "Remove Cable")?;
                let _ = n;
                Ok(json!({"index": s.active_spot, "snapped": snapped}))
            }
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_render_lens::{LENSES, crop_the_middle, demo_raw, near};

    /// The detector's render is mapped back to the photo through the whole (uncropped) frame the render draws, whatever the
    /// photo's crop and lens (a frame drawn cropped would put the render's corners on the crop's).
    #[test]
    fn the_detectors_render_is_mapped_through_the_uncropped_frame() {
        for k in LENSES {
            let mut s = Session::new();
            let id = demo_raw(&mut s, k, crop_the_middle);
            let (w, h, luma, to_norm) = luma_render(&mut s, id).unwrap();
            assert_eq!(luma.len(), w * h, "k {k:?}");
            assert!((w as f64 / h as f64 - 1.5).abs() < 0.01, "k {k:?}: the render is the whole photo, not its crop: {w}x{h}");
            near(to_norm.apply(Point::new(0.0, 0.0)), 0.0, 0.0, "the render's first corner");
            near(to_norm.apply(Point::new(w as f64, h as f64)), 1.0, 1.0, "the render's last corner");
        }
    }
}
