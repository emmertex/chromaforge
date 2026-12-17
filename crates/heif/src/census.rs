//! Caps on `ipma` and `iloc` box payloads before `heic-rs` parses them.
//! `heic-rs =0.1.4` rescans seen item ids per `ipma` entry (O(n^2)) and re-decodes method-2
//! `iloc` sources per extent.

use heic_rs::boxes::BoxIter;

use crate::Error;

/// 64 KiB cap (~21k entries at >=3 B/entry, bounding O(n^2) rescans).
const MAX_IPMA_BYTES: usize = 64 << 10;

/// 64 KiB cap (>=12 B/extent, bounding parse and method-2 chains).
const MAX_ILOC_BYTES: usize = 64 << 10;

pub fn cap(bytes: &[u8]) -> Result<(), Error> {
    let mut c = Census::default();
    depth_boxes(&mut c, BoxIter::new(bytes), 0);
    if c.ipma > MAX_IPMA_BYTES {
        return Err(Error::Limit(format!("the image carries {} bytes of property associations, over the {MAX_IPMA_BYTES}-byte cap", c.ipma)));
    }
    if c.iloc > MAX_ILOC_BYTES {
        return Err(Error::Limit(format!("the image carries {} bytes of item locations, over the {MAX_ILOC_BYTES}-byte cap", c.iloc)));
    }
    Ok(())
}

#[derive(Default)]
struct Census {
    ipma: usize,
    iloc: usize,
}

/// Descends at most 3 levels into `meta` and `iprp` so nested boxes cannot hide payloads.
fn depth_boxes(c: &mut Census, boxes: BoxIter<'_>, depth: u32) {
    if depth > 3 {
        return;
    }
    for b in boxes {
        // Stop on structural error; `heic_rs::probe` reports it.
        let Ok(b) = b else { return };
        if b.is(b"ipma") {
            c.ipma = c.ipma.saturating_add(b.payload.len());
        } else if b.is(b"iloc") {
            c.iloc = c.iloc.saturating_add(b.payload.len());
        } else if b.is(b"meta") {
            // `meta` is a FullBox: skip 4-byte version/flags.
            if b.payload.len() >= 4 {
                depth_boxes(c, BoxIter::new(&b.payload[4..]), depth + 1);
            }
        } else if b.is(b"iprp") {
            depth_boxes(c, b.children(), depth + 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_with(ipma_payload: &[u8]) -> Vec<u8> {
        let mut out = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic".to_vec();
        let mut iprp = Vec::new();
        iprp.extend(box_of(b"ipco", b""));
        iprp.extend(box_of(b"ipma", ipma_payload));
        let mut meta = vec![0u8, 0, 0, 0];
        meta.extend(box_of(b"iprp", &iprp));
        out.extend(box_of(b"meta", &meta));
        out
    }

    fn box_of(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + body.len());
        let size = u32::try_from(8 + body.len()).expect("test box fits in u32");
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn an_oversized_ipma_is_refused() {
        let mut ipma = Vec::new();
        for _ in 0..40_000u32 {
            ipma.extend_from_slice(&[0u8, 0, 0, 0, 0, 0]);
        }
        let bytes = file_with(&ipma);
        let r = crate::probe(&bytes).map(|_| ());
        assert!(matches!(r, Err(Error::Limit(ref m)) if m.contains("associations")), "{r:?}");
    }

    #[test]
    fn a_undersized_ipma_is_untouched_by_the_caps() {
        let bytes = file_with(&[0, 0, 4, 1, 1, 2, 0, 0]);
        let r = crate::probe(&bytes);
        assert!(!matches!(r, Err(Error::Limit(ref m)) if m.contains("cap")), "{r:?}");
    }
}
