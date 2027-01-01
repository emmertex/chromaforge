//! The RLE encoder packs on the calling thread when the system refuses another one.
//!
//! A test of its own: it runs itself again with every thread start failing.
#![cfg(all(unix, target_pointer_width = "64"))]

use lcc_psd::{ChannelData, Compression, Version};

const CHILD: &str = "LCC_PSD_TEST_NO_THREADS";
const NAME: &str = "rle_is_packed_when_no_thread_can_be_started";

#[test]
fn rle_is_packed_when_no_thread_can_be_started() {
    let data = vec![7u8; 512 * 512];
    if std::env::var_os(CHILD).is_some() {
        assert!(std::thread::Builder::new().spawn(|| {}).is_err(), "threads were not refused");
        let c = ChannelData::encode(0, Compression::Rle, &data, 512, 512, 8, Version::Psd).unwrap();
        assert_eq!(c.decode(512, 512, 8, Version::Psd).unwrap(), data);
        return;
    }
    // a stack no system can map
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--test-threads=1", "--nocapture"])
        .env(CHILD, "1")
        .env("RUST_MIN_STACK", (1u64 << 50).to_string())
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}
