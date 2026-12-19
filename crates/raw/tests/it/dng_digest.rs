//! Library ▸ Validate DNG Files (`lcc_raw::dngdigest`): a DNG we wrote checks as intact, damage to its raw data is
//! found, and hostile files (truncated, offsets pointing nowhere, garbage) are reported rather than unwound.

use lcc_raw::dngdigest::{DigestKind, DngCheck, check_dng, raw_image_digest};
use lcc_raw::{BlackLevel, Cfa, ColorData, DngCompression, DngWriteOptions, OpcodeLists, Orientation, RawData, RawFormat, RawImage, Rect, write_dng};

fn image(w: usize, h: usize) -> RawImage {
    let data: Vec<u16> = (0..w * h).map(|i| (300 + (i * 37 + i / w * 11) % 3000) as u16).collect();
    RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Cfa::bayer("RGGB"),
        bits: 14,
        black: BlackLevel::uniform(256.0),
        white: vec![16000.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Orientation::Normal,
        color: ColorData::default(),
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata: lcc_meta::Metadata::default(),
        lens_metadata: Default::default(),
    }
}

fn dng(compression: DngCompression) -> Vec<u8> {
    write_dng(&image(64, 48), &DngWriteOptions { compression, ..Default::default() }).unwrap()
}

#[test]
fn a_written_dng_is_intact_in_every_storage() {
    for c in [DngCompression::Uncompressed, DngCompression::Lj92 { tile: 32 }, DngCompression::Deflate { tile: 32, half: false }] {
        // (deflate with integer data writes 16-bit integers)
        let bytes = dng(c);
        assert_eq!(check_dng(&bytes), DngCheck::Intact(DigestKind::RawImage), "{c:?}");
    }
}

#[test]
fn a_flipped_sample_is_damage() {
    let bytes = dng(DngCompression::Uncompressed);
    // the pixel bytes are the bulk of the file: flip one well inside them
    let mut bad = bytes.clone();
    let at = bad.len() / 2;
    bad[at] ^= 0x10;
    assert!(matches!(check_dng(&bad), DngCheck::Damaged(_)), "{:?}", check_dng(&bad));
}

#[test]
fn the_digest_is_of_the_samples_not_the_compressed_bytes() {
    let a = dng(DngCompression::Uncompressed);
    let b = dng(DngCompression::Lj92 { tile: 32 });
    assert_ne!(a.len(), b.len());
    assert_eq!(check_dng(&a), check_dng(&b));
    // 16-bit little-endian samples in row order: the spec's RawImageDigest
    let img = image(2, 2);
    let mut bytes = Vec::new();
    if let RawData::U16(v) = &img.data {
        v.iter().for_each(|s| bytes.extend_from_slice(&s.to_le_bytes()));
    }
    assert_eq!(raw_image_digest(&img.data), lcc_hash::md5_bytes(&bytes));
}

#[test]
fn the_new_digest_is_the_md5_of_the_tiles_md5s_clipped_at_the_edges() {
    let (w, h, cpp) = (5usize, 3usize, 1usize);
    let samples: Vec<u16> = (0..(w * h * cpp) as u16).map(|v| v * 257 + 1).collect();
    let bytes = |xs: std::ops::Range<usize>, ys: std::ops::Range<usize>| -> Vec<u8> {
        ys.flat_map(|y| xs.clone().map(move |x| (x, y))).flat_map(|(x, y)| samples[y * w + x].to_le_bytes()).collect()
    };
    // 2 x 2 tiles over 5 x 3: three tiles across, two down, the last column and row short
    let mut outer = Vec::new();
    for (ys, xs) in [(0..2, 0..2), (0..2, 2..4), (0..2, 4..5), (2..3, 0..2), (2..3, 2..4), (2..3, 4..5)] {
        outer.extend_from_slice(&lcc_hash::md5_bytes(&bytes(xs, ys)).0);
    }
    assert_eq!(lcc_raw::dngdigest::new_raw_image_digest(&samples, w, h, cpp, 2, 2), Some(lcc_hash::md5_bytes(&outer)));
    // a tile as big as the image is one tile: the digest of its digest
    let whole = lcc_hash::md5_bytes(&bytes(0..5, 0..3));
    assert_eq!(lcc_raw::dngdigest::new_raw_image_digest(&samples, w, h, cpp, 256, 256), Some(lcc_hash::md5_bytes(&whole.0)));
    // sizes that do not fit the samples are refused, not read past
    assert_eq!(lcc_raw::dngdigest::new_raw_image_digest(&samples, w + 1, h, cpp, 2, 2), None);
    assert_eq!(lcc_raw::dngdigest::new_raw_image_digest(&samples, w, h, cpp, 0, 2), None);
    assert_eq!(lcc_raw::dngdigest::new_raw_image_digest(&samples, usize::MAX, usize::MAX, 2, 2, 2), None);
}

#[test]
fn truncated_and_hostile_files_are_reported_never_panic() {
    let whole = dng(DngCompression::Lj92 { tile: 32 });
    // every prefix class: header only, mid-IFD, mid-pixel-data, one byte short
    for cut in [0, 1, 4, 8, 20, 100, whole.len() / 4, whole.len() / 2] {
        let r = check_dng(&whole[..cut.min(whole.len())]);
        assert!(!matches!(r, DngCheck::Intact(_)), "a file cut at {cut} of {} must not pass", whole.len());
    }
    // one byte short may only lose slack, but it must be a verdict either way
    let _ = check_dng(&whole[..whole.len() - 1]);
    // garbage and a non-DNG TIFF
    assert!(matches!(check_dng(b"not a tiff at all"), DngCheck::Damaged(_)));
    assert!(matches!(check_dng(&[]), DngCheck::Damaged(_)));
    // wrong tile offsets are damage not a panic
    {
        let whole = dng(DngCompression::Lj92 { tile: 32 });
        let (at, n) = tile_offsets_at(&whole);
        assert!(n > 1);
        // every tile pointing past the end, then every tile pointing into the file's header, then each one swapped
        for value in [u32::MAX, whole.len() as u32 + 1, 0, 8, (whole.len() / 2) as u32] {
            let mut bad = whole.clone();
            for i in 0..n {
                bad[at + 4 * i..at + 4 * i + 4].copy_from_slice(&value.to_le_bytes());
            }
            assert!(matches!(check_dng(&bad), DngCheck::Damaged(_)), "offsets all {value}: {:?}", check_dng(&bad));
        }
        let mut swapped = whole.clone();
        let (a, b) = (swapped[at..at + 4].to_vec(), swapped[at + 4..at + 8].to_vec());
        swapped[at..at + 4].copy_from_slice(&b);
        swapped[at + 4..at + 8].copy_from_slice(&a);
        assert!(matches!(check_dng(&swapped), DngCheck::Damaged(_)), "two tiles swapped: {:?}", check_dng(&swapped));
    }
}

/// The stored tile offsets, found in the file's bytes.
fn tile_offsets_at(bytes: &[u8]) -> (usize, usize) {
    let tiff = lcc_tiff::Tiff::parse(bytes).unwrap();
    let offsets = tiff.ifds[0].u64s(lcc_tiff::tags::TILE_OFFSETS).unwrap();
    let pattern: Vec<u8> = offsets.iter().flat_map(|o| (*o as u32).to_le_bytes()).collect();
    let at = bytes.windows(pattern.len()).position(|w| w == pattern.as_slice()).unwrap();
    (at, offsets.len())
}

#[test]
fn no_four_bytes_of_the_header_region_make_it_panic() {
    let whole = dng(DngCompression::Lj92 { tile: 32 });
    let mut bad = whole.clone();
    for i in (0..bad.len().min(4096)).step_by(4) {
        let saved = bad[i..i + 4].to_vec();
        bad[i..i + 4].copy_from_slice(&[0xFF; 4]);
        let _ = check_dng(&bad);
        bad[i..i + 4].copy_from_slice(&saved);
    }
}

#[test]
fn a_file_without_a_digest_is_unverifiable_not_damaged() {
    // (the lossy writer leaves the digest out; the lossy branch itself is pinned by
    // `layouts_the_digest_does_not_cover_are_unverifiable_even_with_a_wrong_digest`, which gives such files a digest)
    let opts = DngWriteOptions { compression: DngCompression::LossyJpeg { tile: 32, quality: 90, long_edge: None }, ..Default::default() };
    let bytes = write_dng(&image(64, 48), &opts).unwrap();
    assert!(matches!(check_dng(&bytes), DngCheck::Unverifiable(_)), "{:?}", check_dng(&bytes));
}

// --- the verdict logic, file by file -----------------------------------------------------------------------------
//
// The writer emits only the older `RawImageDigest`, so the fixtures below are built tag by tag: a single-IFD DNG whose
// digests are computed here, independently of the code under test, from the documented rules (module docs of
// `lcc_raw::dngdigest`).

use lcc_tiff::tags::{self as t, compression, photometric};
use lcc_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value};

/// What a fixture DNG is made of.
#[derive(Clone)]
struct Fx {
    w: usize,
    h: usize,
    cpp: usize,
    bits: u16,
    compression: u16,
    /// `Some((tw, th))`: tiles of that size, else one strip per image.
    tiles: Option<(usize, usize)>,
    dng_version: bool,
    photometric: u16,
    /// Extra raw-IFD tags.
    tags: Vec<(u16, Value)>,
    /// Replaces the packed samples as the image data (for a compression this file has no encoder for).
    payload: Option<Vec<u8>>,
}

impl Fx {
    fn new(w: usize, h: usize, cpp: usize, bits: u16) -> Fx {
        Fx {
            w,
            h,
            cpp,
            bits,
            compression: compression::NONE,
            tiles: None,
            dng_version: true,
            photometric: photometric::CFA,
            tags: vec![],
            payload: None,
        }
    }
    fn with(mut self, tag: u16, v: Value) -> Fx {
        self.tags.push((tag, v));
        self
    }
    /// A deterministic picture of `bits`-bit samples.
    fn samples(&self) -> Vec<u16> {
        let levels = 1u64 << self.bits;
        (0..self.w * self.h * self.cpp).map(|i| ((i as u64 * 2_654_435 + (i / self.w) as u64 * 977 + 5) % levels) as u16).collect()
    }
}

/// `rows` of `row_len` samples packed MSB first at `bits` bits (16 bits: little-endian words), every row ending on a byte.
fn pack(samples: &[u16], row_len: usize, bits: u16) -> Vec<u8> {
    let mut out = Vec::new();
    for row in samples.chunks(row_len) {
        if bits == 16 {
            row.iter().for_each(|s| out.extend_from_slice(&s.to_le_bytes()));
            continue;
        }
        let (mut acc, mut n) = (0u32, 0u32);
        for &s in row {
            acc = (acc << bits) | u32::from(s);
            n += u32::from(bits);
            while n >= 8 {
                out.push((acc >> (n - 8)) as u8);
                n -= 8;
            }
            acc &= (1 << n) - 1;
        }
        if n > 0 {
            out.push((acc << (8 - n)) as u8);
        }
    }
    out
}

/// The DNG: `samples` stored per `fx`, the stored digests as given.
fn build(fx: &Fx, samples: &[u16], new: Option<&[u8]>, old: Option<&[u8]>) -> Vec<u8> {
    let mut ifd = IfdBuilder::new();
    if fx.dng_version {
        ifd.set(t::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]));
    }
    for (tag, v) in [
        (t::NEW_SUBFILE_TYPE, Value::Long(vec![0])),
        (t::IMAGE_WIDTH, Value::Long(vec![fx.w as u32])),
        (t::IMAGE_LENGTH, Value::Long(vec![fx.h as u32])),
        (t::BITS_PER_SAMPLE, Value::Short(vec![fx.bits; fx.cpp])),
        (t::SAMPLES_PER_PIXEL, Value::Short(vec![fx.cpp as u16])),
        (t::PHOTOMETRIC, Value::Short(vec![fx.photometric])),
        (t::COMPRESSION, Value::Short(vec![fx.compression])),
    ] {
        ifd.set(tag, v);
    }
    for (tag, v) in &fx.tags {
        ifd.set(*tag, v.clone());
    }
    if let Some(d) = new {
        ifd.set(lcc_raw::dngdigest::NEW_RAW_IMAGE_DIGEST, Value::Byte(d.to_vec()));
    }
    if let Some(d) = old {
        ifd.set(lcc_raw::dngdigest::RAW_IMAGE_DIGEST, Value::Byte(d.to_vec()));
    }
    let row = fx.w * fx.cpp;
    match (fx.tiles, &fx.payload) {
        (_, Some(p)) => {
            ifd.set_image(ImageData::Strips { rows_per_strip: fx.h as u32, strips: vec![p.clone()] });
        }
        (None, None) => {
            ifd.set_image(ImageData::Strips { rows_per_strip: fx.h as u32, strips: vec![pack(samples, row, fx.bits)] });
        }
        (Some((tw, th)), None) => {
            // every tile is its nominal size: the part outside the image is zeros
            let (across, down) = (fx.w.div_ceil(tw), fx.h.div_ceil(th));
            let mut tiles = Vec::new();
            for ty in 0..down {
                for tx in 0..across {
                    let mut tile = vec![0u16; tw * th * fx.cpp];
                    for y in 0..th.min(fx.h.saturating_sub(ty * th)) {
                        for x in 0..tw.min(fx.w.saturating_sub(tx * tw)) {
                            for k in 0..fx.cpp {
                                tile[(y * tw + x) * fx.cpp + k] = samples[((ty * th + y) * fx.w + tx * tw + x) * fx.cpp + k];
                            }
                        }
                    }
                    tiles.push(pack(&tile, tw * fx.cpp, fx.bits));
                }
            }
            ifd.set_image(ImageData::Tiles { tile_width: tw as u32, tile_height: th as u32, tiles });
        }
    }
    TiffWriter::new(ByteOrder::Little, false).write(&[ifd]).unwrap()
}

/// The little-endian 16-bit bytes of `samples[rows][cols]` of a `w`-wide picture with `cpp` samples a pixel.
fn le_bytes(samples: &[u16], w: usize, cpp: usize, rows: std::ops::Range<usize>, cols: std::ops::Range<usize>) -> Vec<u8> {
    let mut out = Vec::new();
    for y in rows {
        for x in cols.clone() {
            for k in 0..cpp {
                out.extend_from_slice(&samples[(y * w + x) * cpp + k].to_le_bytes());
            }
        }
    }
    out
}

/// `RawImageDigest` as the specification defines it: the MD5 of all samples as 16-bit little-endian words.
fn old_digest(fx: &Fx, samples: &[u16]) -> [u8; 16] {
    lcc_hash::md5_bytes(&le_bytes(samples, fx.w, fx.cpp, 0..fx.h, 0..fx.w)).0
}

/// `NewRawImageDigest` as the module docs describe it: the MD5 of the MD5s of the `tw x th` tiles in row-major order, each
/// tile clipped at the picture's right and bottom edge and hashed as its rows of 16-bit little-endian samples.
fn new_digest(fx: &Fx, samples: &[u16], tw: usize, th: usize) -> [u8; 16] {
    let mut outer = Vec::new();
    for ty in (0..fx.h).step_by(th) {
        for tx in (0..fx.w).step_by(tw) {
            let bytes = le_bytes(samples, fx.w, fx.cpp, ty..(ty + th).min(fx.h), tx..(tx + tw).min(fx.w));
            outer.extend_from_slice(&lcc_hash::md5_bytes(&bytes).0);
        }
    }
    lcc_hash::md5_bytes(&outer).0
}

/// `bytes` with one sample byte of the picture (the middle byte of the file) changed.
fn flip_middle(mut bytes: Vec<u8>) -> Vec<u8> {
    let at = bytes.len() / 2;
    bytes[at] ^= 0x01;
    bytes
}

fn is_unverifiable(c: &DngCheck) -> bool {
    matches!(c, DngCheck::Unverifiable(_))
}

#[test]
fn the_new_digest_over_256_tiles_is_intact_for_every_one_sample_depth_over_8_bits() {
    // wider than 256, so two tiles across: a tile size that is not 256 gives another digest
    for bits in [9u16, 12, 16] {
        let fx = Fx::new(300, 20, 1, bits);
        let s = fx.samples();
        let bytes = build(&fx, &s, Some(&new_digest(&fx, &s, 256, 256)), None);
        assert_eq!(check_dng(&bytes), DngCheck::Intact(DigestKind::NewRawImage), "{bits} bits");
        // an 8-bit digest over the other tile size does not match: shown below that a wrong tiling is not intact
        let wrong = build(&fx, &s, Some(&new_digest(&fx, &s, 128, 128)), None);
        assert!(!matches!(check_dng(&wrong), DngCheck::Intact(_)), "{bits} bits, digest over 128-px tiles");
    }
}

#[test]
fn the_file_s_own_tiling_is_also_tried() {
    // 96 x 70 in 32 x 32 tiles: a digest over the file's tiles is accepted (it differs from the 256 one), and an
    // arbitrary other tiling is not
    let fx = Fx { tiles: Some((32, 32)), ..Fx::new(96, 70, 1, 16) };
    let s = fx.samples();
    assert_ne!(new_digest(&fx, &s, 32, 32), new_digest(&fx, &s, 256, 256), "premise: the tilings give different digests");
    assert_eq!(check_dng(&build(&fx, &s, Some(&new_digest(&fx, &s, 32, 32)), None)), DngCheck::Intact(DigestKind::NewRawImage));
    assert_eq!(check_dng(&build(&fx, &s, Some(&new_digest(&fx, &s, 256, 256)), None)), DngCheck::Intact(DigestKind::NewRawImage));
    assert!(matches!(check_dng(&build(&fx, &s, Some(&new_digest(&fx, &s, 16, 16)), None)), DngCheck::Damaged(_)));
}

#[test]
fn a_strip_file_is_not_tried_with_a_tile_size_it_does_not_have() {
    // 200 x 10 in one strip: the 256 tiling is one tile; a 128 tiling (two tiles across) would be another digest
    let fx = Fx::new(200, 10, 1, 16);
    let s = fx.samples();
    assert!(matches!(check_dng(&build(&fx, &s, Some(&new_digest(&fx, &s, 128, 128)), None)), DngCheck::Damaged(_)));
}

#[test]
fn a_new_digest_mismatch_is_damage_only_for_one_sample_over_8_bits() {
    let bad = |fx: &Fx| {
        let s = fx.samples();
        let good = new_digest(fx, &s, 256, 256);
        let mut wrong = s.clone();
        wrong[0] ^= 1;
        // the digest is of the good samples; the file holds the changed ones
        (build(fx, &wrong, Some(&good), None), build(fx, &s, Some(&good), None))
    };
    for bits in [9u16, 10, 12, 14, 16] {
        let (damaged, intact) = bad(&Fx::new(40, 30, 1, bits));
        assert!(matches!(check_dng(&damaged), DngCheck::Damaged(_)), "{bits} bits: {:?}", check_dng(&damaged));
        assert_eq!(check_dng(&intact), DngCheck::Intact(DigestKind::NewRawImage), "{bits} bits");
    }
    // 8 bits is not the layout the algorithm was compared on: the same mismatch is no verdict (the 8-bit digest is of the
    // samples as 16-bit words too, so the good file is intact here)
    let (damaged, intact) = bad(&Fx::new(40, 30, 1, 8));
    assert!(is_unverifiable(&check_dng(&damaged)), "8 bits: {:?}", check_dng(&damaged));
    assert_eq!(check_dng(&intact), DngCheck::Intact(DigestKind::NewRawImage));
    // several samples a pixel likewise, at 16 bits
    let (damaged, _) = bad(&Fx::new(40, 30, 3, 16));
    assert!(is_unverifiable(&check_dng(&damaged)), "3 samples: {:?}", check_dng(&damaged));
}

#[test]
fn the_older_digest_of_every_layout_is_trusted_for_damage() {
    for (cpp, bits) in [(1usize, 8u16), (1, 16), (3, 16), (1, 12)] {
        let fx = Fx::new(40, 30, cpp, bits);
        let s = fx.samples();
        let good = old_digest(&fx, &s);
        assert_eq!(check_dng(&build(&fx, &s, None, Some(&good))), DngCheck::Intact(DigestKind::RawImage), "{cpp} x {bits}");
        let mut wrong = s.clone();
        wrong[7] ^= 1;
        assert!(matches!(check_dng(&build(&fx, &wrong, None, Some(&good))), DngCheck::Damaged(_)), "{cpp} x {bits}");
    }
}

#[test]
fn two_digests_resolve_to_the_strongest_evidence() {
    let fx = Fx::new(40, 30, 1, 16);
    let s = fx.samples();
    let (new, old) = (new_digest(&fx, &s, 256, 256), old_digest(&fx, &s));
    let (not_new, not_old) = ([new[0] ^ 1; 16], [old[0] ^ 1; 16]);
    // the new digest matching is intact whatever the old says
    assert_eq!(check_dng(&build(&fx, &s, Some(&new), Some(&not_old))), DngCheck::Intact(DigestKind::NewRawImage));
    // the old matching (the specification's own, not inferred) is intact whatever the new says: pinned as deliberate
    assert_eq!(check_dng(&build(&fx, &s, Some(&not_new), Some(&old))), DngCheck::Intact(DigestKind::RawImage));
    // neither matching is damage
    assert!(matches!(check_dng(&build(&fx, &s, Some(&not_new), Some(&not_old))), DngCheck::Damaged(_)));
    // neither matching, and the only trusted one the old digest, of a layout the new one does not cover: still damage
    let eight = Fx::new(40, 30, 1, 8);
    let s8 = eight.samples();
    assert!(matches!(check_dng(&build(&eight, &s8, Some(&[1; 16]), Some(&[2; 16]))), DngCheck::Damaged(_)));
    // a new digest of an uncovered layout alone is no verdict
    assert!(is_unverifiable(&check_dng(&build(&eight, &s8, Some(&[1; 16]), None))));
}

#[test]
fn layouts_the_digest_does_not_cover_are_unverifiable_even_with_a_wrong_digest() {
    let base = Fx::new(40, 30, 1, 16);
    let s = base.samples();
    let wrong = [9u8; 16];
    let check = |fx: &Fx, payload: Option<Vec<u8>>| {
        let fx = Fx { payload, ..fx.clone() };
        check_dng(&build(&fx, &s, Some(&wrong), Some(&wrong)))
    };
    // control: this layout with a wrong digest is damage
    assert!(matches!(check(&base, None), DngCheck::Damaged(_)));
    let garbage = Some(vec![0u8; 64]);
    // lossy compressions
    for c in [compression::LOSSY_JPEG, compression::JPEG_XL] {
        let r = check(&Fx { compression: c, ..base.clone() }, garbage.clone());
        assert!(is_unverifiable(&r), "compression {c}: {r:?}");
    }
    // VC-5 (GoPro GPR): only the DNG decoder reads it, so the digest check's read says unsupported
    let r = check(&Fx { compression: compression::VC5, ..base.clone() }, garbage.clone());
    assert!(is_unverifiable(&r), "VC-5: {r:?}");
    // a DCT stream under compression 7 (Blackmagic's lossy CinemaDNG): SOI + a baseline SOF
    let dct = vec![0xff, 0xd8, 0xff, 0xc0, 0, 11, 8, 0, 30, 0, 40, 1, 1, 0x11, 0];
    let r = check(&Fx { compression: compression::JPEG, ..base.clone() }, Some(dct));
    assert!(is_unverifiable(&r), "DCT in compression 7: {r:?}");
    // floating-point samples
    let float = Fx::new(40, 30, 1, 32).with(t::SAMPLE_FORMAT, Value::Short(vec![3]));
    // (a strip too short to read: the verdict comes from the layout, before any read of it)
    let r = check(&float, Some(vec![0u8; 12]));
    assert!(is_unverifiable(&r), "float: {r:?}");
    // interleaved storage, either axis; a factor of 1 is no interleave
    for tag in [t::ROW_INTERLEAVE_FACTOR, t::COLUMN_INTERLEAVE_FACTOR] {
        let r = check(&base.clone().with(tag, Value::Short(vec![2])), None);
        assert!(is_unverifiable(&r), "interleave tag {tag}: {r:?}");
        let r = check(&base.clone().with(tag, Value::Short(vec![1])), None);
        assert!(matches!(r, DngCheck::Damaged(_)), "interleave factor 1 on {tag}: {r:?}");
    }
    // a compression no reader here knows: unsupported is not damaged
    let r = check(&Fx { compression: 12345, ..base.clone() }, garbage);
    assert!(is_unverifiable(&r), "unsupported compression: {r:?}");
}

#[test]
fn a_layout_over_the_decoder_s_size_limit_is_unverifiable_not_damaged() {
    // 60000 x 60000 samples are over what any decode allows: a limit, not damage to the file
    let fx = Fx { payload: Some(vec![0u8; 64]), ..Fx::new(60_000, 60_000, 1, 16) };
    let r = check_dng(&build(&fx, &[], Some(&[1; 16]), Some(&[2; 16])));
    assert!(is_unverifiable(&r), "{r:?}");
}

#[test]
fn a_truncated_strip_is_damage_whatever_the_layout() {
    let fx = Fx::new(40, 30, 1, 16);
    let s = fx.samples();
    let bytes = build(&fx, &s, None, Some(&old_digest(&fx, &s)));
    assert_eq!(check_dng(&bytes), DngCheck::Intact(DigestKind::RawImage));
    // the file ends in the middle of the strip
    assert!(matches!(check_dng(&bytes[..bytes.len() - 300]), DngCheck::Damaged(_)), "{:?}", check_dng(&bytes[..bytes.len() - 300]));
}

#[test]
fn a_file_without_a_dng_version_or_a_raw_image_has_its_own_verdict() {
    let fx = Fx::new(40, 30, 1, 16);
    let s = fx.samples();
    let digest = old_digest(&fx, &s);
    // not a DNG: nothing to say
    let r = check_dng(&build(&Fx { dng_version: false, ..fx.clone() }, &s, None, Some(&digest)));
    assert!(is_unverifiable(&r), "{r:?}");
    // a DNG without a full-resolution raw image is a broken one
    let r = check_dng(&build(&Fx { photometric: photometric::RGB, ..fx.clone() }, &s, None, Some(&digest)));
    assert!(matches!(r, DngCheck::Damaged(_)), "{r:?}");
}

#[test]
fn a_malformed_digest_tag_is_told_from_an_absent_one_and_a_good_one_still_counts() {
    let fx = Fx::new(40, 30, 1, 16);
    let s = fx.samples();
    let good = old_digest(&fx, &s);
    let absent = check_dng(&build(&fx, &s, None, None));
    let short = check_dng(&build(&fx, &s, None, Some(&good[..15])));
    let long = check_dng(&build(&fx, &s, Some(&[0u8; 17]), None));
    for r in [&absent, &short, &long] {
        assert!(is_unverifiable(r), "{r:?}");
    }
    let (DngCheck::Unverifiable(a), DngCheck::Unverifiable(b), DngCheck::Unverifiable(c)) = (&absent, &short, &long) else { return };
    assert_ne!(a, b, "a malformed tag reads differently from none");
    assert_ne!(b, c, "and says which tag size it saw");
    // a malformed new digest beside a good old one: the old one decides
    assert_eq!(check_dng(&build(&fx, &s, Some(&[0u8; 17]), Some(&good))), DngCheck::Intact(DigestKind::RawImage));
}

/// DJI Mavic 3: `StripByteCounts` counts the active columns, the strip holds the whole width. The digest check reads the
/// strip as the decoder does, so a healthy file reads intact (it hashed a short, zero-filled raster before).
#[test]
fn an_understated_strip_is_read_in_full_by_the_digest_check() {
    let fx = Fx::new(8, 4, 1, 16).with(t::ACTIVE_AREA, Value::Long(vec![0, 0, 4, 6]));
    let s = fx.samples();
    let mut bytes = build(&fx, &s, None, Some(&old_digest(&fx, &s)));
    // the writer counts the real bytes: understate that one count (6 of the 8 columns), a LONG in the IFD
    let count = (8u32 * 4 * 2).to_le_bytes();
    let at = bytes.windows(4).position(|w| w == count).unwrap();
    bytes[at..at + 4].copy_from_slice(&(6u32 * 4 * 2).to_le_bytes());
    assert_eq!(check_dng(&bytes), DngCheck::Intact(DigestKind::RawImage));
    // and it stays damage when the data really is wrong
    assert!(matches!(check_dng(&flip_middle(bytes)), DngCheck::Damaged(_)));
}
