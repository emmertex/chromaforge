//! The writers refuse what the readers would not take back.

use lcc_psd::atn::{self, AtnAction, AtnFile, AtnItem};
use lcc_psd::descriptor::{Id, MAX_DEPTH, Value};
use lcc_psd::{Descriptor, LayerSpec, PixelData, PsdBuilder, PsdError, PsdFile, TaggedBlock, Version};

/// A descriptor with `levels` descriptors nested inside it.
fn nested(levels: usize) -> Descriptor {
    let mut d = Descriptor::new("innr");
    for _ in 0..levels {
        d = Descriptor::new("null").with("in  ", Value::Descriptor(d));
    }
    d
}

fn action_file(d: Descriptor) -> AtnFile {
    let item = AtnItem { descriptor: Some(d), ..Default::default() };
    AtnFile { actions: vec![AtnAction { items: vec![item], ..Default::default() }], ..Default::default() }
}

/// The nesting limit counts objects, not two levels an object, and the writer keeps to the
/// reader's limit.
#[test]
fn descriptors_nest_as_deep_as_the_limit_says_and_no_deeper() {
    for levels in [1, 32, 33, MAX_DEPTH - 1, MAX_DEPTH] {
        let f = action_file(nested(levels));
        let bytes = atn::write(&f).unwrap();
        assert_eq!(atn::parse(&bytes).unwrap(), f, "{levels}");
    }
    assert!(matches!(atn::write(&action_file(nested(MAX_DEPTH + 1))), Err(PsdError::LimitExceeded(_))));
    assert!(matches!(atn::write(&action_file(nested(10_000))), Err(PsdError::LimitExceeded(_))));
}

/// Length 0 says "a four-character code follows", so an empty string id cannot be written.
#[test]
fn an_empty_id_is_refused() {
    let empty_key = Descriptor::new("null").with("", Value::Integer(1));
    let empty_class = Descriptor::new("");
    let empty_enum = Descriptor::new("null").with("e   ", Value::Enumerated { type_id: Id::new("T   "), value: Id::new("") });
    let in_list = Descriptor::new("null").with("l   ", Value::List(vec![Value::Descriptor(Descriptor::new(""))]));
    for d in [empty_key, empty_class, empty_enum, in_list] {
        assert!(atn::write(&action_file(d)).is_err());
    }
}

#[test]
fn more_actions_or_steps_than_a_set_reads_back_are_refused() {
    let many_actions = |n| AtnFile { actions: vec![AtnAction::default(); n], ..Default::default() };
    assert!(atn::write(&many_actions(atn::MAX_ACTIONS)).is_ok());
    assert!(atn::write(&many_actions(atn::MAX_ACTIONS + 1)).is_err());
    let many_steps = |n| AtnFile { actions: vec![AtnAction { items: vec![AtnItem::default(); n], ..Default::default() }], ..Default::default() };
    assert!(atn::write(&many_steps(atn::MAX_ITEMS)).is_ok());
    assert!(atn::write(&many_steps(atn::MAX_ITEMS + 1)).is_err());
}

/// A 4x3 layered file of the given version.
fn small_file(version: Version) -> PsdFile {
    let mut b = PsdBuilder::new(4, 3).version(version);
    b.push_layer(LayerSpec::new("a", 0, 0, 4, 3, PixelData::Rgba8(vec![7; 48])));
    b.build().unwrap()
}

/// The channel and image bytes were encoded for the version the file had: the other one stores
/// its row lengths in another width.
#[test]
fn a_file_whose_version_was_changed_is_not_written() {
    for (from, to) in [(Version::Psd, Version::Psb), (Version::Psb, Version::Psd)] {
        let file = small_file(from);
        assert!(file.to_bytes().is_ok());

        let mut changed = file.clone();
        changed.header.version = to;
        assert!(changed.to_bytes().is_err(), "layers and merged image of a {from:?} file");

        // the merged image alone
        changed.layer_info = None;
        assert!(changed.to_bytes().is_err(), "merged image of a {from:?} file");
    }
}

#[test]
fn a_little_endian_block_is_not_put_into_a_psd() {
    for signature in [*b"MIB8", *b"46B8"] {
        let mut layer = LayerSpec::new("a", 0, 0, 1, 1, PixelData::Rgba8(vec![7; 4]));
        layer.extra_blocks.push(TaggedBlock { signature, key: *b"abcd", data: vec![1, 2, 3, 4], padding: None });
        let mut b = PsdBuilder::new(1, 1);
        b.push_layer(layer);
        assert!(b.build().is_err());
    }
}
