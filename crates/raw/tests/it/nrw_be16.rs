//! Coolpix NRW files stored as big-endian 16-bit words under compression 34713 (P330, P7700, P7800; CC0 samples
//! from raw.pixls.us). Reads the `*.nrw` files of `corpus/raw`, or those below `<PREFIX>_NRW_DIR`, recursively; skips
//! cleanly when no such file is there.

use lcc_raw::{RawData, decode};
use lcc_testkit::corpus;
use std::path::{Path, PathBuf};

fn nrw_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for p in rd.flatten().map(|e| e.path()) {
        if p.is_dir() && depth < 3 {
            nrw_files(&p, depth + 1, out);
        } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("nrw")) {
            out.push(p);
        }
    }
}

const MODELS: [&str; 3] = ["P330", "P7700", "P7800"];

#[test]
fn corpus_coolpix_nrw_be16_decodes() {
    let mut files = Vec::new();
    match lcc_brand::env_os("NRW_DIR") {
        Some(dir) => nrw_files(Path::new(&dir), 0, &mut files),
        None => {
            files = corpus::files("raw");
            files.retain(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("nrw")));
        }
    }
    let mut checked = 0;
    let name_of = |p: &PathBuf| p.display().to_string();
    corpus::each(files, name_of, |p| {
        let bytes = std::fs::read(&p).unwrap();
        // the model is read from the file's metadata, not from a decode: a decoder that rejects these files must fail
        // the test, not drop them from it
        let model = lcc_meta::extract(&bytes).model.unwrap_or_default();
        if !MODELS.iter().any(|m| model.contains(m)) {
            return;
        }
        let img = decode(&bytes).unwrap_or_else(|e| panic!("{}: {model} does not decode: {e}", p.display()));
        let RawData::U16(d) = &img.data else { panic!("{model}: not integer data") };
        assert_eq!((img.width, img.height, img.bits), (4032, 3024, 12), "{model}");
        assert!(d.iter().all(|&v| v < 4096), "{model}: sample above 12 bits");
        assert_eq!(img.black.values.first().copied(), Some(200.0), "{model}");
        // same-colour neighbours are smooth: the upper 12 bits of the word, not the lower byte
        let (mut sum, mut n) = (0u64, 0u64);
        for row in d.chunks(img.width).step_by(7) {
            for x in 0..img.width - 2 {
                sum += u64::from(row[x].abs_diff(row[x + 2]));
                n += 1;
            }
        }
        assert!(sum / n.max(1) < 120, "{model}: mean same-colour step {}", sum / n.max(1));
        checked += 1;
    });
    if checked == 0 {
        lcc_testkit::skip!(Corpus, "no P330, P7700 or P7800 NRW (the synthetic big-endian-16 tests in vendor/nef.rs cover the layout)");
    }
}
