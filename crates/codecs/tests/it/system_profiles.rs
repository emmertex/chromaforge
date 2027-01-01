//! The ICC profiles that come with the operating system.

use lcc_codecs::*;
use std::path::Path;

/// Parse the OS-provided ICC profiles when present (macOS ColorSync; read-only, nothing copied).
#[test]
fn system_icc_profiles() {
    use lcc_codecs::icc::{IccColorModel, IccKind, parse};
    let dir = Path::new("/System/Library/ColorSync/Profiles");
    if !dir.is_dir() {
        lcc_testkit::skip!(System, "no system ICC profiles");
        return;
    }
    let expect = [
        ("sRGB Profile.icc", Some(NamedSpace::Srgb)),
        ("Display P3.icc", Some(NamedSpace::DisplayP3)),
        ("AdobeRGB1998.icc", Some(NamedSpace::AdobeRgb)),
        ("ROMM RGB.icc", Some(NamedSpace::ProPhoto)),
        ("ITU-2020.icc", Some(NamedSpace::Rec2020)),
    ];
    for (name, named) in expect {
        let Ok(b) = std::fs::read(dir.join(name)) else { continue };
        let info = parse(&b).unwrap_or_else(|| panic!("{name}"));
        assert_eq!(info.named, named, "{name}");
        assert!(matches!(info.kind, IccKind::MatrixTrc { .. }), "{name}");
    }
    if let Ok(b) = std::fs::read(dir.join("Generic CMYK Profile.icc")) {
        let info = parse(&b).unwrap();
        assert_eq!(info.model, IccColorModel::Cmyk);
        assert_eq!(info.kind, IccKind::NeedsCms);
        // CMYK TIFF tagged with it: paper white stays near white, 100% K near black.
        use tiff::encoder::{TiffEncoder, colortype};
        let mut cur = std::io::Cursor::new(Vec::new());
        {
            let mut enc = TiffEncoder::new(&mut cur).unwrap();
            let mut im = enc.new_image::<colortype::CMYK8>(2, 1).unwrap();
            im.encoder().write_tag(tiff::tags::Tag::IccProfile, &b[..]).unwrap();
            im.write_data(&[0u8, 0, 0, 0, 0, 0, 0, 255]).unwrap();
        }
        let d = decode(&cur.into_inner(), DecodeOptions::default()).unwrap();
        assert_eq!(d.space.origin, SpaceOrigin::IccCms);
        let w = d.image.get(0, 0);
        let k = d.image.get(1, 0);
        assert!(w.iter().all(|&v| v > 0.8), "{w:?}");
        assert!(k.iter().all(|&v| v < 0.1), "{k:?}");
    }
    for p in std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_file()) {
        let _ = parse(&std::fs::read(&p).unwrap());
    }
}
