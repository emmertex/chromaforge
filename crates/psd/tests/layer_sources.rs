//! Which layers a file with both a layer section and a global layer block has, and that saving it
//! keeps both.

use lcc_psd::file::merged_alpha_in_section;
use lcc_psd::{ColorMode, Compression, LayerInfoPlacement, PsdFile, TaggedBlock, Version, testgen};

/// A 16-bit PSD whose layers are in its `Lr16` block.
fn deep() -> PsdFile {
    testgen::layered(Version::Psd, ColorMode::Rgb, 16, Compression::Raw)
}

/// The data of the `Lr16` block `file` is written with.
fn block_data(file: &PsdFile) -> Vec<u8> {
    let bytes = file.to_bytes().unwrap();
    let at = bytes.windows(8).position(|w| w == b"8BIMLr16").unwrap() + 8;
    let len = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    bytes[at + 4..at + 4 + len].to_vec()
}

/// [`deep`] with one layer of its own in the layer section, and `block` as its `Lr16` block.
fn with_section_layer(block: Vec<u8>) -> PsdFile {
    let mut file = deep();
    let info = file.layer_info.as_mut().unwrap();
    info.layers.truncate(1);
    info.layers[0].name = b"in the section".to_vec();
    info.layers[0].blocks.retain(|b| &b.key != b"luni");
    file.layer_info_placement = LayerInfoPlacement::Section;
    file.global_blocks.insert(0, TaggedBlock::new(*b"Lr16", block));
    file
}

fn section_of(bytes: &[u8]) -> &[u8] {
    let u32_at = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let resources = 30 + u32_at(26);
    let at = resources + 4 + u32_at(resources);
    &bytes[at + 4..at + 4 + u32_at(at)]
}

#[test]
fn a_deep_file_with_its_layers_in_layr_has_them() {
    let mut file = deep();
    let LayerInfoPlacement::GlobalBlock { key, .. } = &mut file.layer_info_placement else { panic!("layers in a block") };
    *key = *b"Layr";
    let bytes = file.to_bytes().unwrap();
    let parsed = PsdFile::from_bytes(&bytes).unwrap();
    assert_eq!(parsed.layers(), file.layers());
    assert_eq!(parsed.to_bytes().unwrap(), bytes);
    assert_eq!(merged_alpha_in_section(&parsed.header, section_of(&bytes), false), parsed.merged_has_alpha());
}

#[test]
fn an_unreadable_block_leaves_the_sections_layers_and_is_reported() {
    let file = with_section_layer(vec![255]);
    let bytes = file.to_bytes().unwrap();
    let parsed = PsdFile::from_bytes(&bytes).unwrap();
    assert_eq!(parsed.layers(), file.layers());
    let (block, _) = parsed.unreadable_layer_block().expect("the block's loss is reported");
    assert_eq!(&block.key, b"Lr16");
    assert_eq!(parsed.to_bytes().unwrap(), bytes);
}

#[test]
fn saving_keeps_the_sections_layers_beside_the_blocks() {
    let file = with_section_layer(block_data(&deep()));
    let bytes = file.to_bytes().unwrap();
    let parsed = PsdFile::from_bytes(&bytes).unwrap();
    assert_eq!(parsed.layers(), deep().layers(), "the depth's block holds the layers");
    assert_eq!(parsed.to_bytes().unwrap(), bytes);
}

#[test]
fn writing_reserves_the_whole_file() {
    let mut file = testgen::small(Version::Psd, Compression::Raw);
    file.global_blocks.push(TaggedBlock::new(*b"Patt", vec![1; 300_000]));
    file.resources.push(lcc_psd::ImageResource::new(4000, vec![2; 100_000]));
    let out = file.to_bytes().unwrap();
    // grown once past the reservation, the buffer would be about twice the file
    assert!(out.capacity() - out.len() <= 4096, "{} bytes for {}", out.capacity(), out.len());
}
