//! 3D LUT profiles: `.cube` files (the plain-text Cube LUT format: `LUT_3D_SIZE`, optional
//! `DOMAIN_MIN` / `DOMAIN_MAX`, then size³ "r g b" lines with red changing fastest), applied to
//! the display-encoded output colour and blended by the profile amount. Profiles are registered
//! here by id (`lut:…`) and found by the finishing stage; LUT profiles render on the CPU.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

/// A 3D colour lookup table.
#[derive(Clone, Debug, PartialEq)]
pub struct Lut3d {
    pub size: usize,
    pub data: Vec<[f32; 3]>,
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
    pub title: Option<String>,
}

impl Lut3d {
    /// Parse a `.cube` file (a leading UTF-8 byte-order mark is skipped, as the other readers do). A header keyword that
    /// changes what the table means is not skipped: a repeated `LUT_3D_SIZE`, `DOMAIN_MIN` or `DOMAIN_MAX`, and the
    /// range keywords ([`RANGE_KEYWORDS`]), make it an error naming the keyword (except `LUT_3D_INPUT_RANGE 0 1`, the
    /// range assumed anyway); `TITLE` and the other keywords change nothing about the colours and are ignored.
    pub fn parse_cube(text: &str) -> Result<Lut3d, String> {
        let text = text.trim_start_matches('\u{feff}');
        let (mut size, mut title) = (0usize, None);
        let (mut min, mut max) = ([0.0f32; 3], [1.0f32; 3]);
        let (mut has_domain_min, mut has_domain_max) = (false, false);
        let mut data = Vec::new();
        let three = |rest: &str| -> Option<[f32; 3]> {
            // a token that is not a number rejects the line (it must not be skipped over)
            let v = rest.split_whitespace().map(|x| x.parse::<f32>().ok()).collect::<Option<Vec<f32>>>()?;
            (v.len() == 3 && v.iter().all(|x| x.is_finite())).then(|| [v[0], v[1], v[2]])
        };
        for line in text.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            if let Some(kw) = RANGE_KEYWORDS.iter().find(|k| l.split_whitespace().next() == Some(**k))
                && !is_default_input_range(l)
            {
                return Err(format!(
                    "{kw} is not supported: it changes how the table's input or output range is read, and this reader applies a .cube to the full 0..1 range (a table with DOMAIN_MIN / DOMAIN_MAX is read as written)"
                ));
            }
            if let Some(r) = l.strip_prefix("TITLE") {
                title = Some(r.trim().trim_matches('"').to_string());
            } else if let Some(r) = l.strip_prefix("LUT_3D_SIZE") {
                if size != 0 {
                    return Err("LUT_3D_SIZE is given twice".into());
                }
                size = r.trim().parse().map_err(|_| format!("bad LUT_3D_SIZE `{}`", r.trim()))?;
                if !(2..=256).contains(&size) {
                    return Err(format!("LUT_3D_SIZE {size} out of range"));
                }
            } else if l.starts_with("LUT_1D_SIZE") {
                return Err("1D LUTs are not supported (only 3D .cube files)".into());
            } else if let Some(r) = l.strip_prefix("DOMAIN_MIN") {
                if std::mem::replace(&mut has_domain_min, true) {
                    return Err("DOMAIN_MIN is given twice".into());
                }
                min = three(r).ok_or("bad DOMAIN_MIN")?;
            } else if let Some(r) = l.strip_prefix("DOMAIN_MAX") {
                if std::mem::replace(&mut has_domain_max, true) {
                    return Err("DOMAIN_MAX is given twice".into());
                }
                max = three(r).ok_or("bad DOMAIN_MAX")?;
            } else if l.starts_with(|c: char| c.is_ascii_alphabetic()) {
                // the other keywords change nothing about the colours (the range ones were refused above)
            } else {
                data.push(three(l).ok_or_else(|| format!("bad line `{l}`"))?);
            }
        }
        if size == 0 {
            return Err("not a 3D .cube LUT (no LUT_3D_SIZE)".into());
        }
        // an input domain with no width (or backwards, or narrower than `apply` can resolve: it clamps the span to
        // `MIN_DOMAIN_SPAN`) would turn the LUT into a step function; a span too wide for a float is no domain either
        if min.iter().zip(&max).any(|(lo, hi)| !((hi - lo) >= MIN_DOMAIN_SPAN && (hi - lo).is_finite())) {
            return Err(format!(
                "DOMAIN_MAX {max:?} must be above DOMAIN_MIN {min:?} in every channel, by at least {MIN_DOMAIN_SPAN} and not beyond a float"
            ));
        }
        if data.len() != size * size * size {
            return Err(format!("expected {} entries, found {}", size * size * size, data.len()));
        }
        Ok(Lut3d { size, data, domain_min: min, domain_max: max, title })
    }

    /// The LUT as a `.cube` file ([`Self::parse_cube`] reads it back).
    pub fn to_cube(&self) -> String {
        let mut s = String::with_capacity(self.data.len() * 28 + 128);
        // a title with a line break would write the rest of itself as lines of the file (FX-196)
        if let Some(t) = self.title.as_deref().and_then(lcc_color::cube::title_text) {
            s.push_str(&format!("TITLE \"{t}\"\n"));
        }
        s.push_str(&format!("LUT_3D_SIZE {}\n", self.size));
        if self.domain_min != [0.0; 3] || self.domain_max != [1.0; 3] {
            let [a, b, c] = self.domain_min;
            s.push_str(&format!("DOMAIN_MIN {a} {b} {c}\n"));
            let [a, b, c] = self.domain_max;
            s.push_str(&format!("DOMAIN_MAX {a} {b} {c}\n"));
        }
        for v in &self.data {
            s.push_str(&format!("{:.6} {:.6} {:.6}\n", v[0], v[1], v[2]));
        }
        s
    }

    /// Look up `c` (trilinear).
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let n = self.size;
        let s = (n - 1) as f32;
        let mut idx = [0usize; 3];
        let mut frac = [0.0f32; 3];
        for k in 0..3 {
            let span = (self.domain_max[k] - self.domain_min[k]).max(MIN_DOMAIN_SPAN);
            let x = (((c[k] - self.domain_min[k]) / span).clamp(0.0, 1.0)) * s;
            let i = (x.floor() as usize).min(n - 2);
            idx[k] = i;
            frac[k] = x - i as f32;
        }
        let at = |r: usize, g: usize, b: usize| self.data[r + n * (g + n * b)];
        let lerp = |a: [f32; 3], b: [f32; 3], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
        let (r, g, b) = (idx[0], idx[1], idx[2]);
        let c00 = lerp(at(r, g, b), at(r + 1, g, b), frac[0]);
        let c10 = lerp(at(r, g + 1, b), at(r + 1, g + 1, b), frac[0]);
        let c01 = lerp(at(r, g, b + 1), at(r + 1, g, b + 1), frac[0]);
        let c11 = lerp(at(r, g + 1, b + 1), at(r + 1, g + 1, b + 1), frac[0]);
        lerp(lerp(c00, c10, frac[1]), lerp(c01, c11, frac[1]), frac[2])
    }
}

/// The header keywords that change how a table's input or output range is read (Resolve's and Adobe's `LUT_3D_INPUT_RANGE`,
/// the video-range flags): a file carrying one would be applied as full range here, so it is refused rather than loaded with
/// wrong colours.
pub const RANGE_KEYWORDS: [&str; 3] = ["LUT_3D_INPUT_RANGE", "LUT_IN_VIDEO_RANGE", "LUT_OUT_VIDEO_RANGE"];

/// `LUT_3D_INPUT_RANGE 0 1` (exactly, and no other range keyword): the input range this reader applies to every table, so
/// the line says what is already assumed and a file that spells it out (some graders write the default) is not refused.
/// A different range, or a bare keyword, is not the default. The video-range flags are not read this way: what they say
/// is not a range this reader can compare with its own.
fn is_default_input_range(line: &str) -> bool {
    let mut t = line.split_whitespace();
    let (Some("LUT_3D_INPUT_RANGE"), Some(lo), Some(hi), None) = (t.next(), t.next(), t.next(), t.next()) else { return false };
    matches!((lo.parse::<f32>(), hi.parse::<f32>()), (Ok(lo), Ok(hi)) if lo == 0.0 && hi == 1.0)
}

/// The narrowest input domain a LUT has (per channel): `apply` clamps the span to it, so a narrower one is refused when
/// the file is read. The GPU kernel's `lut_apply` clamps to the same number (`LUT_MIN_SPAN`, injected from here).
pub const MIN_DOMAIN_SPAN: f32 = 1e-6;

fn registry() -> &'static RwLock<HashMap<String, Arc<Lut3d>>> {
    static R: OnceLock<RwLock<HashMap<String, Arc<Lut3d>>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

/// Make a LUT available to renders under profile id `id` (`lut:…`).
pub fn register(id: &str, lut: Lut3d) {
    register_shared(id, Arc::new(lut));
}

/// [`register`] for a table that other profile ids share (one file, several ids): no copy is made.
pub fn register_shared(id: &str, lut: Arc<Lut3d>) {
    registry().write().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), lut);
}

/// The LUT registered for profile `id`.
pub fn get(id: &str) -> Option<Arc<Lut3d>> {
    if !id.starts_with("lut:") {
        return None;
    }
    registry().read().unwrap_or_else(|e| e.into_inner()).get(id).cloned()
}

/// Forget a LUT profile.
pub fn unregister(id: &str) {
    registry().write().unwrap_or_else(|e| e.into_inner()).remove(id);
}

/// Profile ids that render with a LUT (and so on the CPU).
pub fn is_lut_profile(id: &str) -> bool {
    id.starts_with("lut:")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A domain narrower than the floor (only a table built in code has one: a file's is refused) is resolved at the
    /// floor, not at its own width and not at some other number: half the floor's width above the minimum is halfway up
    /// the table. (`apply` used a literal of its own; the kernel's `LUT_MIN_SPAN` is this constant.)
    #[test]
    fn a_domain_narrower_than_the_floor_is_resolved_at_the_floor() {
        // a 2-point ramp, black to white, over a domain of half the floor's width
        let ramp = |lo: f32, width: f32| Lut3d {
            size: 2,
            data: (0..8).map(|i| [(i & 1) as f32; 3]).collect(),
            domain_min: [lo; 3],
            domain_max: [lo + width; 3],
            title: None,
        };
        let narrow = ramp(0.0, MIN_DOMAIN_SPAN / 2.0);
        let mid = narrow.apply([MIN_DOMAIN_SPAN / 2.0; 3]);
        assert!((mid[0] - 0.5).abs() < 1e-3, "half the floor in is halfway up a table resolved at the floor: {mid:?}");
        assert!((narrow.apply([MIN_DOMAIN_SPAN / 4.0; 3])[0] - 0.25).abs() < 1e-3);
        assert_eq!(narrow.apply([MIN_DOMAIN_SPAN * 2.0; 3]), [1.0; 3], "past the floor: the top");
        // a domain at exactly the floor (the narrowest a file may have) and one just above it are not clamped further
        let at = ramp(0.0, MIN_DOMAIN_SPAN);
        assert!((at.apply([MIN_DOMAIN_SPAN / 2.0; 3])[0] - 0.5).abs() < 1e-3, "at the floor");
        let above = ramp(0.0, MIN_DOMAIN_SPAN * 2.0);
        assert!((above.apply([MIN_DOMAIN_SPAN / 2.0; 3])[0] - 0.25).abs() < 1e-3, "just above it: its own width");
        // and the file's own bound is the same number
        let file = |hi: f32| format!("LUT_3D_SIZE 2\nDOMAIN_MAX {hi} {hi} {hi}\n{}", "0 0 0\n".repeat(8));
        assert!(Lut3d::parse_cube(&file(MIN_DOMAIN_SPAN)).is_ok(), "a domain of exactly the floor is read");
        assert!(Lut3d::parse_cube(&file(MIN_DOMAIN_SPAN * 0.9)).is_err(), "one narrower than it is refused");
    }

    fn cube(f: impl Fn([f32; 3]) -> [f32; 3], n: usize) -> String {
        let mut s = format!("TITLE \"test\"\nLUT_3D_SIZE {n}\n");
        for b in 0..n {
            for g in 0..n {
                for r in 0..n {
                    let c = f([r as f32 / (n - 1) as f32, g as f32 / (n - 1) as f32, b as f32 / (n - 1) as f32]);
                    s.push_str(&format!("{} {} {}\n", c[0], c[1], c[2]));
                }
            }
        }
        s
    }

    #[test]
    fn identity_and_swap() {
        let id = Lut3d::parse_cube(&cube(|c| c, 17)).unwrap();
        assert_eq!(id.title.as_deref(), Some("test"));
        let v = id.apply([0.2, 0.55, 0.9]);
        assert!(v.iter().zip([0.2, 0.55, 0.9]).all(|(a, b)| (a - b).abs() < 1e-5), "{v:?}");
        let swap = Lut3d::parse_cube(&cube(|c| [c[2], c[1], c[0]], 9)).unwrap();
        let v = swap.apply([0.1, 0.5, 0.8]);
        assert!((v[0] - 0.8).abs() < 1e-5 && (v[2] - 0.1).abs() < 1e-5, "{v:?}");
        assert!(Lut3d::parse_cube("LUT_1D_SIZE 4\n0 0 0").is_err());
        assert!(Lut3d::parse_cube("LUT_3D_SIZE 2\n0 0 0\n").is_err(), "too few entries");
    }

    #[test]
    fn cube_round_trip() {
        let l = Lut3d::parse_cube(&cube(|c| [c[0] * 0.5, c[1], 1.0 - c[2]], 5)).unwrap();
        let back = Lut3d::parse_cube(&l.to_cube()).unwrap();
        assert_eq!((back.size, back.title.as_deref()), (5, Some("test")));
        assert!(back.data.iter().zip(&l.data).all(|(a, b)| (0..3).all(|k| (a[k] - b[k]).abs() < 1e-5)));
    }

    /// FX-196: a title with line breaks can't write lines of its own into the file.
    #[test]
    fn a_title_with_line_breaks_cannot_inject_lines() {
        let l = |title: &str| {
            Lut3d::parse_cube(&cube(|c| c, 2)).map(|mut l| {
                l.title = Some(title.into());
                l
            })
        };
        for title in ["a\nDOMAIN_MAX 8 8 8\nLUT_3D_SIZE 3", "a\rDOMAIN_MAX 8 8 8", "a\r\nDOMAIN_MAX 8 8 8", "a\"\nDOMAIN_MAX 8 8 8"] {
            let text = l(title).unwrap().to_cube();
            assert!(text.starts_with("TITLE \"a"), "{text:?}");
            assert_eq!(text.matches("TITLE").count(), 1, "{text:?}");
            assert_eq!(text.lines().filter(|x| x.starts_with("DOMAIN") || x.starts_with("LUT_3D_SIZE")).count(), 1, "{text:?}");
            let back = Lut3d::parse_cube(&text).unwrap();
            assert_eq!((back.size, back.domain_min, back.domain_max), (2, [0.0; 3], [1.0; 3]), "{title:?}");
            assert_eq!(back.data.len(), 8);
            assert!(back.title.as_deref().is_some_and(|t| t.starts_with('a') && !t.contains(['\n', '\r'])), "{:?}", back.title);
        }
        // a title of nothing but such characters writes no TITLE line
        for title in ["\n", "\r\n", "\"", " \t\r\n\"", ""] {
            let text = l(title).unwrap().to_cube();
            assert!(text.starts_with("LUT_3D_SIZE 2\n"), "{title:?}: {text:?}");
        }
    }

    #[test]
    fn garbage_token_is_rejected() {
        let mut s = String::from(
            "LUT_3D_SIZE 2
0.5 abc 0.25 0.75
",
        );
        for _ in 0..7 {
            s.push_str(
                "0 0 0
",
            );
        }
        assert!(Lut3d::parse_cube(&s).unwrap_err().contains("bad line"));
        let d = "LUT_3D_SIZE 2
DOMAIN_MIN 0.0 x 0.0 0.0
";
        assert_eq!(Lut3d::parse_cube(d).unwrap_err(), "bad DOMAIN_MIN");
    }

    #[test]
    fn non_finite_entries_rejected() {
        let bad_line = |body: &str| {
            let e = Lut3d::parse_cube(body).expect_err(body);
            assert!(e.starts_with("bad line"), "{e}");
        };
        bad_line(&format!("LUT_3D_SIZE 2\n{}", "-inf inf nan\n".repeat(8)));
        bad_line(&format!("LUT_3D_SIZE 2\n{}", "1e39 0 0\n".repeat(8)));
        bad_line(&format!("LUT_3D_SIZE 2\n-inf 0 0\n{}", "0 0 0\n".repeat(7)));
        let ok = cube(|c| c, 2);
        assert!(Lut3d::parse_cube(&ok).is_ok());
        assert!(Lut3d::parse_cube(&format!("DOMAIN_MIN nan 0 0\n{ok}")).is_err());
        assert!(Lut3d::parse_cube(&format!("DOMAIN_MAX inf 1 1\n{ok}")).is_err());
    }
}
