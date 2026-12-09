//! Remove Dust: the dust spots of one photo, from its own pixels and from its camera body's dust map, turned into
//! heal spots tagged *auto dust* — and what the photo teaches the body's map.
//!
//! The photo is analysed as rendered uncropped (≈1600 px, without its auto-dust spots: they'd hide the dust) by
//! `lcc_pipeline::dust`. Three coordinate systems meet here, and every conversion goes through the render's
//! [`Frame`] ([`PhotoContext::frame`]), never a hand-written part of the chain:
//!
//! - **render** positions (0..1 of the analysed image): what the detector finds and probes. The render carries the photo's
//!   flips and its lens / perspective correction;
//! - **spot** coordinates (0..1 of the transformed image: the render without its flips; crops never move spots, which
//!   live in the uncropped frame): where a heal spot is stored;
//! - **sensor** positions (the developed area before the file's and the user's rotation and before the corrections):
//!   what the body's map holds, so every photo of the body, however it is turned, flipped or corrected, shares it.
//!
//! Each spot is healed, or evened out (a flat-field lift that keeps the texture inside)
//! when that leaves it closer to its surroundings — the usual case for large, faint shadows at wide apertures.

use lcc_develop::{AutoSpot, AutoSpotKind, Spot, SpotMode};
use lcc_geom::{Orientation, Point};
use lcc_pipeline::dust::{DustField, DustSpot};
use lcc_pipeline::geometry::Frame;
use lcc_raster::{Rgb32f, Rgba8};

use crate::sensor_maps::{self, DustCheck, DustSeen, Half, Refusal, Shot};

/// Detections less sure than this are not added.
pub const MIN_CONFIDENCE: f32 = 0.55;
/// The long edge the photo is analysed at.
pub const EDGE: usize = 1600;

/// Where a photo sits on its sensor, and what it is.
#[derive(Clone, Debug, Default)]
pub struct PhotoContext {
    /// The camera body (`None`: the photo alone, no map).
    pub body: Option<String>,
    pub model: String,
    pub sensor: [usize; 2],
    /// Where the photo's stored frame sits on the camera's sensor ([`crate::sensor_maps::PhotoSensor::place`]):
    /// dust positions are fractions of that frame, so the body's dust map is only used and added to for the same place.
    pub place: crate::sensor_maps::Place,
    /// The file's orientation (the user's is in [`Self::frame`]).
    pub exif: Orientation,
    /// The developed area (before rotation), for the map's aspect.
    pub developed: [usize; 2],
    pub shot: Shot,
    /// The analysed render's geometry: uncropped, with the user's orientation, its flips and the lens and perspective
    /// correction it was drawn with. `None`: none of them (a photo alone: only the file's orientation applies).
    pub frame: Option<Frame>,
}

impl PhotoContext {
    /// A position read off the analysed image (0..1 of it) → spot coordinates (0..1 of the transformed image): the render's
    /// flips undone ([`Frame::out_to_transformed`]). `None` where that is not a place.
    pub fn to_spot(&self, p: (f64, f64)) -> Option<(f64, f64)> {
        match &self.frame {
            Some(f) => f.out_to_transformed(Point::new(p.0, p.1)).map(|q| (q.x, q.y)),
            None => (p.0.is_finite() && p.1.is_finite()).then_some(p),
        }
    }

    /// A position read off the analysed image (0..1 of it) → on the sensor: through the render's flips, the lens and
    /// perspective correction and the user's and the file's orientation ([`Frame::out_to_source`], then the file's
    /// orientation). `None` where that is not a place.
    pub fn to_sensor(&self, p: (f64, f64)) -> Option<(f64, f64)> {
        let at = Point::new(p.0, p.1);
        let s = match &self.frame {
            Some(f) => f.out_to_source(1, 1)(at)?,
            None => at,
        };
        let q = lcc_pipeline::geometry::photo_to_source(self.exif, s);
        (q.x.is_finite() && q.y.is_finite()).then_some((q.x, q.y))
    }

    /// A sensor position → on the analysed image (0..1 of it): the inverse of [`Self::to_sensor`]
    /// ([`Frame::source_to_out`]). `None` where the correction cannot place it (far outside a strong one): the map's spot
    /// has no place on this photo.
    pub fn to_render(&self, p: (f64, f64)) -> Option<(f64, f64)> {
        let s = lcc_pipeline::geometry::source_to_photo(self.exif, Point::new(p.0, p.1));
        let q = match &self.frame {
            Some(f) => f.source_to_out(1, 1)(s)?,
            None => s,
        };
        (q.x.is_finite() && q.y.is_finite()).then_some((q.x, q.y))
    }
}

/// What the body's dust map did for one photo ([`PhotoDust::map`]): a closed list, so a caller says why a photo learnt
/// nothing and used nothing instead of reporting the same as "nothing to learn".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MapUse {
    /// The photo has no body or sensor size (no map applies).
    #[default]
    Alone,
    /// The body has no dust map yet: the photo starts it (when it learns).
    NoMapYet,
    /// The body's map was used (when asked) and learnt from (when asked).
    Used,
    /// The body's map was learnt under the old convention (positions of the renders it was learnt from, not of the sensor):
    /// kept as it is, neither used nor added to, until `camera.dustMap.rebuild` relearns it ([`BodyMap::dust_stale`]).
    Stale,
    /// The body's map is for another sensor (a model or raw size the body also shoots: sRAW / mRAW, a reused serial):
    /// neither used nor added to.
    OtherSensor,
    /// The body's dust map is for the same raw size at another place on the sensor (another crop mode: a speck sits at
    /// another fraction of the frame): neither used nor added to.
    OtherPlace,
    /// The photo's file states a window that is not its frame's, or one that cannot be read, so which crop mode it is is not
    /// known: the body's dust map is neither used nor added to (a speck's place on it could be any other mode's).
    UnplacedFrame,
    /// The map was not saved (the reason is logged): this photo's lesson is in memory for this run only.
    NotSaved,
}

impl MapUse {
    /// What to tell the user, for the cases that need an action (`None` for the others).
    pub fn note(self) -> Option<&'static str> {
        match self {
            MapUse::Stale => Some(
                "this camera body's dust map was learnt before dust positions were true sensor positions; it is kept but not used or added to. Run camera.dustMap.rebuild for the body to relearn it",
            ),
            MapUse::OtherSensor => Some(
                "this camera body's dust map is for another sensor size or model, so this photo neither uses nor adds to it (camera.dustMap.clear for the body starts a map for this size)",
            ),
            MapUse::OtherPlace => Some(
                "this camera body's dust map was learnt in another crop mode (the frame sits at another place on the sensor), so this photo neither uses nor adds to it (camera.dustMap.clear for the body starts a map for this crop mode)",
            ),
            MapUse::UnplacedFrame => Some(
                "this photo's file does not say where its frame sits on the sensor in a way that matches the frame (so which crop mode it is is not known), so it neither uses nor adds to this camera body's dust map",
            ),
            MapUse::NotSaved => Some("this camera body's dust map could not be saved; what this photo taught it is kept for this run only"),
            MapUse::Alone | MapUse::NoMapYet | MapUse::Used => None,
        }
    }
}

/// What [`analyse`] found.
#[derive(Clone, Debug, Default)]
pub struct PhotoDust {
    /// The spots to add (each tagged auto dust).
    pub spots: Vec<Spot>,
    /// Found on this photo alone, and how many of those the body's map has.
    pub found: usize,
    pub confirmed: usize,
    /// Added from the body's map though not found here (the place is smooth, the spot faint).
    pub from_map: usize,
    /// Map spots left alone because the place is textured (subject detail).
    pub skipped: usize,
    /// The photo was added to the body's dust map.
    pub learnt: bool,
    /// Dust the frame gives no place on the photo (a position that is not a number): left out, not stored.
    pub unplaced: usize,
    /// What the body's dust map did for this photo.
    pub map: MapUse,
    /// Map spots left out because they lie off this photo (the correction crops the place away, or cannot place it), and
    /// ones left out because the place could not be measured on it.
    pub off_photo: usize,
    pub unmeasured: usize,
}

/// The image as linear RGB (for the spot tools).
fn linear(img: &Rgba8) -> Rgb32f {
    let lin = |v: u8| lcc_color::transfer::srgb_to_linear(f32::from(v) / 255.0);
    Rgb32f { width: img.width, height: img.height, data: img.data.iter().map(|p| [lin(p[0]), lin(p[1]), lin(p[2])]).collect() }
}

/// Heal or Even Out for a spot at `c` (pixels) of radius `r` (pixels): the one whose result is closer to the ring
/// around it (mean and spread), trying both on a window of `img`. Heal also gets its source offset (pixels).
fn choose(img: &Rgb32f, c: (f32, f32), r: f32) -> (SpotMode, Option<(f32, f32)>) {
    let src = lcc_pipeline::spots::ranked_sources(img, c, r).first().copied();
    let pad = (7.0 * r).ceil() as usize;
    let (cx, cy) = (c.0.max(0.0) as usize, c.1.max(0.0) as usize);
    let (x0, y0) = (cx.saturating_sub(pad), cy.saturating_sub(pad));
    let (x1, y1) = ((cx + pad).min(img.width), (cy + pad).min(img.height));
    if x1 <= x0 + 4 || y1 <= y0 + 4 {
        return (SpotMode::Heal, src);
    }
    let (w, h) = (x1 - x0, y1 - y0);
    let window = Rgb32f::from_fn(w, h, |x, y| img.get(x0 + x, y0 + y));
    let long = w.max(h) as f64;
    let frame = lcc_pipeline::geometry::Frame::new(w, h, &lcc_develop::DevelopSettings::default(), true);
    let at = Point::new((f64::from(c.0) - x0 as f64) / w as f64, (f64::from(c.1) - y0 as f64) / h as f64);
    let score = |mode: SpotMode, offset: Option<(f32, f32)>| {
        let mut out = window.clone();
        let spot = Spot {
            mode,
            points: vec![at],
            size: f64::from(r) / long,
            source_offset: offset.map(|o| Point::new(f64::from(o.0) / w as f64, f64::from(o.1) / h as f64)),
            ..Default::default()
        };
        lcc_pipeline::spots::apply(&mut out, &[spot], &frame, frame.px_per_long(w));
        // luminance statistics inside the spot and on the ring around it
        let (mut a, mut b) = (Vec::new(), Vec::new());
        let (sx, sy) = (f64::from(c.0) - x0 as f64, f64::from(c.1) - y0 as f64);
        for y in 0..h {
            for x in 0..w {
                let d = ((x as f64 + 0.5 - sx).powi(2) + (y as f64 + 0.5 - sy).powi(2)).sqrt() / f64::from(r);
                let p = out.get(x, y);
                let l = 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
                if d < 0.7 {
                    a.push(l);
                } else if (1.3..2.5).contains(&d) {
                    b.push(l);
                }
            }
        }
        let stats = |v: &[f32]| {
            let n = v.len().max(1) as f32;
            let m = v.iter().sum::<f32>() / n;
            (m, (v.iter().map(|x| (x - m).powi(2)).sum::<f32>() / n).sqrt())
        };
        let ((ma, sa), (mb, sb)) = (stats(&a), stats(&b));
        (ma - mb).abs() / mb.max(1e-4) + (sa - sb).abs() / mb.max(1e-4)
    };
    let heal = score(SpotMode::Heal, src);
    let flat = score(SpotMode::Flat, None);
    // Even Out keeps what is under the shadow (dividing by its transmission is what removes dust); Heal copies other
    // pixels in, which can bring a pebble or a ripple along: it is taken only when Even Out is clearly worse
    if flat <= heal * 3.0 { (SpotMode::Flat, None) } else { (SpotMode::Heal, src) }
}

/// The spot for a dust shadow at `(x, y)` (0..1 of the analysed image `img`) of radius `radius` (fraction of the long
/// edge). The spot is stored in spot coordinates ([`PhotoContext::to_spot`]), and so is its source offset: the offset
/// `choose` finds is a step in the render's pixels, which a flipped render turns round. `None` where the frame gives the
/// shadow no place on the photo (nothing not a number is stored as a spot).
fn make_spot(img: &Rgb32f, ctx: &PhotoContext, x: f64, y: f64, radius: f64, auto: AutoSpot) -> Option<Spot> {
    let (w, h) = (img.width as f64, img.height as f64);
    let long = w.max(h);
    let r = (radius * long).max(1.0) as f32;
    let at = ctx.to_spot((x, y))?;
    let (mode, offset) = choose(img, ((x * w) as f32, (y * h) as f32), r);
    Some(Spot {
        mode,
        points: vec![Point::new(at.0, at.1)],
        size: radius.clamp(crate::cmd::SPOT_SIZE.0, crate::cmd::SPOT_SIZE.1),
        feather: 60.0,
        opacity: 100.0,
        // (a source whose far end has no place goes without: the render picks one)
        source_offset: offset.and_then(|o| {
            let to = ctx.to_spot((x + f64::from(o.0) / w, y + f64::from(o.1) / h))?;
            Some(Point::new(to.0 - at.0, to.1 - at.1))
        }),
        generated: None,
        auto: Some(auto),
        selection: None,
    })
}

/// The dust of one photo (`img`: rendered uncropped, without auto-dust spots). With `use_map`, the body's map adds
/// its spots; with `learn`, the photo is added to the map (once: shots are remembered).
pub fn analyse(img: &Rgba8, ctx: &PhotoContext, sensitivity: f32, use_map: bool, learn: bool) -> PhotoDust {
    let mut out = PhotoDust::default();
    let Some(field) = DustField::new(img) else { return out };
    let lin = linear(img);
    let found: Vec<DustSpot> = field.detect(sensitivity).into_iter().filter(|d| d.confidence >= MIN_CONFIDENCE).collect();
    out.found = found.len();
    let body = ctx.body.as_deref().filter(|_| ctx.sensor != [0, 0]);
    // the map as this photo meets it
    out.map = match body.map(sensor_maps::get) {
        None => MapUse::Alone,
        Some(None) => MapUse::NoMapYet,
        Some(Some(m)) => match m.refusal(Half::Dust, &ctx.model, ctx.sensor, ctx.place) {
            Some(Refusal::OtherPlace) => MapUse::OtherPlace,
            Some(Refusal::UnplacedFrame) => MapUse::UnplacedFrame,
            Some(_) => MapUse::OtherSensor,
            None if m.dust_stale() => MapUse::Stale,
            None => MapUse::Used,
        },
    };
    let usable = matches!(out.map, MapUse::NoMapYet | MapUse::Used);
    // what the photo teaches the map
    if learn
        && usable
        && let Some(b) = body
    {
        // (a find the frame gives no place on the sensor teaches nothing)
        let seen: Vec<DustSeen> = found
            .iter()
            .filter_map(|d| {
                let (x, y) = ctx.to_sensor((d.x, d.y))?;
                Some(DustSeen { x, y, radius: d.radius, strength: d.strength, dip: d.dip })
            })
            .collect();
        let check = |x: f64, y: f64, r: f64| {
            let (px, py) = ctx.to_render((x, y))?;
            field.probe(px, py, r).map(|p| DustCheck { dip: p.dip, testable: p.testable })
        };
        let aspect = if ctx.developed[1] > 0 { ctx.developed[0] as f64 / ctx.developed[1] as f64 } else { 1.5 };
        match sensor_maps::update(b, "", &ctx.model, ctx.sensor, Half::Dust, ctx.place, |m| {
            if !(m.aspect.is_finite() && m.aspect > 0.0) {
                m.aspect = aspect;
            }
            m.record_dust(&ctx.shot, &seen, check)
        }) {
            Ok(learnt) => out.learnt = learnt,
            Err(e) => {
                // (the map is for another sensor or place, or could not be written; the first two were ruled out above)
                log::warn!("dust map {b}: {e}");
                out.map = match e.refusal() {
                    Some(Refusal::OtherPlace) => MapUse::OtherPlace,
                    Some(Refusal::UnplacedFrame) => MapUse::UnplacedFrame,
                    Some(_) => MapUse::OtherSensor,
                    None => MapUse::NotSaved,
                };
            }
        }
    }
    // the map's spots for this photo's time and aperture
    let mut map_spots: Vec<(f64, f64, f64, f32, bool)> = Vec::new();
    if use_map
        && usable
        && let Some(b) = body
        && let Some(m) = sensor_maps::get(b)
    {
        for (x, y, r, strength, confirmed) in m.dust_for(ctx.shot.time(), ctx.shot.f_number) {
            // (a map spot the correction cannot place on this photo is not on it)
            match ctx.to_render((x, y)) {
                Some((px, py)) => map_spots.push((px, py, r, strength, confirmed)),
                None => out.off_photo += 1,
            }
        }
    }
    let long = img.width.max(img.height) as f64;
    let (w, h) = (img.width as f64, img.height as f64);
    let near =
        |a: (f64, f64), b: (f64, f64), r: f64| (((a.0 - b.0) * w).powi(2) + ((a.1 - b.1) * h).powi(2)).sqrt() <= (1.5 * r * long).max(0.004 * long);
    let mut used = vec![false; map_spots.len()];
    for d in &found {
        let matched = map_spots.iter().position(|m| near((d.x, d.y), (m.0, m.1), d.radius.max(m.2)));
        let confirmed = matched.and_then(|i| map_spots.get(i)).is_some_and(|m| m.4);
        if let Some(u) = matched.and_then(|i| used.get_mut(i)) {
            *u = true;
        }
        out.confirmed += usize::from(confirmed);
        let confidence = if confirmed { d.confidence.max(0.9) } else { d.confidence };
        match make_spot(&lin, ctx, d.x, d.y, d.radius, AutoSpot { kind: AutoSpotKind::Dust, confirmed, confidence }) {
            Some(sp) => out.spots.push(sp),
            None => out.unplaced += 1,
        }
    }
    for (m, u) in map_spots.iter().zip(&used) {
        if *u {
            continue;
        }
        let (x, y, r, strength, confirmed) = *m;
        let Some(p) = field.probe(x, y, r) else {
            out.unmeasured += 1;
            continue;
        };
        // never on subject detail; a spot only seen twice must show here
        if !p.testable {
            out.skipped += 1;
            continue;
        }
        if !confirmed && p.dark < 0.4 * strength {
            continue;
        }
        let confidence = if p.dark >= 0.4 * strength { 0.8 } else { 0.6 };
        match make_spot(&lin, ctx, x, y, r, AutoSpot { kind: AutoSpotKind::Dust, confirmed, confidence }) {
            Some(sp) => {
                out.from_map += 1;
                out.spots.push(sp);
            }
            None => out.unplaced += 1,
        }
    }
    out
}

/// The settings the dust analysis renders a photo with: its geometry (orientation, flips, lens and perspective
/// corrections: where the positions are) and nothing of its look ([`look_free`]), and without its auto-dust spots: they
/// would hide the dust.
pub fn analysis_settings(s: &lcc_develop::DevelopSettings) -> lcc_develop::DevelopSettings {
    look_free(s, without_auto_dust(s).spots)
}

/// The settings Find Blemishes renders a photo with: [`look_free`], like the dust analysis, with every spot the photo has
/// (healed dust is not a blemish to find; the heal spots Find Blemishes made earlier are untagged and stay too). Smooth
/// Skin is off in it: the skin as it is.
pub fn blemish_settings(s: &lcc_develop::DevelopSettings) -> lcc_develop::DevelopSettings {
    look_free(s, s.spots.clone())
}

/// `s` as the analyses of the photo's pixels (dust, blemishes) see it, with `spots`: its geometry and nothing of its look,
/// so every photo is measured on one scale. The detectors decode the 8-bit render as scene-linear light and compare dips
/// against fixed limits, and the body's dust map keeps the dip, strength and radius it measured; a shadow that multiplies
/// the light by one factor is that factor only on a render without a tone curve, contrast, black and white, noise
/// reduction, grain, local adjustments, a creative profile or a vignette to bend it, and the photos of a body are edited
/// differently. Kept: the white balance (a per-colour factor the dip is relative to), the sensor and outlier repairs
/// (decode-time, they set which decoded source is reused), the manual lateral CA, the lens profile and flat-field map (the
/// lens's own), the sections' eyes, and `spots`.
///
/// Every field of [`DevelopSettings`](lcc_develop::DevelopSettings) is named below, kept or reset, with no `..Default`: a
/// field added to the settings is a compile error here until someone decides whether the analyses see it (an allow-list on
/// `..Default::default()` dropped a new field silently, and one that belongs to the geometry would have moved the
/// positions).
fn look_free(s: &lcc_develop::DevelopSettings, spots: Vec<lcc_develop::Spot>) -> lcc_develop::DevelopSettings {
    use lcc_develop::{Crop, Detail, DevelopSettings, Optics};
    let d = DevelopSettings::default();
    // (a manual vignette and the defringe change the light the dust is measured in; the lens's own correction stays)
    let o = Optics::default();
    DevelopSettings {
        version: d.version,
        process: d.process,
        profile: d.profile,
        treatment: d.treatment,
        wb: s.wb,
        light: d.light,
        hdr: d.hdr,
        curve: d.curve,
        color: d.color,
        mixer: d.mixer,
        point_colors: d.point_colors,
        bw_mix: d.bw_mix,
        grading: d.grading,
        primaries: d.primaries,
        levels: d.levels,
        tone_eq: d.tone_eq,
        hsl_curves: d.hsl_curves,
        effects: d.effects,
        vignette: d.vignette,
        glow: d.glow,
        grain: d.grain,
        detail: Detail { nr_outliers: s.detail.nr_outliers, ..d.detail },
        optics: Optics {
            vignetting: o.vignetting,
            vignetting_midpoint: o.vignetting_midpoint,
            defringe_purple_amount: o.defringe_purple_amount,
            defringe_green_amount: o.defringe_green_amount,
            ..s.optics.clone()
        },
        geometry: s.geometry.clone(),
        crop: Crop { flip_h: s.crop.flip_h, flip_v: s.crop.flip_v, ..d.crop },
        orientation: s.orientation,
        masks: d.masks,
        spots,
        red_eye: d.red_eye,
        lens_blur: d.lens_blur,
        enhance: d.enhance,
        calibration: d.calibration,
        skin: d.skin,
        skin_analysis: d.skin_analysis,
        retouch: d.retouch,
        retouch_analysis: d.retouch_analysis,
        sensor: s.sensor,
        film_dust: d.film_dust,
        disabled_sections: s.disabled_sections.clone(),
        plugin_filters: d.plugin_filters,
        edge_fill: d.edge_fill,
    }
}

/// Settings without their auto-dust spots (the ones a user moved or resized are theirs, untagged, and stay).
pub fn without_auto_dust(s: &lcc_develop::DevelopSettings) -> lcc_develop::DevelopSettings {
    let mut s = s.clone();
    s.spots.retain(|sp| !sp.auto.is_some_and(|a| a.kind == AutoSpotKind::Dust));
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensor_and_photo_positions_map_both_ways_under_rotation() {
        for exif in [Orientation::Normal, Orientation::Rotate90, Orientation::Rotate270, Orientation::Rotate180, Orientation::FlipH] {
            for user in [Orientation::Normal, Orientation::Rotate90, Orientation::Transpose] {
                let settings = lcc_develop::DevelopSettings { orientation: user, ..Default::default() };
                for frame in [None, Some(Frame::new(400, 300, &settings, false))] {
                    // (with no frame there is no user orientation to turn by: only the file's)
                    let ctx = PhotoContext { exif, frame: frame.clone(), ..Default::default() };
                    let p = (0.23, 0.71);
                    let s = ctx.to_sensor(p).expect("no correction: always placed");
                    let back = ctx.to_render(s).expect("no correction: always placed");
                    assert!((back.0 - p.0).abs() < 1e-12 && (back.1 - p.1).abs() < 1e-12, "{exif:?} {user:?} {}", frame.is_some());
                }
            }
        }
        // a portrait shot (the camera turned clockwise: the file says Rotate90) puts the sensor's top-left corner at
        // the photo's top-right
        let ctx = PhotoContext { exif: Orientation::Rotate90, ..Default::default() };
        let (x, y) = ctx.to_render((0.0, 0.0)).expect("placed");
        assert!((x - 1.0).abs() < 1e-12 && y.abs() < 1e-12);
        // and the user's Rotate Left on top undoes it
        let rotated_back = lcc_develop::DevelopSettings { orientation: Orientation::Rotate270, ..Default::default() };
        let ctx = PhotoContext { exif: Orientation::Rotate90, frame: Some(Frame::new(400, 300, &rotated_back, false)), ..Default::default() };
        let (x, y) = ctx.to_render((0.2, 0.3)).expect("placed");
        assert!((x - 0.2).abs() < 1e-12 && (y - 0.3).abs() < 1e-12);
    }

    /// A body's map for another sensor size is neither used nor added to, and the photo says so (it reported `learnt: false`
    /// and no map spots, the same as "nothing to learn"); off-photo and unmeasurable map spots are counted.
    #[test]
    fn a_map_for_another_sensor_is_reported_and_map_spots_that_are_left_out_are_counted() {
        let _maps = crate::sensor_maps::change_generation();
        let body = "dust-map-other-sensor";
        let img = Rgba8::filled(300, 200, [100, 100, 100, 255]);
        let ctx = |sensor: [usize; 2]| PhotoContext { body: Some(body.into()), model: "M".into(), sensor, ..Default::default() };
        // no map yet: the photo starts it
        let r = analyse(&img, &ctx([100, 100]), 50.0, true, true);
        assert_eq!((r.map, r.learnt), (MapUse::NoMapYet, true));
        let r = analyse(&img, &ctx([100, 100]), 50.0, true, true);
        assert_eq!((r.map, r.learnt), (MapUse::Used, false), "the same photo is counted once: nothing new, nothing wrong");
        // the same body shot at another raw size
        let other = analyse(&img, &ctx([200, 100]), 50.0, true, true);
        assert_eq!((other.map, other.learnt, other.from_map), (MapUse::OtherSensor, false, 0));
        assert!(other.map.note().is_some_and(|n| n.contains("another sensor")));
        assert_eq!(crate::sensor_maps::get(body).unwrap().dust_photos, 1, "it was not added to");
        // confirmed map spots this photo's frame cannot use are counted, not silently dropped: one the correction gives no place
        // at all (off the photo), one it places outside the picture (nothing there to measure)
        let mut framed = ctx([100, 100]);
        let mut s = lcc_develop::DevelopSettings::default();
        s.optics.distortion = 100.0;
        s.geometry.vertical = 100.0;
        framed.frame = Some(Frame::new(300, 200, &s, false));
        assert_eq!((framed.to_render((1.0, 1.0)), framed.to_render((0.0, 1.0)).map(|p| p.0 > 1.0 || p.1 < 0.0)), (None, Some(true)));
        let entry = |x: f64, y: f64| crate::sensor_maps::DustEntry {
            x,
            y,
            windows: vec![crate::sensor_maps::DustWindow { hits: 3, buckets: 3, ..Default::default() }],
            apertures: vec![crate::sensor_maps::ApertureLook { f: 8.0, radius: 0.004, strength: 0.1, dip: 0.1, n: 3 }],
            confirmed: true,
        };
        crate::sensor_maps::update(body, "", "M", [100, 100], Half::Dust, None, |m| m.dust = vec![entry(1.0, 1.0), entry(0.0, 1.0)]).unwrap();
        let r = analyse(&img, &framed, 50.0, true, false);
        assert_eq!((r.off_photo, r.unmeasured, r.from_map), (1, 1, 0), "{r:?}");
        let _ = crate::sensor_maps::clear(body, true, true);
    }

    /// Dust positions are fractions of the stored frame, so a photo of another crop mode of the same stored size (another
    /// place on the sensor) neither uses the body's dust map nor adds to it, and says so; a photo whose place is unknown
    /// is taken by size alone; clearing the dust forgets the place.
    #[test]
    fn a_dust_map_is_for_one_place_on_the_sensor() {
        let _maps = crate::sensor_maps::change_generation();
        let body = "dust-map-other-place";
        let img = Rgba8::filled(300, 200, [100, 100, 100, 255]);
        let ctx = |origin: Option<[usize; 2]>, k: u64| PhotoContext {
            body: Some(body.into()),
            model: "M".into(),
            sensor: [100, 100],
            place: origin.into(),
            shot: Shot { fingerprint: k, ..Default::default() },
            ..Default::default()
        };
        let (here, there) = (Some([688, 0]), Some([688, 440]));
        let r = analyse(&img, &ctx(here, 1), 50.0, true, true);
        assert_eq!((r.map, r.learnt), (MapUse::NoMapYet, true));
        assert_eq!(crate::sensor_maps::get(body).unwrap().dust_origin, here, "the first photo decides the place");
        let r = analyse(&img, &ctx(there, 2), 50.0, true, true);
        assert_eq!((r.map, r.learnt, r.from_map), (MapUse::OtherPlace, false, 0), "the same stored size elsewhere on the sensor");
        assert!(r.map.note().is_some_and(|n| n.contains("another crop mode")));
        assert_eq!(crate::sensor_maps::get(body).unwrap().dust_photos, 1, "it was not added to");
        let r = analyse(&img, &ctx(None, 3), 50.0, true, true);
        assert_eq!((r.map, r.learnt), (MapUse::Used, true), "a photo that does not say where its frame is matches by size alone");
        let _ = crate::sensor_maps::clear(body, false, true);
        assert_eq!(crate::sensor_maps::get(body).unwrap().dust_origin, None, "clearing the dust forgets its place");
        let r = analyse(&img, &ctx(there, 4), 50.0, true, true);
        assert_eq!((r.map, r.learnt), (MapUse::Used, true));
        assert_eq!(crate::sensor_maps::get(body).unwrap().dust_origin, there);
        // a photo whose file states a window that is not its frame's (or one that cannot be read) is no crop mode of the map's:
        // it neither uses the map nor adds to it, and says so; it gives a map without a place none
        let lost = |k: u64| PhotoContext { place: crate::sensor_maps::Place::Unplaced, ..ctx(None, k) };
        let before = crate::sensor_maps::get(body).unwrap();
        let r = analyse(&img, &lost(5), 50.0, true, true);
        assert_eq!((r.map, r.learnt, r.from_map), (MapUse::UnplacedFrame, false, 0));
        assert!(r.map.note().is_some_and(|n| n.contains("not known")));
        assert_eq!(crate::sensor_maps::get(body).unwrap(), before, "it was not added to");
        let _ = crate::sensor_maps::clear(body, false, true);
        let r = analyse(&img, &lost(6), 50.0, true, true);
        assert_eq!((r.map, r.learnt), (MapUse::UnplacedFrame, false), "a map that has no place is refused it as well");
        assert_eq!(crate::sensor_maps::get(body).unwrap().dust_origin, None, "and takes no place from it");
        let _ = crate::sensor_maps::clear(body, true, true);
    }

    /// A position that is not a number has no place on the photo or the sensor, in any direction, with or without a frame:
    /// no spot is made for it and nothing is learnt from it (a NaN used to be stored as a heal spot's point).
    #[test]
    fn a_position_that_is_not_a_number_has_no_place() {
        let framed = PhotoContext { frame: Some(Frame::new(400, 300, &lcc_develop::DevelopSettings::default(), false)), ..Default::default() };
        for ctx in [PhotoContext::default(), framed] {
            for bad in [(f64::NAN, 0.5), (0.5, f64::INFINITY)] {
                assert_eq!((ctx.to_spot(bad), ctx.to_sensor(bad), ctx.to_render(bad)), (None, None, None), "{bad:?}");
            }
            let img = Rgb32f::from_fn(40, 30, |_, _| [0.5; 3]);
            let auto = AutoSpot { kind: AutoSpotKind::Dust, confirmed: false, confidence: 0.9 };
            assert!(make_spot(&img, &ctx, f64::NAN, 0.5, 0.02, auto).is_none());
            assert!(make_spot(&img, &ctx, 0.5, 0.5, 0.02, auto).is_some(), "a place on the photo still gets its spot");
        }
    }

    /// The edits the coordinate tests run under: flips, a lens correction, a keystone, a turn, and some of them together.
    fn edits() -> [(&'static str, fn(&mut lcc_develop::DevelopSettings)); 6] {
        [
            ("flip h", |s| s.crop.flip_h = true),
            ("flip v", |s| s.crop.flip_v = true),
            ("lens distortion", |s| s.optics.distortion = 100.0),
            ("keystone and turn", |s| {
                s.geometry.vertical = 45.0;
                s.geometry.rotate = 6.0;
            }),
            ("quarter turn, flip h and distortion", |s| {
                s.orientation = Orientation::Rotate90;
                s.crop.flip_h = true;
                s.optics.distortion = -60.0;
            }),
            ("quarter turn and keystone", |s| {
                s.orientation = Orientation::Rotate270;
                s.geometry.vertical = -40.0;
            }),
        ]
    }

    /// A dark 400 x 300 source with a bright dot at `dot` (source pixels), and the centre of the dot in the render of `frame`
    /// (output pixels of the whole, uncropped photo, as the analysis sees it).
    fn render_dot(frame: &Frame, dot: (f64, f64)) -> (usize, usize, (f64, f64)) {
        let src = Rgb32f::from_fn(400, 300, |x, y| if (x as f64 + 0.5 - dot.0).hypot(y as f64 + 0.5 - dot.1) < 10.0 { [1.0; 3] } else { [0.1; 3] });
        let (nw, nh) = frame.native_size();
        let (w, h) = (nw.round() as usize, nh.round() as usize);
        let out = frame.sample(&src, w, h);
        let (mut n, mut sx, mut sy) = (0.0, 0.0, 0.0);
        for (i, p) in out.data.iter().enumerate() {
            // (the blank canvas past a correction is a light grey, 0.55)
            if p[0] > 0.8 {
                n += 1.0;
                sx += (i % w) as f64 + 0.5;
                sy += (i / w) as f64 + 0.5;
            }
        }
        assert!(n > 50.0, "the dot is in the render");
        (w, h, (sx / n, sy / n))
    }

    /// One dust shadow has one sensor position however the photo is turned, flipped or corrected: what the render shows
    /// at the shadow (through the render's own resampler) is the sensor position of the dot, with the file's orientation on
    /// top, and the position goes back to where the render shows it. (The flips were never undone and the corrections
    /// were taken for the sensor's own: a body's map learned mirrored or displaced positions that every later photo shared.)
    #[test]
    fn a_dust_shadow_has_one_sensor_position_however_the_render_is_flipped_turned_or_corrected() {
        let dot = (310.0, 70.0);
        for exif in [Orientation::Normal, Orientation::Rotate90, Orientation::FlipH] {
            let want = lcc_pipeline::geometry::photo_to_source(exif, Point::new(dot.0 / 400.0, dot.1 / 300.0));
            for (name, edit) in edits() {
                let mut s = lcc_develop::DevelopSettings::default();
                edit(&mut s);
                let frame = Frame::new(400, 300, &s, false);
                let (w, h, c) = render_dot(&frame, dot);
                let ctx = PhotoContext { exif, frame: Some(frame), ..Default::default() };
                let read = (c.0 / w as f64, c.1 / h as f64);
                let got = ctx.to_sensor(read).expect("placed");
                assert!((got.0 - want.x).abs() < 0.004 && (got.1 - want.y).abs() < 0.004, "{exif:?} {name}: sensor {got:?}, expected {want:?}");
                let back = ctx.to_render((want.x, want.y)).expect("placed");
                assert!(
                    (back.0 - read.0).abs() < 0.004 && (back.1 - read.1).abs() < 0.004,
                    "{exif:?} {name}: back at {back:?}, the render shows it at {read:?}"
                );
            }
        }
    }

    /// A spot is stored in the coordinates of the transformed image (the render without its flips), and so is its source
    /// offset: the step `choose` finds in the flipped render's pixels is turned round, so the render of the stored spot copies
    /// from the side it measured. A spot at the middle stays at the middle; one off it is mirrored back.
    #[test]
    fn a_made_spot_is_stored_unflipped_with_its_source_offset_turned_round() {
        let (w, h) = (200usize, 150usize);
        let blot = Rgb32f::from_fn(w, h, |x, y| {
            let d = ((x as f32 - 100.0).powi(2) + (y as f32 - 75.0).powi(2)).sqrt();
            if d < 5.0 {
                [0.0; 3]
            } else if ((x + y) / 4) % 2 == 0 {
                [0.2; 3]
            } else {
                [0.7; 3]
            }
        });
        let auto = AutoSpot { kind: AutoSpotKind::Dust, confirmed: false, confidence: 0.9 };
        let flipped = |h_: bool, v: bool| {
            let mut s = lcc_develop::DevelopSettings::default();
            s.crop.flip_h = h_;
            s.crop.flip_v = v;
            PhotoContext { frame: Some(Frame::new(w, h, &s, false)), ..Default::default() }
        };
        let plain = make_spot(&blot, &PhotoContext::default(), 0.5, 0.5, 6.0 / 200.0, auto).expect("placed");
        let o = plain.source_offset.expect("a Heal spot has a source");
        assert!(o.x.abs() > 1e-3 && o.y.abs() > 1e-3, "an offset in both directions: {o:?}");
        for (fh, fv) in [(true, false), (false, true), (true, true)] {
            let spot = make_spot(&blot, &flipped(fh, fv), 0.5, 0.5, 6.0 / 200.0, auto).expect("placed");
            let f = spot.source_offset.expect("a source");
            let (ex, ey) = (if fh { -o.x } else { o.x }, if fv { -o.y } else { o.y });
            assert!((f.x - ex).abs() < 1e-9 && (f.y - ey).abs() < 1e-9, "flip h {fh} v {fv}: {f:?} against ({ex}, {ey})");
            assert!((spot.points[0].x - 0.5).abs() < 1e-9 && (spot.points[0].y - 0.5).abs() < 1e-9);
        }
        // off the middle the position is mirrored back to where the shadow is on the unflipped picture
        let off = make_spot(&blot, &flipped(true, true), 0.3, 0.2, 6.0 / 200.0, auto).expect("placed");
        assert!((off.points[0].x - 0.7).abs() < 1e-9 && (off.points[0].y - 0.8).abs() < 1e-9, "{:?}", off.points);
    }

    /// The analysis sees the photo's geometry and none of its look: photos that differ only in tone, colour, effects,
    /// local edits and creative profile are measured on one render; the geometry, the white balance, the sensor repairs
    /// and the user's own spots are kept and the auto-dust spots are not.
    #[test]
    fn the_analysis_render_keeps_the_geometry_and_drops_the_look() {
        use lcc_develop::{DevelopSettings, Spot, SpotMode, Treatment};
        let mut base = DevelopSettings { orientation: Orientation::Rotate90, ..Default::default() };
        base.crop.flip_h = true;
        base.crop.geometry.rect = lcc_geom::Rect::new(0.1, 0.1, 0.6, 0.6);
        base.optics.distortion = 30.0;
        base.optics.lens_profile = true;
        base.geometry.vertical = 12.0;
        base.wb.temp = 4300.0;
        base.sensor.pixel_fix = 0.0;
        base.detail.nr_outliers = true;
        let user = Spot { mode: SpotMode::Heal, points: vec![Point::new(0.4, 0.4)], ..Default::default() };
        let auto = Spot { auto: Some(AutoSpot { kind: AutoSpotKind::Dust, confirmed: false, confidence: 0.9 }), ..user.clone() };
        base.spots = vec![user.clone(), auto];
        // the same photo with its look edited every way
        let mut edited = base.clone();
        edited.light.exposure = -1.3;
        edited.light.contrast = 80.0;
        edited.curve.highlights = -40.0;
        edited.treatment = Treatment::Bw;
        edited.color.saturation = -50.0;
        edited.grain.amount = 60.0;
        edited.detail.nr_luminance = 70.0;
        edited.detail.sharpen_amount = 90.0;
        edited.effects.dehaze = 40.0;
        edited.optics.vignetting = -60.0;
        edited.optics.defringe_purple_amount = 50.0;
        edited.vignette.amount = -40.0;
        edited.profile.id = "lc.vivid".into();
        edited.profile.base_curve = "base:Contrasty".into();
        edited.red_eye.push(Default::default());
        edited.masks.push(Default::default());
        edited.skin.amount = 80.0;
        let (a, b) = (analysis_settings(&base), analysis_settings(&edited));
        assert_eq!(a, b, "the look is not part of the analysis render");
        assert_eq!(a.orientation, Orientation::Rotate90);
        assert!(a.crop.flip_h && !a.crop.flip_v, "the flips stay (the positions are read off a flipped render)");
        assert_eq!((a.optics.distortion, a.optics.lens_profile, a.geometry.vertical), (30.0, true, 12.0));
        assert_eq!((a.wb.temp, a.sensor.pixel_fix, a.detail.nr_outliers), (4300.0, 0.0, true));
        assert_eq!(a.spots, vec![user], "the user's own spot stays, the auto-dust one does not");
        assert_eq!((a.optics.vignetting, a.optics.defringe_purple_amount), (0.0, 0.0));
        // Find Blemishes sees the same render, except that it keeps every spot (the dust healed is not a blemish)
        let (ba, bb) = (blemish_settings(&base), blemish_settings(&edited));
        assert_eq!(ba, bb, "the look is not part of the blemish render either");
        assert_eq!(ba.spots, base.spots, "all the photo's spots stay, auto-dust ones too");
        assert_eq!(lcc_develop::DevelopSettings { spots: a.spots.clone(), ..ba }, a, "the two renders differ in the spots only");
        // and the geometry is what the frame the analysis is drawn with is built from
        assert_eq!(
            Frame::new(400, 300, &a, false),
            Frame::new(400, 300, &DevelopSettings { crop: lcc_develop::Crop { geometry: Default::default(), ..base.crop }, ..base.clone() }, false)
        );
    }

    /// What `choose` returns matches what the render does with a spot: an Even Out spot carries no source (and the
    /// plan, which asks `reads_a_source`, does not pick one for it), a Heal carries the one it found (the plan has
    /// nothing left to pick). A soft dust shadow on a smooth gradient is the first, a hard black blot on a fine
    /// stripe pattern the second.
    #[test]
    fn a_made_spot_carries_a_source_exactly_when_its_mode_reads_one() {
        let (w, h) = (200usize, 150usize);
        let soft = Rgb32f::from_fn(w, h, |x, y| {
            let d2 = (x as f32 - 100.0).powi(2) + (y as f32 - 75.0).powi(2);
            let v = (0.3 + 0.001 * x as f32) * (1.0 - 0.08 * (-d2 / (2.0 * 36.0)).exp());
            [v; 3]
        });
        let flat = make_spot(
            &soft,
            &PhotoContext::default(),
            0.5,
            0.5,
            6.0 / 200.0,
            AutoSpot { kind: AutoSpotKind::Dust, confirmed: false, confidence: 0.9 },
        )
        .expect("placed");
        assert_eq!(flat.mode, SpotMode::Flat);
        assert!(flat.source_offset.is_none());
        assert!(!lcc_pipeline::spots::reads_a_source(&flat) && !lcc_pipeline::spots::needs_picked_source(&flat));
        let blot = Rgb32f::from_fn(w, h, |x, y| {
            let d = ((x as f32 - 100.0).powi(2) + (y as f32 - 75.0).powi(2)).sqrt();
            if d < 5.0 {
                [0.0; 3]
            } else if (x / 3) % 2 == 0 {
                [0.2; 3]
            } else {
                [0.7; 3]
            }
        });
        let heal = make_spot(
            &blot,
            &PhotoContext::default(),
            0.5,
            0.5,
            6.0 / 200.0,
            AutoSpot { kind: AutoSpotKind::Dust, confirmed: false, confidence: 0.9 },
        )
        .expect("placed");
        assert_eq!(heal.mode, SpotMode::Heal);
        assert!(heal.source_offset.is_some());
        assert!(lcc_pipeline::spots::reads_a_source(&heal) && !lcc_pipeline::spots::needs_picked_source(&heal));
    }
}
