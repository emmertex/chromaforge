//! The codecs on the files of the test corpus (`cargo xtask corpus --download`): the JPEG photos decode, and
//! every raw is recognised as one. Each test skips cleanly without them.

use lcc_codecs::*;
use lcc_testkit::corpus;

#[test]
fn corpus_photos_decode() {
    let photos = corpus::each_file("people", |_, path| {
        let bytes = std::fs::read(path).unwrap();
        let f = sniff(&bytes);
        assert!(f.is_some_and(|f| f.can_decode()), "sniffed {f:?}");
        let d = decode(&bytes, DecodeOptions::default()).unwrap();
        assert!(d.width > 0 && d.height > 0);
        assert!(d.image.data.iter().all(|px| px.iter().all(|v| v.is_finite())), "non-finite");
        let t = decode_thumbnail(&bytes, 256).unwrap();
        assert!(t.image.width <= 256 && t.image.height <= 256);
    });
    eprintln!("{photos} corpus photos decoded");
}

#[test]
fn corpus_raw_is_routed() {
    corpus::each_file("raw", |_, path| {
        let f = sniff(&std::fs::read(path).unwrap());
        assert!(f.is_some_and(|f| f.is_raw()), "sniffed {f:?}");
    });
}
