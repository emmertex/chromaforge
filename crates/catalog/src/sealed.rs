//! Checksummed records of the v4 store (format 28, issue #1903).
//!
//! redb keeps a checksum for every page, but checks them only in `Database::check_integrity`, which needs a writable handle
//! and rewrites the file even when it is healthy: opening a library and reading an import source are read-only, so they
//! never ran it. A bit flipped in a stored record that leaves the JSON valid (a letter of a file name, a collection name)
//! was then read as it was, with no warning.
//!
//! From format 28 every value the catalog stores as JSON carries its own CRC32 ([`crc32fast`], as the log does), over the
//! table's name, the record's key (as redb encodes it) and the JSON. A record read from the wrong place (a page landed at
//! another address, a value filed under another key) fails it as well as a flipped bit does. A record that fails is
//! treated as one that can't be read: left out of what the library shows, kept as it is in the store, and said once.
//!
//! The layout is [`MARK`], the CRC (4 bytes, little-endian), then the JSON. No JSON starts with [`MARK`] (it is not even
//! valid UTF-8 on its own), so a record an older build wrote (plain JSON) is told apart. Upgrading a store to format 28
//! seals every record in the same transaction that sets its version, so in a store at format 28 or later a record without
//! the mark is damage too (the mark itself was hit). What this does not catch: damage to redb's own structure (the page
//! tree; redb's open and Test Integrity do), the small `meta` values other than `head` (checked where they are read), and
//! a whole store that went back to an older, consistent state (only a backup or the log can tell).

/// First byte of a sealed record.
pub(crate) const MARK: u8 = 0xC5;
/// Bytes before the JSON.
const HEADER: usize = 5;
/// The first catalog format whose stores hold only sealed records.
pub(crate) const SEALED_SINCE: u32 = 28;

/// Why a record failed its check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Broken {
    /// The CRC doesn't match the record (or the record is too short to hold one).
    Checksum,
    /// A store that holds only sealed records has one without the mark.
    Unsealed,
}

impl std::fmt::Display for Broken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Broken::Checksum => "it fails its checksum (damaged on disk)",
            Broken::Unsealed => "it has lost its checksum (damaged on disk)",
        })
    }
}

fn crc(table: &str, key: &[u8], json: &[u8]) -> u32 {
    let mut h = crc32fast::Hasher::new();
    // (lengths first, so that no other split of the same bytes into table, key and value has the same CRC)
    h.update(&(table.len() as u64).to_le_bytes());
    h.update(table.as_bytes());
    h.update(&(key.len() as u64).to_le_bytes());
    h.update(key);
    h.update(json);
    h.finalize()
}

/// `json` as stored under `key` in `table`.
pub(crate) fn seal(table: &str, key: &[u8], json: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(json.len().saturating_add(HEADER));
    out.push(MARK);
    out.extend_from_slice(&crc(table, key, json).to_le_bytes());
    out.extend_from_slice(json);
    out
}

/// `value` serialised as JSON and sealed under `key` in `table`, in one buffer.
pub(crate) fn seal_json<T: serde::Serialize + ?Sized>(table: &str, key: &[u8], value: &T) -> serde_json::Result<Vec<u8>> {
    let mut out = vec![MARK, 0, 0, 0, 0];
    serde_json::to_writer(&mut out, value)?;
    let sum = crc(table, key, out.get(HEADER..).unwrap_or_default());
    if let Some(slot) = out.get_mut(1..HEADER) {
        slot.copy_from_slice(&sum.to_le_bytes());
    }
    Ok(out)
}

/// Whether `stored` is a sealed record (whether or not its CRC holds).
pub(crate) fn is_sealed(stored: &[u8]) -> bool {
    stored.first() == Some(&MARK)
}

/// The JSON of `stored`, read under `key` in `table`, once its CRC holds. A record without the mark is an older build's
/// plain JSON, read as it is unless `strict` (the store says every record is sealed).
pub(crate) fn open<'a>(table: &str, key: &[u8], stored: &'a [u8], strict: bool) -> Result<&'a [u8], Broken> {
    if !is_sealed(stored) {
        return if strict { Err(Broken::Unsealed) } else { Ok(stored) };
    }
    let (Some(sum), Some(json)) = (stored.get(1..HEADER), stored.get(HEADER..)) else { return Err(Broken::Checksum) };
    let mut b = [0u8; 4];
    b.copy_from_slice(sum);
    if u32::from_le_bytes(b) == crc(table, key, json) { Ok(json) } else { Err(Broken::Checksum) }
}

/// The JSON of a stored record, sealed or not, without checking it (for tests that edit a store by hand).
#[cfg(test)]
pub(crate) fn json_of(stored: &[u8]) -> &[u8] {
    if is_sealed(stored) { stored.get(HEADER..).unwrap_or_default() } else { stored }
}

/// [`seal`] under a redb key.
pub(crate) fn seal_at<K: redb::Key>(table: &str, key: &K::SelfType<'_>, json: &[u8]) -> Vec<u8> {
    seal(table, K::as_bytes(key).as_ref(), json)
}

/// [`open`] under a redb key.
pub(crate) fn open_at<'a, K: redb::Key>(table: &str, key: &K::SelfType<'_>, stored: &'a [u8], strict: bool) -> Result<&'a [u8], Broken> {
    open(table, K::as_bytes(key).as_ref(), stored, strict)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sealed_record_opens_to_its_json() {
        let s = seal("photos", &7u64.to_le_bytes(), br#"{"a":1}"#);
        assert_eq!(open("photos", &7u64.to_le_bytes(), &s, true), Ok(&br#"{"a":1}"#[..]));
    }

    #[test]
    fn every_single_bit_flip_is_caught() {
        let key = 7u64.to_le_bytes();
        let s = seal("photos", &key, br#"{"name":"IMG_0001.CR3"}"#);
        for byte in 0..s.len() {
            for bit in 0..8 {
                let mut d = s.clone();
                if let Some(b) = d.get_mut(byte) {
                    *b ^= 1 << bit;
                }
                assert!(open("photos", &key, &d, true).is_err(), "flip of bit {bit} in byte {byte} went unnoticed");
            }
        }
    }

    #[test]
    fn a_record_under_another_key_or_table_fails() {
        let s = seal("photos", &7u64.to_le_bytes(), b"{}");
        assert_eq!(open("photos", &8u64.to_le_bytes(), &s, true), Err(Broken::Checksum));
        assert_eq!(open("stacks", &7u64.to_le_bytes(), &s, true), Err(Broken::Checksum));
    }

    #[test]
    fn plain_json_is_read_only_where_the_store_is_older() {
        assert_eq!(open("photos", &[], b"{}", false), Ok(&b"{}"[..]));
        assert_eq!(open("photos", &[], b"{}", true), Err(Broken::Unsealed));
    }

    #[test]
    fn hostile_short_records_never_panic() {
        for len in 0..HEADER + 1 {
            let mut d = vec![0u8; len];
            if let Some(b) = d.first_mut() {
                *b = MARK;
            }
            let _ = open("photos", &[], &d, true);
            let _ = open("photos", &[], &d, false);
        }
        assert_eq!(open("photos", &[], &[MARK, 1, 2], false), Err(Broken::Checksum));
    }
}
