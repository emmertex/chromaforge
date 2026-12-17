//! The raw samples of a series with their colours: what the gains and the reconstruction read.
//!
//! [`Mosaics`] keeps the frames' raw mosaics (the sample vectors of the decoded frames, moved in, not copied) and the
//! geometry of the active area. A sample is read by active-area site `(x, y)`; the colour follows from the Bayer layout.

use super::series::GreenSeries;
use lcc_raw::{Cfa, RawData, RawImage};

/// Samples by frame and active-area site.
pub trait Samples: Sync {
    /// Colour (0 red, 1 green, 2 blue) and raw value of frame `k` at site `(x, y)`; `None` outside the active area or
    /// for a missing frame.
    fn sample(&self, k: usize, x: i64, y: i64) -> Option<(u8, f32)>;
    fn frame_count(&self) -> usize;
    /// Active area (sites).
    fn size(&self) -> (usize, usize);
    fn black(&self) -> f64;
    fn white(&self) -> f64;
}

#[derive(Debug, Clone)]
pub struct Mosaics {
    frames: Vec<Vec<u16>>,
    stride: usize,
    height: usize,
    x_origin: usize,
    y_origin: usize,
    aw: usize,
    ah: usize,
    /// Colour at `(x & 1, y & 1)` of the active area, index `(y & 1) * 2 + (x & 1)`.
    table: [u8; 4],
    black: f64,
    white: f64,
    crop: [usize; 4],
    /// The first frame's colour filter layout, which every later frame must share (`None` for [`Mosaics::from_parts`],
    /// which is given its colour table directly).
    cfa: Option<Cfa>,
}

impl Mosaics {
    /// Geometry from the first frame of a series (its samples are not taken). `Err` for anything but a 16-bit Bayer
    /// mosaic with one black level and a valid active area (the same limits as PR A's placement).
    pub fn new(first: &RawImage) -> Result<Mosaics, String> {
        let a = first.active_area;
        if first.cpp != 1 || first.cfa.as_ref().is_none_or(|c| !c.is_bayer()) || !matches!(first.data, RawData::U16(_)) {
            return Err("pixel shift needs raw frames with a Bayer mosaic of 16-bit samples".into());
        }
        if a.width == 0 || a.height == 0 || a.x.saturating_add(a.width) > first.width || a.y.saturating_add(a.height) > first.height {
            return Err("the raw frames have no valid active area".into());
        }
        let b = &first.black;
        if !b.delta_h.is_empty() || !b.delta_v.is_empty() || b.values.windows(2).any(|v| v[0] != v[1]) {
            return Err("the black level of these frames varies by position".into());
        }
        let cfa = first.cfa.as_ref().ok_or("no colour filter array")?;
        let mut table = [1u8; 4];
        for (i, t) in table.iter_mut().enumerate() {
            *t = cfa.color_at(a.x + (i & 1), a.y + (i >> 1));
        }
        let c = first.crop.default_crop(a.width, a.height, 1);
        let crop = [c.x, c.y, c.width, c.height];
        Ok(Mosaics {
            frames: Vec::new(),
            stride: first.width,
            height: first.height,
            x_origin: a.x,
            y_origin: a.y,
            aw: a.width,
            ah: a.height,
            table,
            black: f64::from(b.mean()),
            white: f64::from(first.white.first().copied().unwrap_or(16383.0)),
            crop,
            cfa: first.cfa.clone(),
        })
    }

    /// Takes the samples of a frame (moved, not copied); `Err` if it does not match the first frame: size and active
    /// area, black and white levels, colour filter layout (the same rules as the plain merge's `Merger::add_frame`, so
    /// the two paths agree on what a valid series is: a frame of another layout would be read with the first frame's
    /// colour table).
    pub fn push(&mut self, frame: RawImage) -> Result<(), String> {
        let a = frame.active_area;
        if (frame.width, frame.height) != (self.stride, self.height)
            || (a.x, a.y, a.width, a.height) != (self.x_origin, self.y_origin, self.aw, self.ah)
        {
            return Err("a frame has a different size from the first".into());
        }
        if f64::from(frame.black.mean()) != self.black || f64::from(frame.white.first().copied().unwrap_or(16383.0)) != self.white {
            return Err("a frame has different black or white levels from the first".into());
        }
        if frame.cpp != 1 || frame.cfa.as_ref().is_none_or(|c| !c.is_bayer()) {
            return Err("pixel shift needs raw frames with a Bayer mosaic of 16-bit samples".into());
        }
        if self.cfa.is_some() && self.cfa != frame.cfa {
            return Err("a frame has a different colour filter layout from the first".into());
        }
        let RawData::U16(d) = frame.data else { return Err("pixel shift needs 16-bit mosaic frames".into()) };
        if d.len() < self.stride.saturating_mul(self.height) {
            return Err("a frame holds fewer samples than its size says".into());
        }
        if self.frames.len() >= super::series::MAX_FRAMES {
            return Err("too many frames".into());
        }
        self.frames.push(d);
        Ok(())
    }

    /// A mosaic set from plain parts (for tests and tools): `stride` samples per row, the active area at
    /// `(x_origin, y_origin)`, colours by `table`.
    #[allow(clippy::too_many_arguments)]
    pub fn from_parts(
        frames: Vec<Vec<u16>>,
        stride: usize,
        height: usize,
        x_origin: usize,
        y_origin: usize,
        aw: usize,
        ah: usize,
        table: [u8; 4],
        black: f64,
        white: f64,
    ) -> Result<Mosaics, String> {
        if x_origin.checked_add(aw).is_none_or(|x| x > stride) || y_origin.checked_add(ah).is_none_or(|y| y > height) || aw == 0 || ah == 0 {
            return Err("active area outside the mosaic".into());
        }
        if frames.iter().any(|f| f.len() < stride * height) || frames.len() > super::series::MAX_FRAMES {
            return Err("frames do not fit the mosaic".into());
        }
        Ok(Mosaics { frames, stride, height, x_origin, y_origin, aw, ah, table, black, white, crop: [0, 0, aw, ah], cfa: None })
    }

    /// The frames' default crop in active-area sites: `[x, y, width, height]`.
    pub fn crop(&self) -> [usize; 4] {
        self.crop
    }

    /// Parity of `x + y` at green sites of the active area.
    pub fn green_parity(&self) -> usize {
        (0..4).find(|&i| self.table[i] == 1).map_or(0, |i| ((i & 1) + (i >> 1)) & 1)
    }

    /// Raw row index of the first active-area row.
    pub fn row_origin(&self) -> usize {
        self.y_origin
    }

    /// The green series of these frames (the half-width layout of [`GreenSeries`]).
    pub fn green_series(&self, noise: (f64, f64)) -> Result<GreenSeries, String> {
        let mut s = GreenSeries::new(self.aw, self.ah, self.y_origin, self.green_parity(), self.black, self.white, noise)?;
        for f in &self.frames {
            s.push_mosaic(f, self.stride, self.x_origin, self.y_origin)?;
        }
        Ok(s)
    }
}

impl Samples for Mosaics {
    #[inline]
    fn sample(&self, k: usize, x: i64, y: i64) -> Option<(u8, f32)> {
        if x < 0 || y < 0 || x >= self.aw as i64 || y >= self.ah as i64 {
            return None;
        }
        let c = self.table[((y & 1) * 2 + (x & 1)) as usize];
        let v = *self.frames.get(k)?.get((self.y_origin + y as usize) * self.stride + self.x_origin + x as usize)?;
        Some((c, f32::from(v)))
    }
    fn frame_count(&self) -> usize {
        self.frames.len()
    }
    fn size(&self) -> (usize, usize) {
        (self.aw, self.ah)
    }
    fn black(&self) -> f64 {
        self.black
    }
    fn white(&self) -> f64 {
        self.white
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(gpar_table: [u8; 4]) -> Mosaics {
        let f = |k: usize| (0..12 * 8).map(|i| (i + 1000 * k) as u16).collect::<Vec<u16>>();
        Mosaics::from_parts(vec![f(0), f(1)], 12, 8, 2, 1, 8, 6, gpar_table, 100.0, 4000.0).unwrap()
    }

    #[test]
    fn samples_are_read_by_active_area_site_with_their_colour() {
        let m = parts([0, 1, 1, 2]); // RGGB
        assert_eq!(m.frame_count(), 2);
        assert_eq!(m.size(), (8, 6));
        assert_eq!(m.sample(0, 0, 0), Some((0, (12 + 2) as f32)));
        assert_eq!(m.sample(1, 1, 0), Some((1, (1000 + 12 + 3) as f32)));
        assert_eq!(m.sample(0, 1, 1), Some((2, (2 * 12 + 3) as f32)));
        assert_eq!(m.green_parity(), 1);
        assert_eq!(parts([1, 0, 2, 1]).green_parity(), 0, "GRBG: green at (0, 0)");
        for (x, y) in [(-1, 0), (0, -1), (8, 0), (0, 6), (i64::MAX, 0)] {
            assert_eq!(m.sample(0, x, y), None);
        }
        assert_eq!(m.sample(2, 0, 0), None, "missing frame");
    }

    #[test]
    fn the_green_series_holds_the_green_sites_of_every_frame() {
        let m = parts([0, 1, 1, 2]);
        let g = m.green_series((0.3, 0.0)).unwrap();
        assert_eq!((g.aw, g.ah, g.ay, g.gpar, g.frame_count()), (8, 6, 1, 1, 2));
        for k in 0..2 {
            for y in 0..6i64 {
                for x in 0..8i64 {
                    match (m.sample(k, x, y), g.g(k, x, y)) {
                        (Some((1, v)), Some(w)) => assert_eq!(f64::from(v), w),
                        (Some((c, _)), None) => assert_ne!(c, 1),
                        other => panic!("({x}, {y}) frame {k}: {other:?}"),
                    }
                }
            }
        }
    }

    #[test]
    fn bad_geometry_is_refused() {
        assert!(Mosaics::from_parts(vec![], 4, 4, 2, 0, 4, 4, [0, 1, 1, 2], 0.0, 1.0).is_err(), "area past the row");
        assert!(Mosaics::from_parts(vec![vec![0; 3]], 4, 4, 0, 0, 4, 4, [0, 1, 1, 2], 0.0, 1.0).is_err(), "short frame");
        assert!(Mosaics::from_parts(vec![], 4, 4, 0, 0, 0, 4, [0, 1, 1, 2], 0.0, 1.0).is_err(), "empty area");
    }

    // ---- Mosaics::new and push on raw frames: what a series must share ----

    use lcc_geom::Orientation;
    use lcc_raw::{BlackLevel, ColorData, RawFormat, Rect};

    const RW: usize = 16;
    const RH: usize = 12;

    fn raw(layout: &str) -> RawImage {
        RawImage {
            format: RawFormat::Nef,
            width: RW,
            height: RH,
            cpp: 1,
            data: RawData::U16((0..RW * RH).map(|i| (i % 4000) as u16).collect()),
            cfa: Cfa::bayer(layout),
            bits: 14,
            black: BlackLevel::uniform(1008.0),
            white: vec![16383.0],
            active_area: Rect::new(0, 0, RW, RH),
            crop: Rect::new(0, 0, RW, RH),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: Default::default(),
            metadata: Default::default(),
            lens_metadata: Default::default(),
        }
    }

    fn series_of(first: &RawImage) -> Mosaics {
        let mut m = Mosaics::new(first).expect("a plain Bayer frame");
        m.push(first.clone()).expect("the first frame itself");
        m
    }

    /// The default crop of the mosaics is the first frame's as `RawImage::develop_crop` takes it: a crop one pixel wide or
    /// high, or an empty one, is none and the whole active area stands; two pixels is a crop.
    #[test]
    fn a_one_pixel_crop_is_the_whole_area_and_a_two_pixel_one_is_kept() {
        for (crop, want) in [
            (Rect::new(2, 1, 1, 9), [0, 0, RW, RH]),
            (Rect::new(2, 1, 12, 1), [0, 0, RW, RH]),
            (Rect::new(2, 1, 2, 9), [2, 1, 2, 9]),
            (Rect::new(2, 1, 12, 2), [2, 1, 12, 2]),
            (Rect::new(2, 1, 0, 9), [0, 0, RW, RH]),
            (Rect::new(2, 1, 12, 0), [0, 0, RW, RH]),
            (Rect::new(0, 0, 0, 0), [0, 0, RW, RH]),
        ] {
            let first = RawImage { crop, ..raw("RGGB") };
            assert_eq!(series_of(&first).crop(), want, "{crop:?}");
        }
    }

    #[test]
    fn a_frame_like_the_first_is_taken() {
        let first = raw("RGGB");
        let mut m = series_of(&first);
        m.push(raw("RGGB")).unwrap();
        assert_eq!(m.frame_count(), 2);
        assert_eq!(m.sample(1, 0, 0).map(|(c, _)| c), Some(0), "RGGB: red at (0, 0)");
    }

    #[test]
    fn a_frame_of_another_colour_filter_layout_is_refused() {
        // BGGR frame after RGGB ones: it would be read with the first frame's colour table (red as blue)
        for other in ["BGGR", "GRBG", "GBRG"] {
            let mut m = series_of(&raw("RGGB"));
            let r = m.push(raw(other));
            assert!(r.as_ref().is_err_and(|e| e.contains("colour filter")), "{other}: {r:?}");
            assert_eq!(m.frame_count(), 1, "{other}: a refused frame is not kept");
        }
    }

    #[test]
    fn a_frame_with_other_black_or_white_levels_is_refused_at_the_boundary() {
        for (black, white, ok) in [
            (1008.0, 16383.0, true),
            (1008.5, 16383.0, false),
            (1007.5, 16383.0, false),
            (1008.0, 16382.0, false),
            (1008.0, 16384.0, false),
            (0.0, 16383.0, false),
        ] {
            let mut m = series_of(&raw("RGGB"));
            let mut f = raw("RGGB");
            f.black = BlackLevel::uniform(black);
            f.white = vec![white];
            let r = m.push(f);
            assert_eq!(r.is_ok(), ok, "black {black} white {white}: {r:?}");
            if let Err(e) = r {
                assert!(e.contains("black or white"), "{e}");
            }
        }
        // a frame with no white level reads as the 16383 default, as the first frame's would
        let mut m = series_of(&raw("RGGB"));
        let mut f = raw("RGGB");
        f.white = Vec::new();
        assert!(m.push(f).is_ok());
    }

    #[test]
    fn frames_that_are_not_sixteen_bit_bayer_or_the_wrong_size_are_refused() {
        let mut m = series_of(&raw("RGGB"));
        let mut f = raw("RGGB");
        f.data = RawData::F32(vec![0.0; RW * RH]);
        assert!(m.push(f).is_err(), "float samples");
        let mut f = raw("RGGB");
        f.cpp = 3;
        assert!(m.push(f).is_err(), "three samples per pixel");
        let mut f = raw("RGGB");
        f.cfa = None;
        assert!(m.push(f).is_err(), "no colour filter array");
        let mut f = raw("RGGB");
        f.width = RW + 2;
        assert!(m.push(f).is_err(), "different width");
        let mut f = raw("RGGB");
        f.active_area = Rect::new(2, 0, RW - 4, RH);
        assert!(m.push(f).is_err(), "different active area");
        let mut f = raw("RGGB");
        f.data = RawData::U16(vec![0; RW * RH - 1]);
        assert!(m.push(f).is_err(), "one sample short");
        assert_eq!(m.frame_count(), 1);
    }

    #[test]
    fn the_frame_count_is_capped_at_the_boundary() {
        let mut m = Mosaics::new(&raw("RGGB")).unwrap();
        for k in 0..super::super::series::MAX_FRAMES {
            m.push(raw("RGGB")).unwrap_or_else(|e| panic!("frame {k}: {e}"));
        }
        assert!(m.push(raw("RGGB")).is_err(), "one past the cap");
    }

    #[test]
    fn the_first_frame_must_itself_be_a_valid_bayer_mosaic() {
        let mut f = raw("RGGB");
        f.cpp = 3;
        assert!(Mosaics::new(&f).is_err());
        let mut f = raw("RGGB");
        f.active_area = Rect::new(0, 0, RW + 1, RH);
        assert!(Mosaics::new(&f).is_err(), "active area past the row");
        let mut f = raw("RGGB");
        f.active_area = Rect::new(0, 0, 0, RH);
        assert!(Mosaics::new(&f).is_err(), "empty active area");
        let mut f = raw("RGGB");
        f.black = BlackLevel { repeat_rows: 1, repeat_cols: 2, values: vec![1000.0, 1010.0], delta_h: Vec::new(), delta_v: Vec::new() };
        assert!(Mosaics::new(&f).is_err(), "a black level that varies by position");
    }
}
