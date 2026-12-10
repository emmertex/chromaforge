//! Cable remover commands (`docs/cable-remover.md`): `spot.cableDetect` finds the wires, cables and cords in the
//! photo and adds each as a Cable spot (dabs along the line), `spot.cableSnap` snaps a brushed stroke onto the line it
//! follows. Detection and snapping run on a render of the photo as it looks now; the spots they make are ordinary
//! Cable spots, so the selection stays editable (move, delete, resize, undo) like any other.

use lcc_develop::{Spot, SpotMode};
use lcc_geom::Point;
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, f64_or, has_active};
use crate::{PhotoId, Result, Session};

/// Longest edge of the render the detector reads. A cable is a few pixels wide here even on a 60 MP photo.
const DETECT_EDGE: usize = 2560;
/// Most cables one click turns into spots (the strongest first).
const MAX_CABLES: usize = 12;

/// The photo as it looks now at [`DETECT_EDGE`], as linear luma, with the map from its pixels to normalised coords.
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
    let frame =
        lcc_pipeline::geometry::Frame::with_lens(p.width.max(1) as usize, p.height.max(1) as usize, &p.develop, false, p.embedded_lens.as_deref());
    Ok((w, h, luma, frame.out_to_norm(w, h)))
}

/// A Cable spot whose dabs follow `cable` (render pixels), spaced a little under one radius.
fn spot_of(cable: &lcc_cable::Cable, w: usize, h: usize, to_norm: &lcc_geom::Affine) -> Option<Spot> {
    let long = w.max(h) as f32;
    // the fill hole is the dabs' discs: the line's half width plus a margin for its soft edge (the render grows it a
    // little more, as it does every filled area)
    let radius = (cable.half_width * 1.25 + 2.0).max(2.0);
    // dabs close enough that the edge between two of them stays straight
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
        // a solid edge: a feathered one lets the cable's own edge show through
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
                    // the render pixel under the normalised point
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
