//! Peak heap of `read_window` on a damaged `.lcdn` product (one test per binary; dhat is global).
//! Verifies strip checksums fail before allocating the 24 MB output buffer.

use lcc_denoise_core::product::read_window;

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

fn temp(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("lc-denoise-{name}-{}.lcdn", std::process::id()))
}

/// 2000x1024 product (24 MB output) with 8 strips whose CRCs mismatch.
fn damaged_product() -> Vec<u8> {
    let header = br#"{"width":2000,"height":1024,"strip":128,"key":"k"}"#;
    const STRIP_LEN: usize = 8;
    let mut bytes = Vec::from(b"LCDN".as_slice());
    bytes.extend_from_slice(&[1, 0, 0, 0]);
    bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
    bytes.extend_from_slice(header);
    let expected_len = 12 + header.len() + 8 * 8 + 8 * STRIP_LEN;
    for _ in 0..8 {
        bytes.extend_from_slice(&(STRIP_LEN as u32).to_le_bytes());
        bytes.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
    }
    for _ in 0..8 {
        bytes.extend_from_slice(&[0xAAu8; STRIP_LEN]);
    }
    assert_eq!(bytes.len(), expected_len, "the crafted file lies about its length");
    bytes
}

#[test]
fn a_damaged_product_is_rejected_before_its_output_is_allocated() {
    let bytes = damaged_product();
    let p = temp("damaged-product-heap");
    std::fs::write(&p, &bytes).unwrap();
    let _profiler = dhat::Profiler::builder().testing().build();
    let why = read_window(&p, "k", None, 1, None).err().unwrap().to_string();
    let peak = dhat::HeapStats::get().max_bytes;
    let _ = std::fs::remove_file(p);
    assert!(why.contains("damaged"), "{why}");
    eprintln!("peak heap {peak} bytes");
    assert!(peak < 4 << 20, "peak heap {peak} bytes: the output was reserved before the strips were checked");
}
