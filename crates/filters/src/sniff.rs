//! Fast WASM export-section sniffer (no compilation).

/// The exports every filter module has: what [`is_filter_module`] looks for, and what [`crate::Filter::load`] then
/// requires with their types.
pub(crate) const EXPORT_ABI_VERSION: &str = "pc_abi_version";
pub(crate) const EXPORT_MANIFEST: &str = "pc_manifest";
pub(crate) const EXPORT_ALLOC: &str = "pc_alloc";
pub(crate) const EXPORT_FILTER: &str = "pc_filter";
const REQUIRED_EXPORTS: [&str; 4] = [EXPORT_ABI_VERSION, EXPORT_MANIFEST, EXPORT_ALLOC, EXPORT_FILTER];

fn leb(b: &[u8], pos: &mut usize) -> Option<u32> {
    let mut out: u32 = 0;
    for shift in (0..35).step_by(7) {
        let byte = *b.get(*pos)?;
        *pos = pos.checked_add(1)?;
        // the fifth byte has room for the top four bits only
        if shift == 28 && byte & 0x70 != 0 {
            return None;
        }
        out |= u32::from(byte & 0x7f).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some(out);
        }
    }
    None
}

/// Names exported by the module, or `None` if its sections don't parse.
fn export_names(bytes: &[u8]) -> Option<Vec<&[u8]>> {
    if bytes.get(..8)? != b"\0asm\x01\0\0\0" {
        return None;
    }
    let mut pos = 8usize;
    while pos < bytes.len() {
        let id = *bytes.get(pos)?;
        pos += 1;
        let size = leb(bytes, &mut pos)? as usize;
        let end = pos.checked_add(size)?;
        let body = bytes.get(pos..end)?;
        if id == 7 {
            let mut p = 0usize;
            let count = leb(body, &mut p)?;
            let mut names = Vec::new();
            for _ in 0..count.min(100_000) {
                let len = leb(body, &mut p)? as usize;
                let e = p.checked_add(len)?;
                names.push(body.get(p..e)?);
                p = e.checked_add(1)?;
                leb(body, &mut p)?;
            }
            return Some(names);
        }
        pos = end;
    }
    Some(Vec::new())
}

/// True when `bytes` looks like a PhotoCraft ABI pixel filter: a WebAssembly binary exporting
/// `pc_abi_version`, `pc_manifest`, `pc_alloc` and `pc_filter`. Only the export section is read;
/// [`crate::Filter::load`] validates fully.
pub fn is_filter_module(bytes: &[u8]) -> bool {
    export_names(bytes).is_some_and(|names| REQUIRED_EXPORTS.iter().all(|want| names.contains(&want.as_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `v` as an unsigned LEB128.
    fn uleb(mut v: u32) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            out.push(if v == 0 { byte } else { byte | 0x80 });
            if v == 0 {
                return out;
            }
        }
    }

    /// A module whose only section is an export section: `count` claimed, `names` present.
    fn exporting(count: &[u8], names: &[&str]) -> Vec<u8> {
        let mut body = count.to_vec();
        for name in names {
            body.extend(uleb(name.len() as u32));
            body.extend(name.as_bytes());
            body.extend([0, 0]);
        }
        let mut module = b"\0asm\x01\0\0\0\x07".to_vec();
        module.extend(uleb(body.len() as u32));
        module.extend(body);
        module
    }

    #[test]
    fn a_number_wider_than_32_bits_is_no_number() {
        let read = |bytes: &[u8]| leb(bytes, &mut 0);
        assert_eq!(read(&[0xff, 0xff, 0xff, 0xff, 0x0f]), Some(u32::MAX));
        assert_eq!(read(&[0x80, 0x80, 0x80, 0x80, 0x00]), Some(0));
        for fifth in [0x10, 0x20, 0x40, 0x1f, 0x7f] {
            assert_eq!(read(&[0xff, 0xff, 0xff, 0xff, fifth]), None, "{fifth:#x}");
        }
        assert_eq!(read(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x00]), None, "a sixth byte");
        assert_eq!(read(&[0x80]), None, "cut short");
    }

    #[test]
    fn a_filter_exports_all_four_and_the_count_may_not_lie() {
        assert!(is_filter_module(&exporting(&[4], &REQUIRED_EXPORTS)));
        for left_out in REQUIRED_EXPORTS {
            let three: Vec<&str> = REQUIRED_EXPORTS.into_iter().filter(|n| *n != left_out).collect();
            assert!(!is_filter_module(&exporting(&[3], &three)), "without {left_out}");
        }
        // more exports claimed than the section holds: not a module, however large the claim
        assert!(!is_filter_module(&exporting(&[5], &REQUIRED_EXPORTS)));
        assert!(!is_filter_module(&exporting(&uleb(u32::MAX), &REQUIRED_EXPORTS)));
        assert!(!is_filter_module(&exporting(&uleb(u32::MAX), &[])));
        assert_eq!(export_names(&exporting(&uleb(100_001), &[])), None);
    }

    #[test]
    fn garbage_is_not_a_filter() {
        for b in [&b""[..], b"\0asm", b"\0asm\x01\0\0\0\x07\xff\xff\xff\xff\x0f", b"\0asm\x01\0\0\0\x07\x05\x7f", b"hello world"] {
            assert!(!is_filter_module(b));
        }
    }
}
