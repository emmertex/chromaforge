//! The model's manifest, tokenizer and vocabulary files are read as plain files up to a size.

use crate::manifest::{MANIFEST_FILE, MAX_MANIFEST_BYTES, ManifestError, ModelManifest, VerifyError};
use crate::tokenizer::{MAX_TOKENIZER_FILE_BYTES, TokenizerError, read_bounded, read_bounded_text};
use crate::weights::SafetensorsFile;
use lcc_testkit::TempDir;

#[test]
fn a_fifo_for_a_manifest_or_a_tokenizer_file_is_refused_without_being_opened() {
    let dir = TempDir::new("ml-fifo");
    let (manifest, vocab) = (dir.join(MANIFEST_FILE), dir.join("vocab.json"));
    if !lcc_testkit::make_fifo(&manifest) || !lcc_testkit::make_fifo(&vocab) {
        lcc_testkit::skip!(System, "mkfifo is not available");
        return;
    }
    let d = dir.to_path_buf();
    let got = lcc_testkit::within(10, move || ModelManifest::read_dir(&d)).expect("a FIFO must not be opened");
    assert!(matches!(got, Err(VerifyError::Io { .. })), "{got:?}");
    let got = lcc_testkit::within(10, move || read_bounded(&vocab)).expect("a FIFO must not be opened");
    assert!(matches!(got, Err(TokenizerError::Io { .. })), "{got:?}");
}

#[test]
fn a_manifest_at_the_size_limit_is_read_and_one_byte_over_is_too_large() {
    let dir = TempDir::new("ml-manifest-size");
    let write = |len: usize| std::fs::write(dir.join(MANIFEST_FILE), " ".repeat(len)).unwrap();
    write(MAX_MANIFEST_BYTES);
    // (read, then refused as not a manifest: blanks are no JSON)
    assert!(matches!(ModelManifest::read_dir(&dir), Err(VerifyError::Manifest(ManifestError::Json(_)))), "at the limit");
    write(MAX_MANIFEST_BYTES + 1);
    assert!(
        matches!(ModelManifest::read_dir(&dir), Err(VerifyError::Manifest(ManifestError::TooLarge(n))) if n == MAX_MANIFEST_BYTES + 1),
        "one over"
    );
    write(MAX_MANIFEST_BYTES - 1);
    assert!(matches!(ModelManifest::read_dir(&dir), Err(VerifyError::Manifest(ManifestError::Json(_)))), "one under");
}

#[test]
fn a_missing_manifest_is_an_io_error_naming_the_file() {
    let dir = TempDir::new("ml-manifest-missing");
    match ModelManifest::read_dir(&dir) {
        Err(VerifyError::Io { path, .. }) => assert!(path.ends_with(MANIFEST_FILE), "{path}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_tokenizer_file_is_read_to_its_limit_and_refused_past_it() {
    let dir = TempDir::new("ml-tokenizer-size");
    let file = dir.join("merges.txt");
    std::fs::write(&file, vec![b'a'; MAX_TOKENIZER_FILE_BYTES as usize]).unwrap();
    assert_eq!(read_bounded(&file).unwrap().len() as u64, MAX_TOKENIZER_FILE_BYTES, "at the limit");
    std::fs::write(&file, vec![b'a'; MAX_TOKENIZER_FILE_BYTES as usize + 1]).unwrap();
    assert!(matches!(read_bounded(&file), Err(TokenizerError::TooLarge { .. })), "one over");
}

#[test]
fn a_merges_file_that_is_not_utf8_is_an_error_not_a_lossy_read() {
    let dir = TempDir::new("ml-merges-utf8");
    let file = dir.join("merges.txt");
    std::fs::write(&file, b"a b\n\xff\xfe c\n").unwrap();
    assert!(matches!(read_bounded_text(&file), Err(TokenizerError::Io { .. })));
    std::fs::write(&file, "a b\nc d\n").unwrap();
    assert_eq!(read_bounded_text(&file).unwrap(), "a b\nc d\n");
}

#[test]
fn a_fifo_named_for_the_weights_or_a_model_file_to_hash_is_not_opened() {
    let dir = TempDir::new("ml-weights-fifo");
    let weights = dir.join("model.safetensors");
    if !lcc_testkit::make_fifo(&weights) {
        lcc_testkit::skip!(System, "mkfifo is not available");
        return;
    }
    let w = weights.clone();
    let got = lcc_testkit::within(10, move || SafetensorsFile::open(&w).map(|_| ())).expect("a FIFO must not be opened");
    assert!(got.is_err());
    let got = lcc_testkit::within(10, move || crate::manifest::sha256_file(&weights, 1 << 20)).expect("a FIFO must not be opened");
    assert!(matches!(got, Err(VerifyError::Io { .. })), "{got:?}");
}
