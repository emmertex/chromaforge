//! HEIF / HEIC decode (read-only) via optional `lcc-heif` (`heif` feature, off by default for HEVC
//! patent policy). Container transforms (`irot`/`imir`/`clap`) are applied on decode, so
//! `orientation` is always 1 (EXIF orientation mirrors container and must not be applied twice).

#[cfg(feature = "heif")]
use crate::convert::{Buf, Meta, Model, Raw, check_size, finish};
use crate::{DecodeOptions, Decoded, Error, Format, Result};

const F: Format = Format::Heif;

#[cfg(not(feature = "heif"))]
pub(crate) const NOT_IN_BUILD: &str = "HEIC/HEIF support isn't included in this build";

#[cfg(not(feature = "heif"))]
pub(crate) fn decode(_bytes: &[u8], _opts: &DecodeOptions) -> Result<Decoded> {
    Err(Error::Unsupported(F, NOT_IN_BUILD))
}

#[cfg(not(feature = "heif"))]
pub(crate) fn header(_bytes: &[u8]) -> Result<(u32, u32, u16)> {
    Err(Error::Unsupported(F, NOT_IN_BUILD))
}

#[cfg(feature = "heif")]
fn err(e: lcc_heif::Error) -> Error {
    match e {
        lcc_heif::Error::Unsupported(why) => Error::Unsupported(F, why),
        lcc_heif::Error::Limit(m) | lcc_heif::Error::Malformed(m) => Error::Malformed(F, m),
    }
}

/// Returns `(width, height, 1)` from container without decoding pixels.
#[cfg(feature = "heif")]
pub(crate) fn header(bytes: &[u8]) -> Result<(u32, u32, u16)> {
    let info = lcc_heif::probe(bytes).map_err(err)?;
    check_size(F, info.width.into(), info.height.into(), &DecodeOptions::default())?;
    Ok((info.width, info.height, 1))
}

#[cfg(feature = "heif")]
pub(crate) fn decode(bytes: &[u8], opts: &DecodeOptions) -> Result<Decoded> {
    let info = lcc_heif::probe(bytes).map_err(err)?;
    check_size(F, info.width.into(), info.height.into(), opts)?;
    let options = lcc_heif::Options { max_pixels: opts.max_pixels, apply_transforms: true };
    // Use embedded thumbnail (e.g. iPhone 320×240) when `max_size` is smaller than full image.
    let thumb = match opts.max_size {
        Some((mw, mh)) if mw > 0 && mh > 0 && mw.max(mh) < info.width.max(info.height) => {
            lcc_heif::decode_thumbnail(bytes, mw.max(mh), &options).ok().flatten().filter(|t| {
                let aspect = |w: u32, h: u32| w as f64 / h.max(1) as f64;
                (aspect(t.width, t.height) / aspect(info.width, info.height) - 1.0).abs() < 0.01
            })
        }
        _ => None,
    };
    let mut decoded = match thumb {
        Some(t) => t,
        None => lcc_heif::decode(bytes, &options).map_err(err)?,
    };
    let raw = Raw {
        width: decoded.width as usize,
        height: decoded.height as usize,
        model: Model::Rgb,
        alpha: decoded.has_alpha,
        premultiplied: false,
        buf: Buf::U16(std::mem::take(&mut decoded.data)),
        bit_depth: decoded.bit_depth,
    };
    let c = decoded.colour;
    let meta = Meta {
        icc: decoded.icc,
        exif: decoded.exif,
        xmp: decoded.xmp,
        orientation: Some(1),
        hint: crate::space::SourceSpace::from_cicp(c.primaries, c.transfer),
        ..Default::default()
    };
    finish(F, raw, meta, (info.width, info.height), opts)
}

#[cfg(test)]
mod tests {
    use crate::Format;

    #[cfg(not(feature = "heif"))]
    const HEIC_HEADER: &[u8] = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic";

    #[cfg(not(feature = "heif"))]
    #[test]
    fn without_the_feature_heif_is_a_clear_unsupported_error() {
        let r = crate::decode(HEIC_HEADER, crate::DecodeOptions::default());
        assert!(matches!(&r, Err(crate::Error::Unsupported(Format::Heif, why)) if why.contains("isn't included in this build")), "{r:?}");
        let h = crate::read_header(HEIC_HEADER);
        assert!(matches!(&h, Err(crate::Error::Unsupported(Format::Heif, why)) if why.contains("isn't included in this build")), "{h:?}");
    }

    /// Fuzz regression: malformed box caused heic-rs 0.1.1 OOB slice (`boxes.rs:130`).
    #[cfg(feature = "heif")]
    const HEIC_RS_BOX_PANIC: [u8; 72] = [
        0x00, 0x00, 0x00, 0x24, 0x66, 0x74, 0x79, 0x70, 0x68, 0x65, 0x69, 0x63, 0x00, 0x00, 0x00, 0x00, 0x6d, 0x69, 0x66, 0x31, 0x4d, 0x69, 0x50,
        0x72, 0x6d, 0x69, 0x61, 0x66, 0x4d, 0x69, 0x48, 0x42, 0x72, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x6d, 0x65, 0x74, 0x61, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x75, 0x75, 0x69, 0x64, 0x00, 0x00, 0x00, 0x00, 0x03, 0x08, 0x08, 0x08, 0x00, 0x03, 0x01, 0x03, 0x70,
        0x00, 0xa8, 0x00,
    ];

    #[cfg(feature = "heif")]
    #[test]
    fn a_heic_rs_panic_is_a_malformed_error() {
        let r = crate::decode(&HEIC_RS_BOX_PANIC, crate::DecodeOptions::default());
        assert!(matches!(&r, Err(crate::Error::Malformed(Format::Heif, _))), "{r:?}");
        assert!(crate::read_header(&HEIC_RS_BOX_PANIC).is_err());
    }

    #[cfg(feature = "heif")]
    #[test]
    fn the_header_probe_holds_the_pixel_limit() {
        let grey = |_: u32, _: u32| [128u16; 3];
        let mut file = lcc_heif::testdata::build(&lcc_heif::testdata::Spec::new(64, 64, &grey));
        // the grid's `ispe` (after the tile's) states the displayed size: version and flags, width, height
        let at = file.windows(4).rposition(|w| w == b"ispe").unwrap() + 8;
        file[at..at + 4].copy_from_slice(&30_000u32.to_be_bytes());
        file[at + 4..at + 8].copy_from_slice(&20_000u32.to_be_bytes());
        assert!(matches!(crate::decode(&file, crate::DecodeOptions::default()), Err(crate::Error::TooLarge(..))));
        assert!(matches!(crate::read_header(&file), Err(crate::Error::TooLarge(..))));
    }

    #[cfg(feature = "heif")]
    #[test]
    fn an_image_sequence_is_unsupported() {
        // An ftyp with no meta box: a video track, not a still.
        let r = crate::decode(b"\0\0\0\x18ftypmsf1\0\0\0\0msf1hevc", crate::DecodeOptions::default());
        assert!(matches!(&r, Err(crate::Error::Unsupported(Format::Heif, why)) if why.contains("sequence")), "{r:?}");
    }
}
