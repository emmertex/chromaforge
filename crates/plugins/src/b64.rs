//! RFC 4648 base64 (padded); rejects malformed input.
//! The plug-in SDK (`sdk/plugin`, its own workspace) has a codec of its own for the other end of the same messages:
//! `tests::the_sdk_codec_agrees` holds the two to the same outputs and the same refusals.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3).saturating_mul(4));
    for chunk in bytes.chunks(3) {
        let b = [chunk.first().copied().unwrap_or(0), chunk.get(1).copied().unwrap_or(0), chunk.get(2).copied().unwrap_or(0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                let idx = ((n >> (18 - 6 * i)) & 63) as usize;
                out.push(char::from(ALPHABET.get(idx).copied().unwrap_or(b'A')));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn value(c: u8) -> Option<u32> {
    match c {
        b'A'..=b'Z' => Some(u32::from(c - b'A')),
        b'a'..=b'z' => Some(u32::from(c - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(c - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub fn decode(text: &str) -> Result<Vec<u8>, String> {
    let s = text.as_bytes();
    if !s.len().is_multiple_of(4) {
        return Err("base64 length must be a multiple of 4".into());
    }
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let chunks = s.len() / 4;
    for (i, c) in s.chunks(4).enumerate() {
        let last = i + 1 == chunks;
        let pad = c.iter().rev().take_while(|&&b| b == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return Err("bad base64 padding".into());
        }
        let mut n = 0u32;
        for (j, &b) in c.iter().enumerate() {
            let v = if j >= 4 - pad { 0 } else { value(b).ok_or("bad base64 character")? };
            n = (n << 6) | v;
        }
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(bytes.get(..3 - pad).unwrap_or(&[]));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sdk_codec_agrees() {
        use lcc_plugin_sdk::base64 as sdk;
        let bytes: Vec<u8> = (0..200u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
        for n in 0..=bytes.len() {
            let b = bytes.get(..n).unwrap();
            assert_eq!(encode(b), sdk::encode(b), "{n} bytes");
        }
        // what decodes, and to what, on both sides (the wording of a refusal is each side's own)
        let same = |s: &str| assert_eq!(decode(s).ok(), sdk::decode(s).ok(), "{s:?}");
        // every group of four of these, alone, before a good group and after one
        let chars = ["A", "B", "Q", "z", "0", "+", "/", "=", "-", "_", " ", "\n", "\u{e9}"];
        for a in chars {
            for b in chars {
                for c in chars {
                    for d in chars {
                        let group = [a, b, c, d].concat();
                        same(&group);
                        same(&format!("{group}Zm9v"));
                        same(&format!("Zm9v{group}"));
                    }
                }
            }
        }
        // every ASCII byte in every place of a padded text, and every length of one cut short
        let good = encode(b"parity!");
        for at in 0..good.len() {
            for c in (0u8..128).map(char::from) {
                let mut s = good.clone();
                s.replace_range(at..=at, &c.to_string());
                same(&s);
            }
            same(&good[..at]);
        }
    }

    #[test]
    fn round_trips_and_rejects_garbage() {
        for s in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar", &[0, 255, 128, 7]] {
            assert_eq!(decode(&encode(s)).unwrap(), s);
        }
        assert_eq!(encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode(b"fo"), "Zm8=");
        for bad in ["Zm8", "Zm=8", "Z===", "Zm8=Zm8=", "Zm8*", "\u{e9}abc"] {
            assert!(decode(bad).is_err(), "{bad}");
        }
    }
}
