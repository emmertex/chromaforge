//! Pre- and post-processing for Google's MediaPipe vision models (Apache-2.0): BlazeFace (face
//! `face_landmarks_connections` (Copyright 2023 The MediaPipe Authors, Apache License 2.0; see NOTICE).

pub const BLAZEFACE_INPUT: usize = 128;
pub const MESH_INPUT: usize = 256;
pub const MESH_POINTS: usize = 478;
pub const SELFIE_INPUT: usize = 256;
pub const SELFIE_CLASSES: [&str; 6] = ["background", "hair", "body skin", "face skin", "clothes", "others"];

pub const LIPS_OUTER: [usize; 20] = [61, 146, 91, 181, 84, 17, 314, 405, 321, 375, 291, 409, 270, 269, 267, 0, 37, 39, 40, 185];
pub const LIPS_INNER: [usize; 20] = [78, 95, 88, 178, 87, 14, 317, 402, 318, 324, 308, 415, 310, 311, 312, 13, 82, 81, 80, 191];
pub const EYES: [[usize; 16]; 2] = [
    [33, 7, 163, 144, 145, 153, 154, 155, 133, 173, 157, 158, 159, 160, 161, 246],
    [263, 249, 390, 373, 374, 380, 381, 382, 362, 398, 384, 385, 386, 387, 388, 466],
];
pub const BROWS: [([usize; 5], [usize; 5]); 2] =
    [([70, 63, 105, 66, 107], [46, 53, 52, 65, 55]), ([300, 293, 334, 296, 336], [276, 283, 282, 295, 285])];
pub const IRISES: [(usize, [usize; 4]); 2] = [(468, [469, 470, 471, 472]), (473, [474, 475, 476, 477])];
pub const FACE_OVAL: [usize; 36] = [
    10, 338, 297, 332, 284, 251, 389, 356, 454, 323, 361, 288, 397, 365, 379, 378, 400, 377, 152, 148, 176, 149, 150, 136, 172, 58, 132, 93, 234,
    127, 162, 21, 54, 103, 67, 109,
];

#[derive(Clone, Debug, PartialEq)]
pub struct Detection {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub score: f32,
    pub keypoints: [[f32; 2]; 6],
}

impl Detection {
    pub fn width(&self) -> f32 {
        self.x1 - self.x0
    }
    pub fn height(&self) -> f32 {
        self.y1 - self.y0
    }
    pub fn center(&self) -> [f32; 2] {
        [(self.x0 + self.x1) / 2.0, (self.y0 + self.y1) / 2.0]
    }

    pub fn from_window(&self, ox: f32, oy: f32, side: f32) -> Detection {
        let m = |p: [f32; 2]| [ox + p[0] * side, oy + p[1] * side];
        Detection {
            x0: ox + self.x0 * side,
            y0: oy + self.y0 * side,
            x1: ox + self.x1 * side,
            y1: oy + self.y1 * side,
            score: self.score,
            keypoints: self.keypoints.map(m),
        }
    }

    fn iou(&self, o: &Detection) -> f32 {
        let iw = (self.x1.min(o.x1) - self.x0.max(o.x0)).max(0.0);
        let ih = (self.y1.min(o.y1) - self.y0.max(o.y0)).max(0.0);
        let inter = iw * ih;
        let a = self.width().max(0.0) * self.height().max(0.0) + o.width().max(0.0) * o.height().max(0.0) - inter;
        if a > 0.0 { inter / a } else { 0.0 }
    }

    /// How much two boxes overlap, as a fraction of the smaller one (what [`merge_windows`] compares).
    pub fn overlap(&self, o: &Detection) -> f32 {
        let iw = (self.x1.min(o.x1) - self.x0.max(o.x0)).max(0.0);
        let ih = (self.y1.min(o.y1) - self.y0.max(o.y0)).max(0.0);
        let small = (self.width() * self.height()).min(o.width() * o.height());
        if small > 0.0 { iw * ih / small } else { 0.0 }
    }
}

pub fn landmarks_match_detection(d: &Detection, lm: &[[f32; 2]]) -> bool {
    if lm.len() != MESH_POINTS || !lm.iter().flatten().all(|v| v.is_finite()) {
        return false;
    }
    let mut b = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    for i in FACE_OVAL {
        let p = lm[i];
        b = [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])];
    }
    let [cx, cy] = d.center();
    let size = d.width().max(d.height());
    let mesh_size = (b[2] - b[0]).max(b[3] - b[1]);
    size.is_finite()
        && size > 0.0
        && ((b[0] + b[2]) * 0.5 - cx).abs() <= d.width() * 0.5
        && ((b[1] + b[3]) * 0.5 - cy).abs() <= d.height() * 0.5
        && mesh_size >= size * 0.4
        && mesh_size <= size * 2.0
}

/// The anchors [`decode_blazeface`] and [`decode_far`] read.
pub const BLAZEFACE_ANCHORS: usize = 896;
pub const FAR_ANCHORS: usize = (FAR_INPUT / 4) * (FAR_INPUT / 4);
/// The values a BlazeFace regressor gives for each anchor: a box and six keypoints.
const BOX_VALUES: usize = 16;

fn values(shapes: &[Vec<usize>], output: usize) -> Option<usize> {
    shapes.get(output)?.iter().try_fold(1usize, |a, &d| a.checked_mul(d))
}

/// Whether a detector with these output shapes gives what is read for `anchors` anchors: the regressors, then a score
/// for each. The decoding stops at the end of the shorter one, so a model that gives less would report no face where
/// there should be an error.
pub fn detector_outputs_fit(shapes: &[Vec<usize>], anchors: usize) -> bool {
    values(shapes, 0) == anchors.checked_mul(BOX_VALUES) && values(shapes, 1) == Some(anchors)
}

/// Whether a landmark model with these output shapes gives [`MESH_POINTS`] points of three values and a presence score.
pub fn mesh_outputs_fit(shapes: &[Vec<usize>]) -> bool {
    values(shapes, 0) == Some(MESH_POINTS * 3) && values(shapes, 1).is_some_and(|n| n > 0)
}

pub fn blazeface_anchors() -> Vec<[f32; 2]> {
    let mut out = Vec::with_capacity(BLAZEFACE_ANCHORS);
    for (grid, per) in [(16usize, 2usize), (8, 6)] {
        for y in 0..grid {
            for x in 0..grid {
                for _ in 0..per {
                    out.push([(x as f32 + 0.5) / grid as f32, (y as f32 + 0.5) / grid as f32]);
                }
            }
        }
    }
    out
}

fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x.clamp(-80.0, 80.0)).exp())
}

pub fn decode_blazeface(regressors: &[f32], scores: &[f32], min_score: f32) -> Vec<Detection> {
    decode_with(regressors, scores, &blazeface_anchors(), BLAZEFACE_INPUT, min_score)
}

pub const FAR_INPUT: usize = 192;

pub fn far_anchors() -> Vec<[f32; 2]> {
    let g = FAR_INPUT / 4;
    (0..g * g).map(|i| [((i % g) as f32 + 0.5) / g as f32, ((i / g) as f32 + 0.5) / g as f32]).collect()
}

pub fn decode_far(regressors: &[f32], scores: &[f32], min_score: f32) -> Vec<Detection> {
    decode_with(regressors, scores, &far_anchors(), FAR_INPUT, min_score)
}

fn decode_with(regressors: &[f32], scores: &[f32], anchors: &[[f32; 2]], input: usize, min_score: f32) -> Vec<Detection> {
    let s = input as f32;
    let mut raw = Vec::new();
    for (i, a) in anchors.iter().enumerate() {
        let (Some(logit), Some(r)) = (scores.get(i), regressors.get(i * 16..i * 16 + 16)) else { break };
        let score = sigmoid(*logit);
        if score.is_nan() || score < min_score {
            continue;
        }
        let (cx, cy, w, h) = (r[0] / s + a[0], r[1] / s + a[1], r[2] / s, r[3] / s);
        let (x0, y0, x1, y1) = (cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0);
        // only a box with a positive, finite area can be compared with the others (NaN fails every comparison)
        if !(x1 > x0 && y1 > y0 && ((x1 - x0) * (y1 - y0)).is_finite()) {
            continue;
        }
        let mut keypoints = [[0f32; 2]; 6];
        for (k, kp) in keypoints.iter_mut().enumerate() {
            *kp = [r[4 + 2 * k] / s + a[0], r[5 + 2 * k] / s + a[1]];
        }
        raw.push(Detection { x0, y0, x1, y1, score, keypoints });
    }
    weighted_nms(raw, 0.3)
}

fn weighted_nms(mut dets: Vec<Detection>, iou: f32) -> Vec<Detection> {
    dets.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut out = Vec::new();
    while !dets.is_empty() {
        // taken out first, so that every round shortens the list whatever its overlap with itself works out to
        let best = dets.remove(0);
        let (mut cluster, rest): (Vec<Detection>, Vec<Detection>) = dets.into_iter().partition(|d| d.iou(&best) > iou);
        dets = rest;
        cluster.insert(0, best.clone());
        let total: f32 = cluster.iter().map(|d| d.score).sum();
        if total <= 0.0 {
            out.push(best);
            continue;
        }
        let avg = |f: &dyn Fn(&Detection) -> f32| cluster.iter().map(|d| f(d) * d.score).sum::<f32>() / total;
        let mut keypoints = [[0f32; 2]; 6];
        for (k, kp) in keypoints.iter_mut().enumerate() {
            *kp = [avg(&|d| d.keypoints[k][0]), avg(&|d| d.keypoints[k][1])];
        }
        out.push(Detection { x0: avg(&|d| d.x0), y0: avg(&|d| d.y0), x1: avg(&|d| d.x1), y1: avg(&|d| d.y1), score: best.score, keypoints });
    }
    out
}

pub fn merge_windows(mut dets: Vec<Detection>, thr: f32) -> Vec<Detection> {
    dets.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut keep: Vec<Detection> = Vec::new();
    for d in dets {
        if keep.iter().all(|k| k.overlap(&d) <= thr) {
            keep.push(d);
        }
    }
    keep
}

pub fn face_windows(w: usize, h: usize) -> Vec<(usize, usize, usize)> {
    let long = w.max(h);
    let mut out = vec![(0, 0, long)];
    // 45 % of the shorter edge, but never under a 24th of the longer one: on a strip (a panorama, a film strip) the
    // first alone makes thousands of tiles, each of them an input held in memory
    let side = (w.min(h).saturating_mul(45) / 100).max(long / 24).max(1);
    let step = (side / 2).max(1);
    let starts = |len: usize| {
        let mut v: Vec<usize> = (0..).map(|i| i * step).take_while(|s| s + side < len).collect();
        v.push(len.saturating_sub(side));
        v.dedup();
        v
    };
    for y in starts(h) {
        for x in starts(w) {
            out.push((x, y, side));
        }
    }
    out
}

pub fn box_resize(rgb: &[u8], w: usize, h: usize, ow: usize, oh: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(ow * oh * 3);
    if w == 0 || h == 0 || ow == 0 || oh == 0 {
        return out;
    }
    let (sx, sy) = (w as f32 / ow as f32, h as f32 / oh as f32);
    let span = |i: usize, s: f32, len: usize| {
        let a = ((i as f32 * s) as usize).min(len - 1);
        let b = (((i + 1) as f32 * s) as usize).clamp(a + 1, len);
        a..b
    };
    for y in 0..oh {
        let ys = span(y, sy, h);
        for x in 0..ow {
            let xs = span(x, sx, w);
            let mut acc = [0u32; 3];
            let mut n = 0u32;
            for yy in ys.clone() {
                for p in rgb.get((yy * w + xs.start) * 3..(yy * w + xs.end) * 3).unwrap_or(&[]).as_chunks::<3>().0 {
                    acc[0] += u32::from(p[0]);
                    acc[1] += u32::from(p[1]);
                    acc[2] += u32::from(p[2]);
                    n += 1;
                }
            }
            let n = n.max(1);
            out.extend(acc.map(|v| (v / n) as u8));
        }
    }
    out
}

pub type Affine = [f32; 6];

pub fn mesh_crop(det: &Detection) -> Affine {
    let [rx, ry] = det.keypoints[0];
    let [lx, ly] = det.keypoints[1];
    mesh_crop_with(det.center(), (ly - ry).atan2(lx - rx), 1.5 * det.width().max(det.height()).max(1.0))
}

pub fn mesh_crop_retries(det: &Detection) -> [Affine; 3] {
    let side = det.width().max(det.height()).max(1.0);
    let [rx, ry] = det.keypoints[0];
    let [lx, ly] = det.keypoints[1];
    let angle = (ly - ry).atan2(lx - rx);
    let pts = &det.keypoints[..4];
    let c = [pts.iter().map(|p| p[0]).sum::<f32>() / 4.0, pts.iter().map(|p| p[1]).sum::<f32>() / 4.0];
    let c = if c.iter().all(|v| v.is_finite()) { c } else { det.center() };
    [mesh_crop_with(det.center(), angle, 0.8 * side), mesh_crop_with(det.center(), angle, 1.1 * side), mesh_crop_with(c, 0.0, 1.7 * side)]
}

pub fn mesh_crop_from_landmarks(lm: &[[f32; 2]]) -> Option<Affine> {
    let pts: Vec<[f32; 2]> = lm.iter().copied().filter(|p| p.iter().all(|v| v.is_finite())).collect();
    if pts.len() < MESH_POINTS {
        return None;
    }
    let b = bbox(&pts, 0.0);
    let (bw, bh) = (b[2] - b[0], b[3] - b[1]);
    if !(bw > 1.0 && bh > 1.0) {
        return None;
    }
    let (r, l) = (*lm.get(33)?, *lm.get(263)?);
    Some(mesh_crop_with([(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0], (l[1] - r[1]).atan2(l[0] - r[0]), 1.5 * bw.max(bh)))
}

pub fn mesh_crop_with([cx, cy]: [f32; 2], angle: f32, side: f32) -> Affine {
    let angle = if angle.is_finite() { angle } else { 0.0 };
    let side = if side.is_finite() { side.max(1.0) } else { 1.0 };
    let s = MESH_INPUT as f32 / side;
    let (sin, cos) = (-angle).sin_cos();
    let (a, b, d, e) = (s * cos, -s * sin, s * sin, s * cos);
    let half = MESH_INPUT as f32 / 2.0;
    [a, b, half - (a * cx + b * cy), d, e, half - (d * cx + e * cy)]
}

pub fn invert(m: &Affine) -> Option<Affine> {
    let [a, b, c, d, e, f] = *m;
    let det = a * e - b * d;
    if det.abs() < 1e-12 || !det.is_finite() {
        return None;
    }
    let (ia, ib, id, ie) = (e / det, -b / det, -d / det, a / det);
    Some([ia, ib, -(ia * c + ib * f), id, ie, -(id * c + ie * f)])
}

pub fn warp(rgb: &[u8], w: usize, h: usize, m: &Affine, out: usize, lo: f32, hi: f32) -> Vec<f32> {
    let mut v = vec![lo; out * out * 3];
    let Some(inv) = invert(m) else { return v };
    let px = |x: isize, y: isize, c: usize| -> f32 {
        if x < 0 || y < 0 || x as usize >= w || y as usize >= h {
            return 0.0;
        }
        f32::from(rgb.get((y as usize * w + x as usize) * 3 + c).copied().unwrap_or(0))
    };
    let scale = (hi - lo) / 255.0;
    for oy in 0..out {
        for ox in 0..out {
            let (fx, fy) = (ox as f32 + 0.5, oy as f32 + 0.5);
            let sx = inv[0] * fx + inv[1] * fy + inv[2] - 0.5;
            let sy = inv[3] * fx + inv[4] * fy + inv[5] - 0.5;
            if !(sx.is_finite() && sy.is_finite()) {
                continue;
            }
            let (x0, y0) = (sx.floor(), sy.floor());
            let (tx, ty) = (sx - x0, sy - y0);
            let (x0, y0) = (x0 as isize, y0 as isize);
            for c in 0..3 {
                let top = px(x0, y0, c) * (1.0 - tx) + px(x0 + 1, y0, c) * tx;
                let bot = px(x0, y0 + 1, c) * (1.0 - tx) + px(x0 + 1, y0 + 1, c) * tx;
                if let Some(d) = v.get_mut((oy * out + ox) * 3 + c) {
                    *d = lo + (top * (1.0 - ty) + bot * ty) * scale;
                }
            }
        }
    }
    v
}

pub fn window(rgb: &[u8], w: usize, h: usize, (x, y, side): (usize, usize, usize), out: usize) -> Vec<f32> {
    let s = out as f32 / side.max(1) as f32;
    let m: Affine = [s, 0.0, -(x as f32) * s, 0.0, s, -(y as f32) * s];
    warp(rgb, w, h, &m, out, -1.0, 1.0)
}

pub fn landmarks_to_photo(raw: &[f32], m: &Affine) -> Option<Vec<[f32; 2]>> {
    let inv = invert(m)?;
    let pts: Vec<[f32; 2]> = raw
        .as_chunks::<3>()
        .0
        .iter()
        .take(MESH_POINTS)
        .map(|p| [inv[0] * p[0] + inv[1] * p[1] + inv[2], inv[3] * p[0] + inv[4] * p[1] + inv[5]])
        .collect();
    (pts.len() == MESH_POINTS && pts.iter().all(|p| p[0].is_finite() && p[1].is_finite())).then_some(pts)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FacePart {
    Brows,
    Sclera,
    Iris,
    Lips,
    Teeth,
}

impl FacePart {
    pub fn parse(name: &str) -> Option<FacePart> {
        let n = name.to_ascii_lowercase();
        if n.contains("brow") {
            Some(FacePart::Brows)
        } else if n.contains("sclera") || n == "eyes" || n == "eye whites" {
            Some(FacePart::Sclera)
        } else if n.contains("iris") || n.contains("pupil") {
            Some(FacePart::Iris)
        } else if n.contains("lip") {
            Some(FacePart::Lips)
        } else if n.contains("teeth") || n.contains("tooth") {
            Some(FacePart::Teeth)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Grid {
    pub side: usize,
    pub rect: [f64; 4],
    pub w: usize,
    pub h: usize,
}

impl Grid {
    pub fn centre(&self, i: usize, j: usize) -> [f32; 2] {
        self.photo(i, j, 0.5, 0.5)
    }

    fn photo(&self, i: usize, j: usize, sx: f32, sy: f32) -> [f32; 2] {
        let u = (i as f64 + f64::from(sx)) / self.side as f64;
        let v = (j as f64 + f64::from(sy)) / self.side as f64;
        let x = (self.rect[0] + u * (self.rect[2] - self.rect[0])) * self.w as f64;
        let y = (self.rect[1] + v * (self.rect[3] - self.rect[1])) * self.h as f64;
        [x as f32, y as f32]
    }

    fn cells(&self, bb: [f32; 4]) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
        let (rw, rh) = ((self.rect[2] - self.rect[0]) * self.w as f64, (self.rect[3] - self.rect[1]) * self.h as f64);
        if !(rw > 0.0 && rh > 0.0) || bb.iter().any(|v| !v.is_finite()) {
            return (0..0, 0..0);
        }
        let s = self.side as f64;
        let col = |x: f32| ((f64::from(x) - self.rect[0] * self.w as f64) / rw * s).clamp(0.0, s);
        let row = |y: f32| ((f64::from(y) - self.rect[1] * self.h as f64) / rh * s).clamp(0.0, s);
        (col(bb[0]).floor() as usize..col(bb[2]).ceil() as usize, row(bb[1]).floor() as usize..row(bb[3]).ceil() as usize)
    }
}

fn bbox(pts: &[[f32; 2]], m: f32) -> [f32; 4] {
    pts.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| [b[0].min(p[0] - m), b[1].min(p[1] - m), b[2].max(p[0] + m), b[3].max(p[1] + m)])
}

fn inside(poly: &[[f32; 2]], p: [f32; 2]) -> bool {
    let mut c = false;
    let n = poly.len();
    for i in 0..n {
        let (a, b) = (poly[i], poly[(i + n - 1) % n]);
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
            c = !c;
        }
    }
    c
}

fn coverage(grid: &Grid, cov: &mut [f32], bb: [f32; 4], f: impl Fn([f32; 2]) -> bool) {
    const N: usize = 4;
    let (cols, rows) = grid.cells(bb);
    for j in rows {
        for i in cols.clone() {
            let mut hit = 0;
            for sy in 0..N {
                for sx in 0..N {
                    if f(grid.photo(i, j, (sx as f32 + 0.5) / N as f32, (sy as f32 + 0.5) / N as f32)) {
                        hit += 1;
                    }
                }
            }
            if let Some(c) = cov.get_mut(j * grid.side + i) {
                *c = c.max(hit as f32 / (N * N) as f32);
            }
        }
    }
}

fn points(lm: &[[f32; 2]], idx: &[usize]) -> Vec<[f32; 2]> {
    idx.iter().filter_map(|i| lm.get(*i).copied()).collect()
}

fn iris(lm: &[[f32; 2]], e: usize) -> Option<([f32; 2], f32)> {
    let (c, rim) = IRISES.get(e)?;
    let c = *lm.get(*c)?;
    let r = rim.iter().filter_map(|i| lm.get(*i)).map(|p| ((p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2)).sqrt()).sum::<f32>() / 4.0;
    Some((c, r))
}

pub fn rasterize(grid: &Grid, cov: &mut [f32], lm: &[[f32; 2]], part: FacePart, rgb: &[u8]) {
    if lm.len() < MESH_POINTS {
        return;
    }
    match part {
        FacePart::Brows => {
            for (upper, lower) in BROWS {
                let mut poly = points(lm, &upper);
                poly.extend(points(lm, &lower).into_iter().rev());
                coverage(grid, cov, bbox(&poly, 1.0), |p| inside(&poly, p));
            }
        }
        FacePart::Sclera | FacePart::Iris => {
            for (e, eye) in EYES.iter().enumerate() {
                let poly = points(lm, eye);
                let Some((c, r)) = iris(lm, e) else { continue };
                let in_iris = |p: [f32; 2]| (p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2) <= r * r;
                let bb = bbox(&poly, 1.0);
                match part {
                    FacePart::Iris => coverage(grid, cov, bb, |p| in_iris(p) && inside(&poly, p)),
                    _ => coverage(grid, cov, bb, |p| inside(&poly, p) && !in_iris(p)),
                }
            }
        }
        FacePart::Lips => {
            let (outer, inner) = (points(lm, &LIPS_OUTER), points(lm, &LIPS_INNER));
            coverage(grid, cov, bbox(&outer, 1.0), |p| inside(&outer, p) && !inside(&inner, p));
        }
        FacePart::Teeth => {
            let inner = points(lm, &LIPS_INNER);
            let (w, h) = (grid.w, grid.h);
            let sample = |p: [f32; 2]| -> Option<(f32, f32)> {
                let (x, y) = (p[0].round(), p[1].round());
                if x < 0.0 || y < 0.0 || x >= w as f32 || y >= h as f32 {
                    return None;
                }
                let i = (y as usize * w + x as usize) * 3;
                let px = rgb.get(i..i + 3)?;
                let (r, g, b) = (f32::from(px[0]), f32::from(px[1]), f32::from(px[2]));
                let max = r.max(g).max(b);
                let min = r.min(g).min(b);
                Some((0.299 * r + 0.587 * g + 0.114 * b, if max > 0.0 { (max - min) / max } else { 0.0 }))
            };
            let (mut lum, mut n) = (0f32, 0f32);
            let (x0, x1) = inner.iter().fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p[0]), b.max(p[0])));
            let (y0, y1) = inner.iter().fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p[1]), b.max(p[1])));
            if !(x1 > x0 && y1 > y0) {
                return;
            }
            let step = ((x1 - x0).max(y1 - y0) / 24.0).max(1.0);
            let mut y = y0;
            while y <= y1 {
                let mut x = x0;
                while x <= x1 {
                    if inside(&inner, [x, y])
                        && let Some((l, _)) = sample([x, y])
                    {
                        lum += l;
                        n += 1.0;
                    }
                    x += step;
                }
                y += step;
            }
            if n < 1.0 {
                return;
            }
            let mean = lum / n;
            coverage(grid, cov, bbox(&inner, 1.0), |p| inside(&inner, p) && sample(p).is_some_and(|(l, s)| l > mean.max(70.0) && s < 0.45));
        }
    }
}

fn grown(poly: &[[f32; 2]], sx: f32, sy: f32) -> Vec<[f32; 2]> {
    let n = poly.len().max(1) as f32;
    let c = poly.iter().fold([0f32; 2], |a, p| [a[0] + p[0] / n, a[1] + p[1] / n]);
    poly.iter().map(|p| [c[0] + (p[0] - c[0]) * sx, c[1] + (p[1] - c[1]) * sy]).collect()
}

fn eye_ellipse(lm: &[[f32; 2]], eye: &[usize; 16]) -> Option<([f32; 2], [f32; 2], f32, f32)> {
    let (a, b) = (*lm.get(eye[0])?, *lm.get(eye[8])?);
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let w = dx.hypot(dy);
    if !(w.is_finite() && w > 0.5) {
        return None;
    }
    let ax = [dx / w, dy / w];
    let pts = points(lm, eye);
    let n = pts.len().max(1) as f32;
    let c = pts.iter().fold([0f32; 2], |s, p| [s[0] + p[0] / n, s[1] + p[1] / n]);
    let across = pts.iter().map(|p| -(p[0] - c[0]) * ax[1] + (p[1] - c[1]) * ax[0]).fold((0f32, 0f32), |(lo, hi), v| (lo.min(v), hi.max(v)));
    let open = across.1 - across.0;
    let semi_b = (0.8 * open).max(0.3 * w);
    (c.iter().all(|v| v.is_finite()) && semi_b.is_finite()).then_some((c, ax, 0.62 * w, semi_b))
}

fn brow_band(upper: &[[f32; 2]], lower: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let len = upper.windows(2).map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1])).sum::<f32>();
    let mut top = Vec::new();
    let mut bottom = Vec::new();
    for (u, l) in upper.iter().zip(lower) {
        let m = [(u[0] + l[0]) / 2.0, (u[1] + l[1]) / 2.0];
        let (nx, ny) = (u[0] - l[0], u[1] - l[1]);
        let d = nx.hypot(ny);
        let half = (0.5 * d * 1.4).max(0.1 * len);
        let n = if d > 1e-3 { [nx / d, ny / d] } else { [0.0, -1.0] };
        top.push([m[0] + n[0] * half, m[1] + n[1] * half]);
        bottom.push([m[0] - n[0] * half, m[1] - n[1] * half]);
    }
    let mut poly = grown(&top, 1.08, 1.0);
    poly.extend(grown(&bottom, 1.08, 1.0).into_iter().rev());
    poly
}

const FOREHEAD: [usize; 3] = [151, 108, 337];
const OVAL_TOP: usize = 10;
const CHIN: usize = 152;

fn colour_stats(rgb: &[u8], w: usize, h: usize, pts: &[[f32; 2]], r: f32) -> Option<([f32; 3], [f32; 3])> {
    let mut v = Vec::new();
    for c in pts {
        let step = (r / 3.0).max(1.0);
        let mut y = c[1] - r;
        while y <= c[1] + r {
            let mut x = c[0] - r;
            while x <= c[0] + r {
                if let Some(o) = opponent_at(rgb, w, h, [x, y]) {
                    v.push(o);
                }
                x += step;
            }
            y += step;
        }
    }
    if v.len() < 6 {
        return None;
    }
    let n = v.len() as f32;
    let mean = v.iter().fold([0f32; 3], |m, o| [m[0] + o[0] / n, m[1] + o[1] / n, m[2] + o[2] / n]);
    let var = v
        .iter()
        .fold([0f32; 3], |m, o| [m[0] + (o[0] - mean[0]).powi(2) / n, m[1] + (o[1] - mean[1]).powi(2) / n, m[2] + (o[2] - mean[2]).powi(2) / n]);
    Some((mean, var.map(f32::sqrt)))
}

fn opponent_at(rgb: &[u8], w: usize, h: usize, p: [f32; 2]) -> Option<[f32; 3]> {
    let (cx, cy) = (p[0].round() as isize, p[1].round() as isize);
    if !(p[0].is_finite() && p[1].is_finite()) || cx < 1 || cy < 1 || cx + 1 >= w as isize || cy + 1 >= h as isize {
        return None;
    }
    let mut s = [0f32; 3];
    for dy in -1..=1isize {
        for dx in -1..=1isize {
            let i = ((cy + dy) as usize * w + (cx + dx) as usize) * 3;
            let px = rgb.get(i..i + 3)?;
            for (a, b) in s.iter_mut().zip(px) {
                *a += f32::from(*b) / (255.0 * 9.0);
            }
        }
    }
    Some([(s[0] + s[1] + s[2]) / 3.0, s[0] - s[1], (s[0] + s[1]) / 2.0 - s[2]])
}

pub fn forehead(grid: &Grid, skin: &mut [f32], lm: &[[f32; 2]], rgb: &[u8], hair: impl Fn(f32, f32) -> f32) {
    if lm.len() < MESH_POINTS || grid.w == 0 || grid.h == 0 {
        return;
    }
    let (Some(top), Some(chin)) = (lm.get(OVAL_TOP).copied(), lm.get(CHIN).copied()) else { return };
    let (ux, uy) = (top[0] - chin[0], top[1] - chin[1]);
    let face_h = ux.hypot(uy);
    if !(face_h.is_finite() && face_h > 4.0) {
        return;
    }
    let up = [ux / face_h, uy / face_h];
    let height = |p: [f32; 2]| (p[0] - chin[0]) * up[0] + (p[1] - chin[1]) * up[1];
    let brow = BROWS.iter().flat_map(|(u, _)| u.iter()).filter_map(|i| lm.get(*i)).map(|p| height(*p)).fold(f32::MIN, f32::max);
    if !brow.is_finite() {
        return;
    }
    let oval: Vec<[f32; 2]> = points(lm, &FACE_OVAL)
        .into_iter()
        .map(|p| {
            let t = ((height(p) - brow) / (face_h - brow).max(1.0)).clamp(0.0, 1.0);
            let k = 0.2 * face_h * t;
            [p[0] + up[0] * k, p[1] + up[1] * k]
        })
        .collect();
    let Some((mean, spread)) = colour_stats(rgb, grid.w, grid.h, &points(lm, &FOREHEAD), (face_h * 0.03).max(1.5)) else { return };
    let tol = [spread[0].max(0.05) * 3.0, spread[1].max(0.02) * 3.0, spread[2].max(0.02) * 3.0];
    let (gw, gh) = (grid.w as f32, grid.h as f32);
    let like = |p: [f32; 2]| -> f32 {
        if height(p) < brow || !inside(&oval, p) {
            return 0.0;
        }
        let Some(o) = opponent_at(rgb, grid.w, grid.h, p) else { return 0.0 };
        let d: f32 = (0..3).map(|i| ((o[i] - mean[i]) / tol[i]).powi(2)).sum();
        let sim = (1.0 - d).clamp(0.0, 1.0);
        sim * (1.0 - 1.5 * hair(p[0] / gw, p[1] / gh)).clamp(0.0, 1.0)
    };
    let bb = bbox(&oval, 1.0);
    let (cols, rows) = grid.cells(bb);
    for j in rows {
        for i in cols.clone() {
            let v = like(grid.centre(i, j));
            if let Some(c) = skin.get_mut(j * grid.side + i) {
                *c = c.max(v);
            }
        }
    }
}

fn luma_texture(rgb: &[u8], w: usize, h: usize, p: [f32; 2]) -> Option<(f32, f32)> {
    let (cx, cy) = (p[0].round() as isize, p[1].round() as isize);
    if cx < 2 || cy < 2 || cx + 2 >= w as isize || cy + 2 >= h as isize {
        return None;
    }
    let (mut sum, mut sq, mut centre) = (0f32, 0f32, 0f32);
    for dy in -2..=2isize {
        for dx in -2..=2isize {
            let i = ((cy + dy) as usize * w + (cx + dx) as usize) * 3;
            let px = rgb.get(i..i + 3)?;
            let l = 0.299 * f32::from(px[0]) + 0.587 * f32::from(px[1]) + 0.114 * f32::from(px[2]);
            sum += l;
            sq += l * l;
            if dx == 0 && dy == 0 {
                centre = l;
            }
        }
    }
    let mean = sum / 25.0;
    Some((centre, (sq / 25.0 - mean * mean).max(0.0).sqrt()))
}

const CHEEKS: [usize; 2] = [205, 425];
const SUBNASALE: usize = 2;

pub fn feature_holes(grid: &Grid, holes: &mut [f32], lm: &[[f32; 2]], rgb: &[u8]) {
    if lm.len() < MESH_POINTS {
        return;
    }
    for eye in &EYES {
        let poly = grown(&points(lm, eye), 1.18, 1.6);
        coverage(grid, holes, bbox(&poly, 1.0), |p| inside(&poly, p));
        if let Some((c, ax, a, b)) = eye_ellipse(lm, eye) {
            let r = a.max(b);
            coverage(grid, holes, [c[0] - r - 1.0, c[1] - r - 1.0, c[0] + r + 1.0, c[1] + r + 1.0], |p| {
                let (dx, dy) = (p[0] - c[0], p[1] - c[1]);
                let (x, y) = (dx * ax[0] + dy * ax[1], -dx * ax[1] + dy * ax[0]);
                (x / a).powi(2) + (y / b).powi(2) <= 1.0
            });
        }
    }
    for (upper, lower) in BROWS {
        let poly = brow_band(&points(lm, &upper), &points(lm, &lower));
        coverage(grid, holes, bbox(&poly, 1.0), |p| inside(&poly, p));
    }
    let mouth = grown(&points(lm, &LIPS_OUTER), 1.06, 1.1);
    coverage(grid, holes, bbox(&mouth, 1.0), |p| inside(&mouth, p));
    let (w, h) = (grid.w, grid.h);
    let oval = points(lm, &FACE_OVAL);
    let face_w = bbox(&oval, 0.0);
    let r = ((face_w[2] - face_w[0]) * 0.06).max(2.0);
    let mut cheek = Vec::new();
    for c in CHEEKS {
        let Some(c) = lm.get(c) else { continue };
        let mut y = c[1] - r;
        while y <= c[1] + r {
            let mut x = c[0] - r;
            while x <= c[0] + r {
                if let Some(v) = luma_texture(rgb, w, h, [x, y]) {
                    cheek.push(v);
                }
                x += (r / 4.0).max(1.0);
            }
            y += (r / 4.0).max(1.0);
        }
    }
    if cheek.len() < 8 {
        return;
    }
    let n = cheek.len() as f32;
    let mean = cheek.iter().map(|v| v.0).sum::<f32>() / n;
    let spread = (cheek.iter().map(|v| (v.0 - mean).powi(2)).sum::<f32>() / n).sqrt();
    let texture = cheek.iter().map(|v| v.1).sum::<f32>() / n;
    let Some(top) = lm.get(SUBNASALE).map(|p| p[1]) else { return };
    let start = top + 0.3 * r;
    let mut lower = bbox(&oval, 1.0);
    lower[1] = lower[1].max(start);
    let hair = |p: [f32; 2]| {
        p[1] >= start
            && inside(&oval, p)
            && luma_texture(rgb, w, h, p).is_some_and(|(l, t)| l < mean - (2.0 * spread).max(25.0) && t > (2.5 * texture).max(6.0))
    };
    coverage(grid, holes, lower, hair);
}

pub fn soften(grid: &[f32], side: usize) -> Vec<f32> {
    let mut out = grid.to_vec();
    if side < 3 || grid.len() < side * side {
        return out;
    }
    for j in 0..side {
        for i in 0..side {
            let (mut sum, mut n) = (0f32, 0f32);
            for y in j.saturating_sub(1)..=(j + 1).min(side - 1) {
                for x in i.saturating_sub(1)..=(i + 1).min(side - 1) {
                    if let Some(v) = grid.get(y * side + x) {
                        sum += v;
                        n += 1.0;
                    }
                }
            }
            if let Some(o) = out.get_mut(j * side + i) {
                *o = sum / n.max(1.0);
            }
        }
    }
    out
}

pub fn coverage_to_logits(cov: &[f32]) -> Vec<f32> {
    cov.iter()
        .map(|p| {
            let p = p.clamp(1e-4, 1.0 - 1e-4);
            (p / (1.0 - p)).ln()
        })
        .collect()
}

pub fn selfie_softmax(logits: &[f32]) -> Vec<f32> {
    let mut out = logits.to_vec();
    for px in out.as_chunks_mut::<6>().0 {
        let m = px.iter().copied().fold(f32::MIN, f32::max);
        let mut sum = 0.0;
        for v in px.iter_mut() {
            *v = (*v - m).exp();
            sum += *v;
        }
        if sum > 0.0 {
            px.iter_mut().for_each(|v| *v /= sum);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesh_confirmation_cannot_jump_to_a_neighbour() {
        let d = Detection { x0: 100.0, y0: 100.0, x1: 200.0, y1: 200.0, score: 0.9, keypoints: [[0.0; 2]; 6] };
        let mut lm = vec![[150.0, 150.0]; MESH_POINTS];
        for (k, i) in FACE_OVAL.iter().enumerate() {
            let a = k as f32 * std::f32::consts::TAU / FACE_OVAL.len() as f32;
            lm[*i] = [150.0 + 45.0 * a.cos(), 150.0 + 60.0 * a.sin()];
        }
        assert!(landmarks_match_detection(&d, &lm));
        let moved: Vec<_> = lm.iter().map(|p| [p[0] + 100.0, p[1]]).collect();
        assert!(!landmarks_match_detection(&d, &moved));
        assert!(!landmarks_match_detection(&d, &lm[..10]));
        assert!(!landmarks_match_detection(&d, &vec![[150.0; 2]; MESH_POINTS]));
        lm[0][0] = f32::NAN;
        assert!(!landmarks_match_detection(&d, &lm));
    }

    #[test]
    fn anchors_and_decoding() {
        let a = blazeface_anchors();
        assert_eq!(a.len(), 896);
        assert_eq!(a[0], [1.0 / 32.0, 1.0 / 32.0]);
        assert_eq!(a[512], [1.0 / 16.0, 1.0 / 16.0]);
        let mut reg = vec![0f32; 896 * 16];
        let mut cls = vec![-10f32; 896];
        for (i, score) in [(100usize, 5.0f32), (101, 3.0)] {
            cls[i] = score;
            reg[i * 16 + 2] = 32.0;
            reg[i * 16 + 3] = 32.0;
        }
        let d = decode_blazeface(&reg, &cls, 0.5);
        assert_eq!(d.len(), 1, "duplicates merge");
        assert!((d[0].width() - 0.25).abs() < 1e-5 && d[0].score > 0.99);
        assert!(decode_blazeface(&reg[..10], &cls, 0.5).is_empty());
        let mut nan = reg.clone();
        nan[100 * 16 + 2] = f32::NAN;
        nan[101 * 16 + 2] = f32::NAN;
        assert!(decode_blazeface(&nan, &cls, 0.5).is_empty());
    }

    #[test]
    fn windows_cover_the_photo() {
        let ws = face_windows(1600, 1067);
        assert_eq!(ws[0], (0, 0, 1600));
        let side = 1067 * 45 / 100;
        assert!(ws[1..].iter().all(|(x, y, s)| *s == side && x + s <= 1600 && y + s <= 1067));
        assert!(ws.iter().any(|(x, _, s)| x + s == 1600) && ws.iter().any(|(_, y, s)| y + s == 1067));
        assert!(!face_windows(1, 1).is_empty());
    }

    #[test]
    fn crop_maps_round_trip_and_level_the_eyes() {
        let det = Detection {
            x0: 100.0,
            y0: 100.0,
            x1: 200.0,
            y1: 200.0,
            score: 1.0,
            keypoints: [[120.0, 120.0], [180.0, 140.0], [150.0; 2], [150.0; 2], [0.0; 2], [0.0; 2]],
        };
        let m = mesh_crop(&det);
        let inv = invert(&m).unwrap();
        let ap = |m: &Affine, p: [f32; 2]| [m[0] * p[0] + m[1] * p[1] + m[2], m[3] * p[0] + m[4] * p[1] + m[5]];
        let c = ap(&m, [150.0, 150.0]);
        assert!((c[0] - 128.0).abs() < 1e-3 && (c[1] - 128.0).abs() < 1e-3, "centre to centre: {c:?}");
        let (r, l) = (ap(&m, [120.0, 120.0]), ap(&m, [180.0, 140.0]));
        assert!((r[1] - l[1]).abs() < 1e-3, "eyes level: {r:?} {l:?}");
        let back = ap(&inv, ap(&m, [133.0, 177.0]));
        assert!((back[0] - 133.0).abs() < 1e-3 && (back[1] - 177.0).abs() < 1e-3);
        assert!(invert(&[0.0; 6]).is_none());
    }

    #[test]
    fn crops_from_landmarks_and_retries() {
        let mut lm = vec![[150.0f32, 150.0]; MESH_POINTS];
        lm[0] = [100.0, 120.0];
        lm[1] = [200.0, 180.0];
        lm[33] = [120.0, 130.0];
        lm[263] = [180.0, 130.0];
        let m = mesh_crop_from_landmarks(&lm).unwrap();
        let ap = |p: [f32; 2]| [m[0] * p[0] + m[1] * p[1] + m[2], m[3] * p[0] + m[4] * p[1] + m[5]];
        let c = ap([150.0, 150.0]);
        assert!((c[0] - 128.0).abs() < 1e-3 && (c[1] - 128.0).abs() < 1e-3, "{c:?}");
        let (a, b) = (ap([100.0, 150.0]), ap([200.0, 150.0]));
        assert!(((b[0] - a[0]) - 256.0 / 1.5).abs() < 1e-2, "{a:?} {b:?}");
        assert!(mesh_crop_from_landmarks(&lm[..10]).is_none());
        assert!(mesh_crop_from_landmarks(&vec![[f32::NAN, 0.0]; MESH_POINTS]).is_none());
        assert!(mesh_crop_from_landmarks(&vec![[5.0, 5.0]; MESH_POINTS]).is_none());
        let det = Detection { x0: 100.0, y0: 100.0, x1: 200.0, y1: 200.0, score: 1.0, keypoints: [[f32::NAN, 0.0]; 6] };
        for m in mesh_crop_retries(&det) {
            assert!(m.iter().all(|v| v.is_finite()) && invert(&m).is_some());
        }
    }

    #[test]
    fn parts_rasterize_inside_their_landmarks() {
        let mut lm = vec![[500.0f32, 500.0]; MESH_POINTS];
        let ring = |idx: &[usize], cx: f32, cy: f32, r: f32, lm: &mut Vec<[f32; 2]>| {
            for (k, i) in idx.iter().enumerate() {
                let a = k as f32 / idx.len() as f32 * std::f32::consts::TAU;
                lm[*i] = [cx + r * a.cos(), cy + r * a.sin()];
            }
        };
        ring(&LIPS_OUTER, 500.0, 600.0, 60.0, &mut lm);
        ring(&LIPS_INNER, 500.0, 600.0, 30.0, &mut lm);
        let grid = Grid { side: 100, rect: [0.0, 0.0, 1.0, 1.0], w: 1000, h: 1000 };
        let mut cov = vec![0f32; 100 * 100];
        rasterize(&grid, &mut cov, &lm, FacePart::Lips, &[]);
        let at = |x: usize, y: usize| cov[y / 10 * 100 + x / 10];
        assert!(at(500, 555) > 0.9, "on the lips");
        assert!(at(500, 600) < 0.1, "the mouth opening is not lips");
        assert!(at(200, 200) == 0.0);
        let rgb: Vec<u8> = (0..1000 * 1000)
            .flat_map(|i| if ((i % 1000) as f32 - 500.0).hypot((i / 1000) as f32 - 600.0) < 30.0 { [240, 240, 235] } else { [60, 40, 30] })
            .collect();
        let mut teeth = vec![0f32; 100 * 100];
        rasterize(&grid, &mut teeth, &lm, FacePart::Teeth, &rgb);
        assert!(teeth[60 * 100 + 50] > 0.9 && teeth[55 * 100 + 50] < 0.1);
        let mut none = vec![0f32; 100];
        rasterize(&Grid { side: 10, ..grid }, &mut none, &lm[..10], FacePart::Brows, &[]);
        assert!(none.iter().all(|v| *v == 0.0));
        assert_eq!(FacePart::parse("Iris and Pupil"), Some(FacePart::Iris));
        assert_eq!(FacePart::parse("Eye Sclera"), Some(FacePart::Sclera));
        assert_eq!(FacePart::parse("Hair"), None);
    }

    #[test]
    fn softmax_sums_to_one() {
        let p = selfie_softmax(&[1.0, 2.0, 3.0, 0.0, -1.0, 5.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert!((p[..6].iter().sum::<f32>() - 1.0).abs() < 1e-5 && (p[6..].iter().sum::<f32>() - 1.0).abs() < 1e-5);
        assert!(p[5] > p[2]);
    }

    fn boxed(x0: f32, y0: f32, x1: f32, y1: f32, score: f32) -> Detection {
        Detection { x0, y0, x1, y1, score, keypoints: [[0.0; 2]; 6] }
    }

    #[test]
    fn a_box_with_no_overlap_with_itself_does_not_stop_the_suppression() {
        let dets = vec![boxed(1.0, 0.0, 1.0, 1.0, 0.9), boxed(0.0, 0.0, 1.0, 1.0, 0.8)];
        assert_eq!(lcc_testkit::within(2, || weighted_nms(dets, 0.3).len()), Ok(2));
    }

    #[test]
    fn a_box_without_a_finite_area_is_not_a_face() {
        // anchor 100 with a 32 x 32 box, one of its regressors overwritten
        let decode = |at: usize, v: f32| {
            let mut reg = vec![0f32; 896 * 16];
            let mut cls = vec![-10f32; 896];
            cls[100] = 5.0;
            reg[100 * 16 + 2] = 32.0;
            reg[100 * 16 + 3] = 32.0;
            reg[100 * 16 + at] = v;
            lcc_testkit::within(2, move || decode_blazeface(&reg, &cls, 0.5).len())
        };
        assert_eq!(decode(4, 1.0), Ok(1), "a keypoint offset changes no box");
        for (at, v, what) in [
            (0, f32::NAN, "centre x is NaN"),
            (1, f32::NAN, "centre y is NaN"),
            (0, f32::INFINITY, "centre x is infinite"),
            (1, f32::NEG_INFINITY, "centre y is infinite"),
            (0, 1e30, "the width is lost in the rounding of a far centre"),
            (2, f32::INFINITY, "width is infinite"),
            (2, -32.0, "width is negative"),
            (3, 0.0, "height is zero"),
        ] {
            assert_eq!(decode(at, v), Ok(0), "{what}");
        }
        let mut huge = vec![0f32; 896 * 16];
        let mut cls = vec![-10f32; 896];
        (cls[0], huge[2], huge[3]) = (5.0, 1e27, 1e27);
        assert!(decode_blazeface(&huge, &cls, 0.5).is_empty(), "an area that overflows");
    }

    #[test]
    fn a_strip_is_not_cut_into_thousands_of_windows() {
        for (w, h) in [(2048, 8), (8, 2048), (60_000, 100), (4000, 1)] {
            let ws = face_windows(w, h);
            assert!(ws.len() <= 200, "{w}x{h}: {} windows", ws.len());
            // the long edge is still covered from end to end, with no gap
            let along = |t: &(usize, usize, usize)| if w > h { t.0 } else { t.1 };
            let mut starts: Vec<usize> = ws[1..].iter().map(along).collect();
            starts.sort_unstable();
            starts.dedup();
            let side = ws[1].2;
            assert_eq!(starts.first(), Some(&0), "{w}x{h}");
            assert!(starts.windows(2).all(|p| p[1] - p[0] <= side), "{w}x{h}: {starts:?}");
            assert!(starts.last().unwrap() + side >= w.max(h), "{w}x{h}");
        }
        // a photo and a 10:1 panorama keep tiles of 45 % of the shorter edge; past about 11:1 the longer edge decides
        assert_eq!(face_windows(4000, 3000)[1].2, 1350);
        assert_eq!(face_windows(2000, 200)[1].2, 90);
        assert_eq!(face_windows(2160, 200)[1].2, 90);
        assert_eq!(face_windows(2400, 200)[1].2, 100);
    }

    /// Anchor 0 and anchor 1 sit at the same place: regressors for the two, with scores, everything else silent.
    fn two_anchors(first: [f32; 4], second: [f32; 4], logits: [f32; 2]) -> (Vec<f32>, Vec<f32>) {
        let mut reg = vec![0f32; 896 * 16];
        let mut cls = vec![-10f32; 896];
        reg[..4].copy_from_slice(&first);
        reg[16..20].copy_from_slice(&second);
        cls[..2].copy_from_slice(&logits);
        (reg, cls)
    }

    #[test]
    fn a_score_at_the_minimum_is_kept() {
        // a logit of 0 is a score of exactly one half
        let (reg, cls) = two_anchors([0.0, 0.0, 32.0, 32.0], [0.0; 4], [0.0, -10.0]);
        assert_eq!(decode_blazeface(&reg, &cls, 0.5).len(), 1);
        assert_eq!(decode_blazeface(&reg, &cls, 0.5f32.next_down()).len(), 1);
        assert!(decode_blazeface(&reg, &cls, 0.5f32.next_up()).is_empty());
    }

    #[test]
    fn detections_merge_only_above_an_iou_of_three_tenths() {
        // two boxes 13 wide and 10 high, `shift` apart, in input pixels
        let faces = |shift: f32| {
            let (reg, cls) = two_anchors([0.0, 0.0, 13.0, 10.0], [shift, 0.0, 13.0, 10.0], [5.0, 3.0]);
            decode_blazeface(&reg, &cls, 0.5).len()
        };
        assert_eq!(faces(7.0), 2, "an IoU of 6 / 20 is not above 0.3");
        assert_eq!(faces(7.5), 2);
        assert_eq!(faces(6.5), 1, "an IoU of a third");
    }

    #[test]
    fn windows_merge_only_above_the_threshold() {
        let kept = |x: f32| merge_windows(vec![boxed(x, 0.0, x + 10.0, 10.0, 0.7), boxed(0.0, 0.0, 10.0, 10.0, 0.9)], 0.3);
        assert_eq!(kept(7.0).len(), 2, "3 of the 10 columns shared is the threshold itself");
        assert_eq!(kept(7.5).len(), 2);
        let one = kept(6.5);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].score, 0.9, "the higher score stays");
        // the overlap is a share of the smaller box: a small box inside a large one is the same face
        assert_eq!(merge_windows(vec![boxed(0.0, 0.0, 100.0, 100.0, 0.9), boxed(10.0, 10.0, 20.0, 20.0, 0.8)], 0.3).len(), 1);
    }

    #[test]
    fn full_range_anchors_and_decoding() {
        let a = far_anchors();
        assert_eq!(a.len(), 2304);
        assert_eq!((a[0], a[1]), ([0.5 / 48.0, 0.5 / 48.0], [1.5 / 48.0, 0.5 / 48.0]));
        assert_eq!((a[48], a[2303]), ([0.5 / 48.0, 1.5 / 48.0], [47.5 / 48.0, 47.5 / 48.0]));
        let mut reg = vec![0f32; 2304 * 16];
        let mut cls = vec![-10f32; 2304];
        cls[49] = 5.0;
        reg[49 * 16..49 * 16 + 5].copy_from_slice(&[19.2, -9.6, 48.0, 96.0, 19.2]);
        let found = decode_far(&reg, &cls, 0.5);
        assert_eq!(found.len(), 1);
        let d = &found[0];
        let close = |a: f32, b: f32| (a - b).abs() < 1e-5;
        let at = 1.5 / 48.0;
        let [cx, cy] = d.center();
        assert!(close(cx, at + 0.1) && close(cy, at - 0.05) && close(d.width(), 0.25) && close(d.height(), 0.5), "{d:?}");
        assert!(close(d.keypoints[0][0], at + 0.1) && close(d.keypoints[0][1], at), "{d:?}");
    }

    #[test]
    fn box_resizing_averages_and_gives_nothing_for_an_empty_size() {
        let rgb = [0, 10, 20, 100, 110, 120, 200, 210, 220, 40, 50, 60];
        assert_eq!(box_resize(&rgb, 4, 1, 2, 1), vec![50, 60, 70, 120, 130, 140]);
        for (w, h, ow, oh) in [(0, 1, 2, 1), (4, 0, 2, 1), (4, 1, 0, 1), (4, 1, 2, 0)] {
            assert!(box_resize(&rgb, w, h, ow, oh).is_empty(), "{w}x{h} to {ow}x{oh}");
        }
    }

    #[test]
    fn mesh_size_and_centre_limits_are_inclusive() {
        let d = boxed(100.0, 100.0, 200.0, 200.0, 0.9);
        // a face oval with a `w` x `h` bounding box around (cx, cy)
        let matches = |cx: f32, cy: f32, w: f32, h: f32| {
            let mut lm = vec![[cx, cy]; MESH_POINTS];
            for (k, i) in FACE_OVAL.iter().enumerate() {
                let x = if k % 2 == 0 { -w / 2.0 } else { w / 2.0 };
                let y = if (k / 2) % 2 == 0 { -h / 2.0 } else { h / 2.0 };
                lm[*i] = [cx + x, cy + y];
            }
            landmarks_match_detection(&d, &lm)
        };
        // from 0.4 to 2 times the face box, by the longer side of the mesh
        assert!(matches(150.0, 150.0, 40.0, 20.0) && matches(150.0, 150.0, 20.0, 40.0));
        assert!(!matches(150.0, 150.0, 39.9, 20.0));
        assert!(matches(150.0, 150.0, 200.0, 100.0) && matches(150.0, 150.0, 100.0, 200.0));
        assert!(!matches(150.0, 150.0, 200.1, 100.0));
        // the mesh's centre within half a box of the face's centre, on each axis
        for (x, y) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
            assert!(matches(150.0 + x * 50.0, 150.0 + y * 50.0, 80.0, 80.0), "{x} {y}");
            assert!(!matches(150.0 + x * 50.1, 150.0 + y * 50.1, 80.0, 80.0), "{x} {y}");
        }
    }
}
