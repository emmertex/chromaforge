//! The embedded-preview read path reads the header and the preview, not the whole raw: the property that matters on
//! a network share. Always checked on a generated RAF (a header pointing at a small JPEG, then megabytes of sensor
//! data; no committed media); optionally also on a **real file the user has**:
//!
//!   CHROMAFORGE_PREVIEW_RAW="/run/user/1000/gvfs/smb-share:.../DSCF0001.RAF" \
//!     cargo test --release -p lcc-engine --test it preview_read:: -- --nocapture
//!
//! Not every raw has a preview the header can point at: a Nikon NEF or NRW keeps its JPEG in the maker note, so
//! `preview_window` answers `None` and the app reads the file whole. For such a file the test checks the whole-file
//! route still finds a preview and records a skip naming the file, because the header-only property does not apply.
use std::time::Instant;

/// A small JPEG of a gradient.
fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 7 % 251) as u8).collect();
    let img = lcc_codecs::EncodeImage { width: w, height: h, channels: 3, samples: lcc_codecs::Samples::U8(&rgb) };
    lcc_codecs::encode_jpeg(&img, 85, lcc_codecs::ChromaSubsampling::S420, &lcc_codecs::EncodeMeta::default()).unwrap()
}

/// A RAF whose preview pointer sits in its fixed header (offset at byte 84, length at 88, big-endian) followed by
/// 6 MB of sensor data the preview read must not touch.
fn generated_raw(dir: &lcc_testkit::TempDir) -> (String, Vec<u8>) {
    let preview = jpeg(160, 120);
    let head = 160usize;
    let mut f = vec![0u8; head];
    f[..16].copy_from_slice(b"FUJIFILMCCD-RAW ");
    f[84..88].copy_from_slice(&(head as u32).to_be_bytes());
    f[88..92].copy_from_slice(&(preview.len() as u32).to_be_bytes());
    f.extend_from_slice(&preview);
    f.extend((0..6_000_000u32).map(|i| (i * 131 % 251) as u8));
    let path = dir.path().join("generated.raf");
    std::fs::write(&path, f).unwrap();
    (path.to_string_lossy().into_owned(), preview)
}

/// Reads the preview of `path` and checks it cost a small part of the file; returns the preview bytes.
fn check_preview_read(path: &str) -> Vec<u8> {
    let started = Instant::now();
    let window = lcc_engine::files::preview_window(path, usize::MAX)
        .unwrap_or_else(|e| panic!("{path}: the preview could not be read: {e}"))
        .unwrap_or_else(|| panic!("{path}: the header points at no preview, so the whole file would be read (expected only for a format that keeps its preview in a maker note, such as a Nikon NEF)"));
    check_window(path, window, started.elapsed())
}

/// Checks a preview read that took `elapsed`: what it read, how much of the file that is, and that it is a JPEG.
fn check_window(path: &str, window: (Vec<u8>, Vec<u8>, lcc_engine::files::PreviewRead), elapsed: std::time::Duration) -> Vec<u8> {
    let file_len = std::fs::metadata(path).expect("the file exists").len();
    assert!(file_len > 0, "{path}: empty file");
    let (_, preview, read) = window;

    let frac = read.fraction();
    println!(
        "preview of {path}\n  read {} of {} bytes ({:.1} %) in {:.2} s{}",
        read.read,
        read.total,
        frac * 100.0,
        elapsed.as_secs_f64(),
        if read.planned {
            " [plan]"
        } else if read.header_path {
            " [header path]"
        } else {
            " [whole file]"
        }
    );

    assert!(read.header_path, "the header or the plan must answer for a raw whose preview is not the whole file");
    assert_eq!(read.total, file_len, "the report covers the whole file");
    assert!(frac < 0.5, "a preview must not cost most of the file: read {} of {} bytes", read.read, read.total);
    assert!(preview.starts_with(&[0xff, 0xd8]), "the preview bytes are a JPEG: {:?}", preview.get(..4));
    preview
}

#[test]
fn a_generated_raws_preview_reads_only_the_header_and_the_preview() {
    let dir = lcc_testkit::TempDir::new("preview-read");
    let (path, want) = generated_raw(&dir);
    let got = check_preview_read(&path);
    assert_eq!(got, want, "the preview is the embedded JPEG, byte for byte");
}

#[test]
fn a_real_files_preview_reads_only_the_header_and_the_preview() {
    let Some(path) = lcc_brand::env("PREVIEW_RAW") else {
        lcc_testkit::skip!(Input, "set {}=<path to a raw file> to also check a real raw", lcc_brand::env_var("PREVIEW_RAW"));
        return;
    };
    let started = Instant::now();
    match lcc_engine::files::preview_window(&path, usize::MAX) {
        Err(e) => panic!("{path}: the preview could not be read: {e}"),
        Ok(Some(window)) => {
            check_window(&path, window, started.elapsed());
        }
        Ok(None) => {
            // The header points at no preview (a Nikon NEF or NRW keeps it in the maker note), so the app reads the whole
            // file. That route must still find a preview; the header-only property has nothing to measure here.
            let loader = lcc_engine::files::fs_preview_loader();
            assert!(
                loader(&path, 1024).is_some(),
                "{path}: no preview by the header and none by reading the whole file, so the app shows no embedded preview for this file"
            );
            lcc_testkit::skip!(
                Input,
                "{path}: its format keeps the preview where the header cannot point (read whole instead), so the header-only read is not checked; use a Fuji RAF for that"
            );
        }
    }
}
