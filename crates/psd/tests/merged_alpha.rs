//! [`lcc_psd::file::merged_alpha_in_section`] answers as [`PsdFile::merged_has_alpha`] does, without
//! parsing the layers.

use lcc_psd::file::merged_alpha_in_section;
use lcc_psd::tagged::TaggedBlock;
use lcc_psd::{LayerInfoPlacement, PsdFile, testgen};

/// The layer and mask information section of a file's bytes, without its length.
fn section(bytes: &[u8], psb: bool) -> &[u8] {
    let u32_at = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let colour_mode = u32_at(26);
    let resources = 30 + colour_mode;
    let at = resources + 4 + u32_at(resources);
    let (start, len) = if psb { (at + 8, u64::from_be_bytes(bytes[at..at + 8].try_into().unwrap()) as usize) } else { (at + 4, u32_at(at)) };
    &bytes[start..start + len]
}

fn check(f: &PsdFile, case: &str) {
    let bytes = f.to_bytes().unwrap();
    let parsed = PsdFile::from_bytes(&bytes).unwrap();
    let got = merged_alpha_in_section(&parsed.header, section(&bytes, parsed.header.version.is_psb()), false);
    assert_eq!(got, parsed.merged_has_alpha(), "{case}");
}

#[test]
fn the_section_walk_agrees_with_the_parsed_file_on_every_generated_case() {
    let (mut with, mut without) = (0, 0);
    for case in testgen::all_cases() {
        let mut f = case.file;
        check(&f, &case.name);
        // the same file with the layer count's sign the other way round, and with the marker block
        if let Some(info) = &mut f.layer_info {
            info.merged_alpha = !info.merged_alpha;
            check(&f, &format!("{}, sign flipped", case.name));
            f.layer_info.as_mut().unwrap().merged_alpha = false;
            f.global_blocks.push(TaggedBlock::new(*b"Mt32", Vec::new()));
            check(&f, &format!("{}, marker", case.name));
            // an 8-bit file may keep its layers in a global block too
            if f.header.depth == 8 {
                f.layer_info.as_mut().unwrap().merged_alpha = true;
                f.global_blocks.clear();
                f.layer_info_placement = LayerInfoPlacement::GlobalBlock { index: 0, signature: *b"8BIM", key: *b"Layr", padding: None };
                check(&f, &format!("{}, Layr block", case.name));
            }
        }
        if PsdFile::from_bytes(&f.to_bytes().unwrap()).unwrap().merged_has_alpha() {
            with += 1;
        } else {
            without += 1;
        }
    }
    // (the cases reach both answers)
    assert!(with > 0 && without > 0, "{with} with, {without} without");
}
