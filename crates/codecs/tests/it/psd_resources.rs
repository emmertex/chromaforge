//! The readers of a PSD's image resources agree with the document reader ([`lcc_psd::PsdFile`]): which block
//! signatures are walked past and read, and which of two blocks of one id answers.

use lcc_codecs::NamedSpace;
use lcc_psd::resources::{ImageResource, SIGNATURES, ids};
use lcc_psd::{PixelData, PsdBuilder, PsdFile};

fn file(resources: Vec<ImageResource>) -> Vec<u8> {
    let mut b = PsdBuilder::new(2, 1);
    b.composite(PixelData::Rgba8(vec![255; 8]));
    for r in resources {
        b = b.resource(r);
    }
    b.to_bytes().unwrap()
}

fn signed(signature: [u8; 4], id: u16, data: Vec<u8>) -> ImageResource {
    ImageResource { signature, ..ImageResource::new(id, data) }
}

fn icc(space: NamedSpace) -> Vec<u8> {
    lcc_codecs::icc::write_named(space)
}

fn xmp(title: &str) -> Vec<u8> {
    let m = lcc_meta::Metadata { title: Some(title.into()), ..Default::default() };
    lcc_meta::write_xmp(&m, None).into_bytes()
}

#[test]
fn metadata_after_a_block_of_any_signature_is_read_by_every_reader() {
    for signature in SIGNATURES {
        let name = String::from_utf8_lossy(&signature).to_string();
        let profile = icc(NamedSpace::ProPhoto);
        // the other signature on a block of no interest, and on the blocks that are read
        let bytes = file(vec![
            signed(signature, 4000, vec![1, 2, 3]),
            signed(signature, ids::ICC_PROFILE, profile.clone()),
            signed(signature, ids::XMP, xmp("kept")),
        ]);
        assert!(PsdFile::from_bytes(&bytes).is_ok(), "{name}");

        let d = lcc_codecs::decode(&bytes, Default::default()).unwrap();
        assert_eq!(d.icc.as_deref(), Some(&profile[..]), "{name}");
        assert!(d.xmp.is_some_and(|x| x.contains("kept")), "{name}");
        assert_eq!(lcc_meta::try_extract(&bytes).unwrap().title.as_deref(), Some("kept"), "{name}");
        let colour = lcc_meta::colour_source::read(&bytes).unwrap();
        assert_eq!(colour.profile, lcc_meta::colour_source::icc_description(&profile).unwrap(), "{name}");
    }
}

#[test]
fn an_unknown_signature_ends_the_walk() {
    let bytes = file(vec![signed(*b"8BIM", ids::XMP, xmp("before")), signed(*b"NOPE", ids::ICC_PROFILE, icc(NamedSpace::ProPhoto))]);
    assert!(PsdFile::from_bytes(&bytes).is_err());
    let d = lcc_codecs::decode(&bytes, Default::default()).unwrap();
    assert!(d.icc.is_none() && d.xmp.is_some());
    assert!(lcc_meta::try_extract(&bytes).is_err());
}

#[test]
fn the_first_of_two_blocks_of_one_id_answers() {
    let (first, second) = (icc(NamedSpace::ProPhoto), icc(NamedSpace::AdobeRgb));
    let bytes = file(vec![
        ImageResource::new(ids::ICC_PROFILE, first.clone()),
        ImageResource::new(ids::ICC_PROFILE, second),
        ImageResource::new(ids::XMP, xmp("first")),
        ImageResource::new(ids::XMP, xmp("second")),
    ]);
    let f = PsdFile::from_bytes(&bytes).unwrap();
    assert_eq!(f.icc_profile(), Some(&first[..]));
    let d = lcc_codecs::decode(&bytes, Default::default()).unwrap();
    assert_eq!(d.icc.as_deref(), Some(&first[..]));
    assert!(d.xmp.is_some_and(|x| x.contains("first")));
    let colour = lcc_meta::colour_source::read(&bytes).unwrap();
    assert_eq!(colour.profile, lcc_meta::colour_source::icc_description(&first).unwrap());
}

#[test]
fn a_cut_resource_section_of_mixed_signatures_is_never_a_panic() {
    let bytes = file(SIGNATURES.iter().map(|&s| signed(s, ids::XMP, b"x".to_vec())).collect());
    for end in 0..bytes.len() {
        let _ = lcc_codecs::decode(&bytes[..end], Default::default());
        let _ = lcc_meta::try_extract(&bytes[..end]);
        let _ = lcc_meta::colour_source::read(&bytes[..end]);
    }
}
