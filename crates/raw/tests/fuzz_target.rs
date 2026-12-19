//! Fuzz target `raw` (`cargo xtask fuzz raw`): mutated DNGs (uncompressed, LJ92, lossy), a FITS file and corpus raws
//! through probe, preview, decode (whole and reduced) and a small develop. A short run in `cargo test`; time-boxed long runs
//! under `LCC_FUZZ_SECS` (see `lcc-fuzzkit`). Crash inputs go into `tests/it/robust.rs`'s tables.

use lcc_raw::{BlackLevel, Cfa, ColorData, DngCompression, DngWriteOptions, Method, OpcodeLists, Orientation, RawData, RawFormat, RawImage, Rect};

fn sample(comp: DngCompression) -> Vec<u8> {
    let (w, h) = (24usize, 16usize);
    let raw = RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16((0..w * h).map(|i| (i * 97 % 4000) as u16).collect()),
        cfa: Some(Cfa::bayer("RGGB").unwrap()),
        bits: 12,
        black: BlackLevel::uniform(64.0),
        white: vec![4095.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Orientation::Normal,
        color: ColorData::default(),
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata: Default::default(),
        lens_metadata: Default::default(),
    };
    lcc_raw::write_dng(&raw, &DngWriteOptions { compression: comp, ..Default::default() }).unwrap()
}

/// A 16-bit FITS colour filter array (issue #1604): one header block with the cards a mutation can reach, then
/// the samples.
fn fits() -> Vec<u8> {
    let (w, h) = (8usize, 6usize);
    let kw = |name: &str, value: i32| format!("{:<80}", format!("{name:<8}= {value:>20}"));
    let cards = [
        format!("{:<80}", "SIMPLE  =                    T"),
        kw("BITPIX", 16),
        kw("NAXIS", 2),
        kw("NAXIS1", w as i32),
        kw("NAXIS2", h as i32),
        kw("BZERO", 32768),
        format!("{:<80}", "BAYERPAT= 'RGGB    '"),
    ];
    let mut out: Vec<u8> = cards.iter().flat_map(|c| c.as_bytes().iter().copied()).collect();
    out.extend_from_slice(b"END");
    out.resize(2880, b' ');
    out.extend((0..w * h).flat_map(|i| (((i * 997 % 60000 + 500) as i32 - 32768) as i16).to_be_bytes()));
    out
}

#[test]
fn fuzz_target() {
    let seeds = [
        sample(DngCompression::Uncompressed),
        sample(DngCompression::Lj92 { tile: 16 }),
        sample(DngCompression::LossyJpeg { tile: 16, quality: 80, long_edge: None }),
        b"II*\0\x10\0\0\0CR\x02\0".to_vec(),
        fits(),
    ];
    let exts = [
        "dng", "cr2", "cr3", "crw", "nef", "nrw", "arw", "srf", "sr2", "raf", "orf", "rw2", "pef", "srw", "3fr", "iiq", "x3f", "erf", "mos", "kdc",
        "dcr", "mrw", "gpr", "fits",
    ];
    lcc_fuzzkit::run_target("raw", &seeds, &exts, 300, |bytes| {
        let _ = lcc_raw::probe(bytes);
        let _ = lcc_raw::embedded_preview(bytes);
        // a thumbnail's reduced decode (a C-RAW CR3's coarsest wavelet levels; a merged DNG's smaller copy)
        let _ = lcc_raw::reduces_for(bytes, 512);
        let _ = lcc_raw::decode_reduced(bytes, 512);
        if let Ok(img) = lcc_raw::decode(bytes)
            && img.width.saturating_mul(img.height) <= 1 << 16
        {
            let _ = img.develop(Method::Ahd);
            let xy = lcc_raw::color::as_shot_white_xy(&img);
            let _ = lcc_raw::color::camera_transform(&img, xy);
        }
    });
}
