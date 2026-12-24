use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};

pub fn sha256_reader<R: Read>(mut r: R) -> io::Result<String> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(buf.get(..n).unwrap_or(&[]));
    }
    Ok(hex(&h.finalize()))
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    // (a FIFO or a device named for a model is not opened; a link is followed, a model may sit behind one)
    let (file, _) = lcc_readcap::open_read(path, lcc_readcap::Follow::Links).map_err(io::Error::from)?;
    sha256_reader(io::BufReader::new(file))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests_hostile_reads {
    use super::*;

    #[test]
    fn a_fifo_is_not_opened_to_be_hashed() {
        let dir = lcc_testkit::TempDir::new("lc-denoise-hash-fifo");
        let fifo = dir.join("model.onnx");
        if !lcc_testkit::make_fifo(&fifo) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        assert!(lcc_testkit::within(10, move || sha256_file(&fifo)).expect("a FIFO must not be opened").is_err());
        let plain = dir.join("plain");
        std::fs::write(&plain, b"abc").unwrap();
        assert_eq!(sha256_file(&plain).unwrap(), sha256_hex(b"abc"));
    }
}
