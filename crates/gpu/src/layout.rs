//! Parameter-block layouts: where each word of a kernel's block `P` lives, described once.
//!
//! A kernel reads its block by word index, and the host writes the words in some order. When both sides type the
//! indices, a field added on one side moves nothing on the other and every later word is misread, with no error
//! (no GPU runner sees it). A [`Layout`] is the one description: the host fills a block by field name
//! ([`Layout::writer`]) and [`Layout::wgsl`] writes each field's offset (and length) into the prelude of every
//! module as a constant, `<PREFIX>_<FIELD>` / `<PREFIX>_<FIELD>_LEN`, plus the block's fixed length `<PREFIX>_N`.
//! The kernel indexes with those names (`pf(WP_K1)`, `pf(WP_CA + ch)`), so changing the table moves the writer and
//! the reader together; `ctx`'s tests hold that a kernel does so (no literal index left in its code).
//!
//! Only the block's fixed part is a layout. A variable tail (the faces of Smooth Skin) is a zero-length last field,
//! whose offset the kernel gets as `<PREFIX>_<FIELD>`, and which [`Writer::tail`] fills.

/// A block's fields in order: name and number of 32-bit words.
pub struct Layout {
    /// The constants' prefix (`WP` gives `WP_K1`, `WP_N`).
    pub prefix: &'static str,
    pub fields: &'static [(&'static str, usize)],
}

impl Layout {
    /// The words of the fixed part.
    pub const fn words(&self) -> usize {
        let mut sum = 0;
        let mut i = 0;
        while i < self.fields.len() {
            sum += self.fields[i].1;
            i += 1;
        }
        sum
    }

    /// Offset and length of field `name`.
    pub fn span(&self, name: &str) -> Option<(usize, usize)> {
        let mut at = 0;
        for (n, len) in self.fields {
            if *n == name {
                return Some((at, *len));
            }
            at += len;
        }
        None
    }

    /// `(name, offset, length)` of every field.
    pub fn spans(&self) -> Vec<(&'static str, usize, usize)> {
        let mut at = 0;
        self.fields
            .iter()
            .map(|(n, len)| {
                let r = (*n, at, *len);
                at += len;
                r
            })
            .collect()
    }

    /// The WGSL constants of this layout, for the prelude: `<PREFIX>_<FIELD>` (offset), `<PREFIX>_<FIELD>_LEN` and
    /// `<PREFIX>_N` (the fixed part's words).
    pub fn wgsl(&self) -> String {
        let mut s = String::new();
        for (name, at, len) in self.spans() {
            s += &format!("const {}_{name}: u32 = {at}u;\nconst {}_{name}_LEN: u32 = {len}u;\n", self.prefix, self.prefix);
        }
        s += &format!("const {}_N: u32 = {}u;\n", self.prefix, self.words());
        s
    }

    /// A zeroed block of this layout, to fill by name.
    pub fn writer(&'static self) -> Writer {
        Writer { layout: self, words: vec![0; self.words()], set: vec![false; self.fields.len()], tail: false }
    }
}

/// A block being filled by field name. A name the layout lacks, a slice of the wrong length, a field set twice or
/// left unset is a host bug: it trips a debug assertion (the tests run every shape of block) and, in a release
/// build, leaves the block as far as it got rather than panicking.
pub struct Writer {
    layout: &'static Layout,
    words: Vec<u32>,
    set: Vec<bool>,
    tail: bool,
}

impl Writer {
    /// Set field `name` to `v`, which must have exactly the field's words.
    pub fn put(&mut self, name: &str, v: &[u32]) -> &mut Writer {
        let Some((at, len)) = self.layout.span(name) else {
            debug_assert!(false, "block {}: no field {name}", self.layout.prefix);
            return self;
        };
        debug_assert_eq!(v.len(), len, "block {}: field {name} takes {len} words", self.layout.prefix);
        for (slot, x) in self.words.iter_mut().skip(at).zip(v.iter().take(len)) {
            *slot = *x;
        }
        if let Some(flag) = self.layout.fields.iter().position(|(n, _)| *n == name).and_then(|i| self.set.get_mut(i)) {
            debug_assert!(!*flag, "block {}: field {name} set twice", self.layout.prefix);
            *flag = true;
        }
        self
    }

    /// Set field `name` to the bits of `v` (floats).
    pub fn put_f(&mut self, name: &str, v: &[f32]) -> &mut Writer {
        let bits: Vec<u32> = v.iter().map(|x| x.to_bits()).collect();
        self.put(name, &bits)
    }

    /// Append the variable tail (after the last, zero-length field of the layout).
    pub fn tail(&mut self, v: impl IntoIterator<Item = u32>) -> &mut Writer {
        debug_assert!(!self.tail, "block {}: tail written twice", self.layout.prefix);
        self.tail = true;
        self.words.extend(v);
        self
    }

    /// The block, every field of the fixed part written.
    pub fn finish(self) -> Vec<u32> {
        debug_assert!(
            self.layout.fields.iter().zip(&self.set).all(|((_, len), set)| *set || *len == 0),
            "block {}: fields left unset: {:?}",
            self.layout.prefix,
            self.layout.fields.iter().zip(&self.set).filter(|((_, len), set)| !**set && *len != 0).map(|((n, _), _)| *n).collect::<Vec<_>>()
        );
        self.words
    }
}

/// Words of one colour channel's plane of the embedded warp (`lcc_develop::EmbeddedWarp::planes`).
pub const PLANE_STRIDE: usize = 6;
/// Terms of the embedded vignette's polynomial (`lcc_develop::EmbeddedVignette::k`).
pub const VIGNETTE_TERMS: usize = 5;

// the layout's plane and polynomial lengths are the settings' array lengths
const _: fn(lcc_develop::EmbeddedWarp, lcc_develop::EmbeddedVignette) = |w, v| {
    let _: [[f64; PLANE_STRIDE]; 3] = w.planes;
    let _: [f64; VIGNETTE_TERMS] = v.k;
};

/// `sample_warp`'s block (`geom.wgsl`): the lens / perspective / vignette / flat-field warp of one render. The
/// first ten words (sizes and the output-to-source affine) are also `sample_affine`'s and `orient`'s block.
pub static WARP: Layout = Layout {
    prefix: "WP",
    fields: &[
        // the base image's size (the source the warp samples), the output's size, the output pixel -> transformed-space affine
        ("BASE_W", 1),
        ("BASE_H", 1),
        ("W", 1),
        ("H", 1),
        ("AFFINE", 6),
        // the source's pixels per frame unit, and the frame's size
        ("SX", 1),
        ("SY", 1),
        ("FRAME_W", 1),
        ("FRAME_H", 1),
        // the perspective: flag and the inverse homography
        ("PERSP", 1),
        ("PERSP_INV", 9),
        // the radial term, the channels' scale, the lens profile's distortion share
        ("K1", 1),
        ("CA", 3),
        ("LENS_DIST", 1),
        // the embedded warp: flag, a plane per colour channel, its centre and radius
        ("EMBEDDED", 1),
        ("PLANES", 3 * PLANE_STRIDE),
        ("EMB_CX", 1),
        ("EMB_CY", 1),
        ("EMB_R", 1),
        // the vignette: stops and power, the lens profile's share, the embedded vignette's flag, its polynomial, centre and radius
        ("VIG_STOPS", 1),
        ("VIG_POWER", 1),
        ("LENS_VIG", 1),
        ("VIGNETTE", 1),
        ("VIG_K", VIGNETTE_TERMS),
        ("VIG_CX", 1),
        ("VIG_CY", 1),
        ("VIG_R", 1),
        // per-channel scaling needed, any gain needed
        ("PER_CHANNEL", 1),
        ("GAIN", 1),
        // the flat field: on?, its amount, its nodes per side (its EV grid is the kernel's `field` binding)
        ("FIELD", 1),
        ("FIELD_AMOUNT", 1),
        ("FIELD_NODES", 1),
        // the resample's filter (`lcc_pipeline::geometry::WarpFilter`): 0 bilinear, 1 clamped Catmull-Rom
        ("KIND", 1),
    ],
};

/// `spot_prep` / `spot_apply`'s block (`spot.wgsl`): the image's and the spot's box, the stroke, the look.
pub static SPOT: Layout = Layout {
    prefix: "SP",
    fields: &[
        ("W", 1),
        ("H", 1),
        // the box the spot works in (left, top, width, height)
        ("BX", 1),
        ("BY", 1),
        ("BW", 1),
        ("BH", 1),
        // the stroke's points (the `pts` binding) and the radii of its alpha: the radius, the inner edge, the opacity
        ("NPTS", 1),
        ("R", 1),
        ("INNER", 1),
        ("OPACITY", 1),
        // where the patch is read from, relative to the target
        ("OFFX", 1),
        ("OFFY", 1),
        // Heal, Even Out
        ("HEAL", 1),
        ("FLAT", 1),
    ],
};

/// `spot_score`'s block (`spot.wgsl`): the image's size, the target, and the radii of the two rings (the surroundings
/// compared between target and source, then the inside of the source: `lcc_pipeline::spots::score_radii`).
pub static SCORE: Layout = Layout {
    prefix: "SC",
    fields: &[("W", 1), ("H", 1), ("TX", 1), ("TY", 1), ("AROUND", lcc_pipeline::spots::RING_RADII), ("WITHIN", lcc_pipeline::spots::RING_RADII)],
};

/// `skin_lab`'s block (`skin.wgsl`): the region, the coverage plane's place, the coverage floor and the Lab constants.
pub static SKIN_LAB: Layout = Layout {
    prefix: "SKL",
    fields: &[("W", 1), ("RX0", 1), ("RY0", 1), ("RW", 1), ("RH", 1), ("OX", 1), ("OY", 1), ("CW", 1), ("CH", 1), ("MIN_COVER", 1), ("LAB_K", 4)],
};

/// `skin_reduce`'s block (`skin.wgsl`): the source's size, the reduction factor, the result's size.
pub static SKIN_REDUCE: Layout = Layout { prefix: "SKR", fields: &[("SW", 1), ("SH", 1), ("F", 1), ("DW", 1), ("DH", 1)] };

/// `skin_combine`'s block (`skin.wgsl`): the region, the reduced bands, the bucket, the combine constants
/// (`lcc_pipeline::skin::combine_constants` and the consts after it), then the faces (x, y, d each) as the tail.
pub static SKIN_COMBINE: Layout = Layout {
    prefix: "SK",
    fields: &[
        // the image's width, the region (left, top, width, height), the coverage plane's origin and size
        ("W", 1),
        ("RX0", 1),
        ("RY0", 1),
        ("RW", 1),
        ("RH", 1),
        ("OX", 1),
        ("OY", 1),
        ("CW", 1),
        ("CH", 1),
        // the mid and low bands: reduction factor, width, height
        ("MID_F", 1),
        ("MID_W", 1),
        ("MID_H", 1),
        ("LOW_F", 1),
        ("LOW_W", 1),
        ("LOW_H", 1),
        // the bucket takes every face, the faces' count, the members' mask
        ("ALL", 1),
        ("FACES_N", 1),
        ("MEMBERS", 2),
        // `skin::combine_constants`
        ("AMOUNT", 1),
        ("K_MID", 1),
        ("K_LOW", 1),
        ("K_CHROMA", 1),
        ("TEX", 1),
        ("EVEN", 1),
        ("EVEN_C", 1),
        ("RED", 1),
        ("SHINE", 1),
        // the coverage floor, the shine margin and strength, the luminance weights and the log offset, the fine band's share
        ("MIN_COVER", 1),
        ("MARGIN", 1),
        ("STRENGTH", 1),
        ("LAB_K", 4),
        ("FINE_SHARE", 1),
        // the faces, from here (a variable tail)
        ("FACES", 0),
    ],
};

/// Every layout, for the prelude and the tests.
pub static ALL: &[&Layout] = &[&WARP, &SPOT, &SCORE, &SKIN_LAB, &SKIN_REDUCE, &SKIN_COMBINE];

/// The constants of every layout (see [`Layout::wgsl`]) and the planes' stride.
pub fn wgsl() -> String {
    let mut s = String::new();
    for l in ALL {
        s += &l.wgsl();
    }
    s += &format!("const WP_PLANE_STRIDE: u32 = {PLANE_STRIDE}u;\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name is a field once, so the constants are unique and `span` is unambiguous.
    #[test]
    fn a_layout_names_each_field_once_and_prefixes_do_not_collide() {
        for l in ALL {
            let mut seen = std::collections::HashSet::new();
            for (n, _) in l.fields {
                assert!(seen.insert(*n), "{}: field {n} twice", l.prefix);
            }
        }
        let mut prefixes = std::collections::HashSet::new();
        for l in ALL {
            assert!(prefixes.insert(l.prefix), "prefix {} twice", l.prefix);
        }
    }

    /// The writer puts a field where the layout (and so the injected constant) says, and the block is as long as the
    /// constants add up to.
    #[test]
    fn the_writer_follows_the_layout() {
        let mut w = WARP.writer();
        for (i, (name, _, len)) in WARP.spans().iter().enumerate() {
            let v: Vec<u32> = (0..*len as u32).map(|k| 1000 * (i as u32 + 1) + k).collect();
            w.put(name, &v);
        }
        let words = w.finish();
        assert_eq!(words.len(), WARP.words());
        for (i, (name, at, len)) in WARP.spans().iter().enumerate() {
            for k in 0..*len {
                assert_eq!(words.get(at + k).copied(), Some(1000 * (i as u32 + 1) + k as u32), "{name}[{k}]");
            }
        }
        // the injected constants carry the same offsets and the total
        let wgsl = WARP.wgsl();
        for (name, at, len) in WARP.spans() {
            assert!(wgsl.contains(&format!("const WP_{name}: u32 = {at}u;")), "{name}");
            assert!(wgsl.contains(&format!("const WP_{name}_LEN: u32 = {len}u;")), "{name}");
        }
        assert!(wgsl.contains(&format!("const WP_N: u32 = {}u;", words.len())));
    }

    /// The tail starts where the fixed part ends (Smooth Skin's faces).
    #[test]
    fn a_variable_tail_follows_the_fixed_part() {
        let mut w = SKIN_COMBINE.writer();
        for (name, _, len) in SKIN_COMBINE.spans() {
            w.put(name, &vec![7; len]);
        }
        w.tail([1, 2, 3]);
        let words = w.finish();
        assert_eq!(words.len(), SKIN_COMBINE.words() + 3);
        assert_eq!(SKIN_COMBINE.span("FACES"), Some((SKIN_COMBINE.words(), 0)));
        assert_eq!(words.get(SKIN_COMBINE.words()).copied(), Some(1));
    }

    /// `spot_score` shares the image-reading helpers of `spot_prep` (`SP_W`, `SP_H`): the two blocks start alike.
    #[test]
    fn the_spot_blocks_agree_on_the_images_size() {
        for name in ["W", "H"] {
            assert_eq!(SPOT.span(name), SCORE.span(name), "{name}");
        }
    }

    /// `skin_lab`'s first nine words and `skin_combine`'s are the region and the coverage plane's place, in one order.
    #[test]
    fn the_skin_blocks_agree_on_the_region() {
        for name in ["W", "RX0", "RY0", "RW", "RH", "OX", "OY", "CW", "CH"] {
            assert_eq!(SKIN_LAB.span(name), SKIN_COMBINE.span(name), "{name}");
        }
    }

    #[test]
    #[should_panic(expected = "no field")]
    fn a_name_the_layout_lacks_is_caught() {
        WARP.writer().put("NOT_A_FIELD", &[1]);
    }

    #[test]
    #[should_panic(expected = "takes")]
    fn a_slice_of_the_wrong_length_is_caught() {
        WARP.writer().put("AFFINE", &[1, 2, 3]);
    }

    #[test]
    #[should_panic(expected = "left unset")]
    fn a_field_left_unset_is_caught() {
        WARP.writer().finish();
    }
}
