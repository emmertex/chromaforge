//! SHA-256 of a model file, streamed (a model can be hundreds of megabytes).

use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};

/// Lowercase hex SHA-256 of `r`.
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
    // (a FIFO or a device is not opened; a link is followed, as a model the user picked may sit behind one)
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
mod tests {
    use super::*;

    #[test]
    fn known_digests() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(sha256_reader(&b"abc"[..]).unwrap(), sha256_hex(b"abc"));
    }

    #[test]
    fn a_fifo_is_not_opened_to_be_hashed() {
        let dir = lcc_testkit::TempDir::new("lc-faces-hash-fifo");
        let fifo = dir.join("model.onnx");
        if !lcc_testkit::make_fifo(&fifo) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let got = lcc_testkit::within(10, move || sha256_file(&fifo)).expect("a FIFO must not be opened");
        assert!(got.is_err());
        let plain = dir.join("plain");
        std::fs::write(&plain, b"abc").unwrap();
        assert_eq!(sha256_file(&plain).unwrap(), sha256_hex(b"abc"));
    }
}
