use egui::{Color32, ColorImage, Pos2, Rect, TextureHandle, TextureOptions, pos2};
use lcc_geom::Point;
use lcc_pipeline::masks::{
    DAB_SPACING, DabWalk, accumulate, dab_alpha, lrc_dab_alpha, pressure_flow, pressure_radius, push_dabs_counted, push_pressures, walk_dabs,
};

const MAX_SIDE: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveParams {

    pub clip: Rect,

    pub scale: f32,

    pub r: f32,
    pub hard: f32,

    pub lrc: Option<(f32, f32)>,

    pub flow: f32,
    pub density: f32,

    pub color: [u8; 3],
    pub opacity: f32,
}

pub struct LiveStroke {
    params: LiveParams,
    w: usize,
    h: usize,
    alpha: Vec<f32>,

    placed: usize,

    emitted: usize,
    last: Option<Point>,

    walk: DabWalk,

    last_pressure: f32,

    dirty: Option<(usize, usize, usize, usize)>,
    texture: Option<TextureHandle>,
}

impl LiveStroke {
    fn new(params: LiveParams) -> LiveStroke {
        let scale = buffer_scale(params.clip, params.scale);
        let params = LiveParams { scale, ..params };
        let (w, h) = buffer_size(params.clip, scale);
        LiveStroke {
            params,
            w,
            h,
            alpha: vec![0.0; w * h],
            placed: 0,
            emitted: 0,
            last: None,
            walk: DabWalk::default(),
            last_pressure: 1.0,
            dirty: None,
            texture: None,
        }
    }

    pub fn coverage(&self, x: usize, y: usize) -> f32 {
        if x >= self.w {
            return 0.0;
        }
        y.checked_mul(self.w).and_then(|i| i.checked_add(x)).and_then(|i| self.alpha.get(i)).copied().unwrap_or(0.0)
    }

    pub fn size(&self) -> ([usize; 2], f32) {
        ([self.w, self.h], self.params.scale)
    }

    pub fn stamp(&mut self, points: &[Pos2], pressure: &[f32]) -> bool {
        let Some(new) = points.get(self.placed..) else { return false };
        if new.is_empty() {
            return false;
        }
        let LiveParams { clip, scale, r, hard, lrc, flow, density, .. } = self.params;
        let (r, hard) = ((r * scale) as f64, (hard * scale) as f64);
        let lrc = lrc.map(|(a, p)| ((a * scale) as f64, p as f64));
        let mut dabs = Vec::new();
        let mut pressures = Vec::new();
        let mut ts = Vec::new();
        let first = self.placed;
        for (k, q) in new.iter().enumerate() {
            let q = Point::new(((q.x - clip.left()) * scale) as f64, ((q.y - clip.top()) * scale) as f64);
            let before = dabs.len();
            let pq = pressure.get(first + k).or(pressure.last()).copied().unwrap_or(1.0);
            let from = if self.last.is_some() { self.last_pressure } else { pq };
            let taken = if lrc.is_some() {

                ts.clear();
                let taken = walk_dabs(&mut dabs, &mut self.emitted, &mut self.walk, q, DAB_SPACING * r, &mut ts);
                pressures.extend(ts.iter().map(|t| from + (pq - from) * *t as f32));
                taken
            } else {
                let taken = push_dabs_counted(&mut dabs, &mut self.emitted, self.last, q, r);
                if taken {
                    push_pressures(&mut pressures, dabs.len() - before, from, pq);
                }
                taken
            };
            if taken {
                self.last = Some(q);
                self.last_pressure = pq;
            }
        }
        self.placed = points.len();
        let base = (r, hard);
        for (d, p) in dabs.into_iter().zip(pressures) {
            if !(d.x.is_finite() && d.y.is_finite()) {
                continue;
            }
            let r = pressure_radius(base.0, p);
            let hard = if base.0 > 0.0 { base.1 * r / base.0 } else { base.1 };
            let flow = pressure_flow(flow, p);
            let x0 = (d.x - r).floor().clamp(0.0, self.w as f64) as usize;
            let x1 = (d.x + r).ceil().clamp(0.0, self.w as f64) as usize;
            let y0 = (d.y - r).floor().clamp(0.0, self.h as f64) as usize;
            let y1 = (d.y + r).ceil().clamp(0.0, self.h as f64) as usize;
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            for y in y0..y1 {
                let Some(row) = self.alpha.get_mut(y * self.w + x0..y * self.w + x1) else { continue };
                for (x, v) in (x0..x1).zip(row.iter_mut()) {
                    let dd = Point::new(x as f64 + 0.5, y as f64 + 0.5).dist(d);
                    if dd > r {
                        continue;
                    }
                    let a = match lrc {
                        Some((a, p)) => lrc_dab_alpha(dd, r, if base.0 > 0.0 { a * r / base.0 } else { a }, p),
                        None => dab_alpha(dd, r, hard),
                    };
                    *v = accumulate(*v, a, flow, density);
                }
            }
            self.dirty = Some(match self.dirty {
                Some((a, b, c, e)) => (a.min(x0), b.min(y0), c.max(x1), e.max(y1)),
                None => (x0, y0, x1, y1),
            });
        }
        true
    }

    fn pixel(&self, a: f32) -> Color32 {
        let [r, g, b] = self.params.color;
        let alpha = (a * self.params.opacity * 255.0).round().clamp(0.0, 255.0) as u8;
        Color32::from_rgba_unmultiplied(r, g, b, alpha)
    }

    fn region(&self, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> ColorImage {
        let mut px = Vec::with_capacity((x1 - x0) * (y1 - y0));
        for y in y0..y1 {
            for x in x0..x1 {
                px.push(self.pixel(self.coverage(x, y)));
            }
        }
        ColorImage::new([x1 - x0, y1 - y0], px)
    }

    fn upload(&mut self, ctx: &egui::Context) -> Option<&TextureHandle> {
        match (&mut self.texture, self.dirty.take()) {
            (None, _) => {
                let image = self.region((0, 0, self.w, self.h));
                self.texture = Some(ctx.load_texture("brush-live-stroke", image, TextureOptions::LINEAR));
            }
            (Some(_), Some(rect)) => {
                let image = self.region(rect);
                if let Some(t) = &mut self.texture {
                    t.set_partial([rect.0, rect.1], image, TextureOptions::LINEAR);
                }
            }
            (Some(_), None) => {}
        }
        self.texture.as_ref()
    }

    pub fn draw(&mut self, ctx: &egui::Context, painter: &egui::Painter) {
        let clip = self.params.clip;

        let (w, h, scale) = (self.w as f32, self.h as f32, self.params.scale);
        let rect = Rect::from_min_size(clip.min, egui::vec2(w / scale, h / scale));
        if let Some(t) = self.upload(ctx) {
            painter.image(t.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
    }
}

fn buffer_scale(clip: Rect, want: f32) -> f32 {
    let want = if want.is_finite() && want > 0.0 { want } else { 1.0 };
    let long = clip.width().max(clip.height());
    if long.is_finite() && long * want > MAX_SIDE as f32 { MAX_SIDE as f32 / long } else { want }
}

fn buffer_size(clip: Rect, scale: f32) -> (usize, usize) {
    let side = |v: f32| {
        let v = (v * scale).ceil();
        if v.is_finite() { (v.max(1.0) as usize).min(MAX_SIDE) } else { 1 }
    };
    (side(clip.width()), side(clip.height()))
}

pub fn paint(slot: &mut Option<LiveStroke>, ctx: &egui::Context, painter: &egui::Painter, params: LiveParams, points: &[Pos2], pressure: &[f32]) {
    let fresh = match slot {
        Some(s) => {

            let same = s.params == LiveParams { scale: buffer_scale(params.clip, params.scale), ..params };
            !same || points.len() < s.placed
        }
        None => true,
    };
    if fresh {
        *slot = Some(LiveStroke::new(params));
    }
    let Some(s) = slot else { return };
    s.stamp(points, pressure);
    s.draw(ctx, painter);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::vec2;

    fn params() -> LiveParams {
        LiveParams {
            clip: Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0)),
            scale: 1.0,
            r: 10.0,
            hard: 5.0,
            lrc: None,
            flow: 1.0,
            density: 1.0,
            color: [230, 30, 40],
            opacity: 0.5,
        }
    }

    #[test]
    fn a_fast_segment_is_painted_continuously() {
        let mut s = LiveStroke::new(params());
        s.stamp(&[pos2(20.0, 100.0)], &[]);
        s.stamp(&[pos2(20.0, 100.0), pos2(380.0, 100.0)], &[]);
        for x in 20..380 {
            assert!(s.coverage(x, 100) > 0.99, "a gap at x = {x}: {}", s.coverage(x, 100));
        }

        assert!(s.coverage(200, 104) > 0.99);
        assert!((0.01..0.99).contains(&s.coverage(200, 108)), "{}", s.coverage(200, 108));
        assert_eq!(s.coverage(200, 111), 0.0);
    }

    #[test]
    fn incremental_stamping_matches_painting_the_whole_path() {
        let pts = [pos2(30.0, 40.0), pos2(200.0, 150.0), pos2(210.0, 152.0), pos2(390.0, 20.0)];
        let mut once = LiveStroke::new(LiveParams { flow: 0.4, ..params() });
        once.stamp(&pts, &[]);
        let mut steps = LiveStroke::new(LiveParams { flow: 0.4, ..params() });
        for n in 1..=pts.len() {
            steps.stamp(&pts[..n], &[]);
        }
        assert_eq!(once.alpha, steps.alpha);
    }

    #[test]
    fn incremental_stamping_respects_the_whole_stroke_budget() {
        use lcc_pipeline::masks::MAX_STROKE_DABS;

        let pts = [pos2(20.0, 20.0), pos2(80.0, 20.0), pos2(200.0, 80.0), pos2(21.0, 20.0)];
        let pressure = [0.2, 0.4, 1.0, 0.9];
        let mut once = LiveStroke::new(LiveParams { flow: 0.4, ..params() });
        once.emitted = MAX_STROKE_DABS - 3;
        once.stamp(&pts, &pressure);
        let mut steps = LiveStroke::new(once.params);
        steps.emitted = MAX_STROKE_DABS - 3;
        for n in 1..=pts.len() {
            steps.stamp(&pts[..n], &pressure[..n]);
        }
        assert_eq!(once.alpha, steps.alpha);
        assert_eq!(once.emitted, MAX_STROKE_DABS);
        assert_eq!(steps.emitted, once.emitted);
        assert_eq!(once.last, Some(Point::new(80.0, 20.0)));
        assert_eq!(steps.last, once.last);
        assert_eq!(once.last_pressure, pressure[1]);
        assert_eq!(steps.last_pressure, once.last_pressure);
        assert!(once.coverage(80, 20) > 0.0);
        assert_eq!(once.coverage(200, 80), 0.0);
        let alpha = steps.alpha.clone();
        let more = [pts[0], pts[1], pts[2], pts[3], pos2(300.0, 100.0)];
        steps.stamp(&more, &[1.0; 5]);
        assert_eq!(steps.alpha, alpha, "later frames cannot paint or reconnect discarded samples");
        assert_eq!(steps.last, once.last);
        assert_eq!(steps.last_pressure, once.last_pressure);
        assert_eq!(steps.emitted, MAX_STROKE_DABS);
    }

    #[test]
    fn hostile_input_paints_nothing_and_does_not_panic() {
        let mut s = LiveStroke::new(params());
        s.stamp(&[pos2(f32::NAN, 3.0), pos2(f32::INFINITY, -1e30), pos2(-5000.0, 9000.0)], &[]);
        assert!(s.alpha.iter().all(|a| *a == 0.0));

        let big = LiveStroke::new(LiveParams { clip: Rect::from_min_size(Pos2::ZERO, vec2(1e6, 10.0)), scale: 2.0, ..params() });
        assert!(big.w <= MAX_SIDE && big.h >= 1);
    }

    #[test]
    fn pen_pressure_thins_and_fades_the_live_stroke() {
        let pts = [pos2(20.0, 100.0), pos2(380.0, 100.0)];
        let mut full = LiveStroke::new(params());
        full.stamp(&pts, &[]);
        let mut light = LiveStroke::new(params());
        light.stamp(&pts, &[0.2, 0.2]);
        let rows = |s: &LiveStroke| (0..s.h).filter(|y| s.coverage(200, *y) > 0.01).count();
        assert!(rows(&light) < rows(&full), "{} vs {}", rows(&light), rows(&full));
        assert!(light.coverage(200, 100) < full.coverage(200, 100));
        let mut odd = LiveStroke::new(params());
        odd.stamp(&pts, &[f32::NAN]);
        assert!(odd.alpha.iter().all(|v| v.is_finite()));
    }
}
