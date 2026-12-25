//! The import journal's four tables ([`crate::imports`]): reading them at open and bringing them in line at a checkpoint.
//!
//! A value that cannot be read is counted, left where it is, and costs only itself: the rest of its import still reads. That
//! holds for the header too: an import without a readable one gets a stand-in in memory ([`ImportHeader::stand_in`]), so that
//! it is there to be forgotten.
//! Whether that makes the import damaged is worked out here (never stored): see [`crate::Catalog::import_is_damaged`].
//! The checkpoint of an import's end (`Complete`, `Forgotten`, or the record's removal) deletes by the import's whole key
//! range, the values that could not be read included, so that a library does not carry a notice, and refuse to be
//! optimised, for values nothing can use.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::de::DeserializeOwned;

use super::{
    ByChunk, IMPORT_BEFORE, IMPORT_CHUNK, IMPORT_EXCEPTIONS, IMPORT_HEADER, T_IMPORT_BEFORE, T_IMPORT_CHUNK, T_IMPORT_EXCEPTIONS, T_IMPORT_HEADER,
    dberr, sealed,
};
use crate::imports::{BeforeChunk, ChunkRows, ExceptionChunk, ImportHeader, ImportId, ImportRecord};
use crate::{Catalog, CatalogError, Result};

/// Which of the four tables a value is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ImportTable {
    Header,
    Chunk,
    Before,
    Exceptions,
}

/// A value of the journal: its table, its import and its chunk number (0 for a header, which has none).
pub(super) type ImportKey = (ImportTable, u128, u64);

/// What the load found that it could not read.
#[derive(Default)]
pub(super) struct Unread {
    /// Values that could not be read, each with whether it failed its checksum.
    pub(super) values: BTreeMap<ImportKey, bool>,
}

/// Read the journal into `cat`. Each value that cannot be read adds to `bad` (and to `damaged` when it failed its checksum)
/// and is noted in `unread`.
pub(super) fn load(
    r: &redb::ReadTransaction,
    cat: &mut Catalog,
    strict: bool,
    bad: &mut usize,
    damaged: &mut usize,
    unread: &mut Unread,
) -> Result<()> {
    use redb::ReadableTable;
    let headers = match r.open_table(IMPORT_HEADER) {
        Ok(t) => t,
        // (a store from before format 33 has none)
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(()),
        Err(e) => return Err(dberr(e)),
    };
    let mut found: BTreeMap<ImportId, ImportRecord> = BTreeMap::new();
    for e in headers.iter().map_err(dberr)? {
        let (k, v) = e.map_err(dberr)?;
        let id = k.value();
        let json = match sealed::open_at::<u128>(T_IMPORT_HEADER, &id, v.value(), strict) {
            Ok(json) => json,
            Err(b) => {
                log::warn!("catalog: import {id:032x} is damaged: {b}");
                *bad += 1;
                *damaged += 1;
                unread.values.insert((ImportTable::Header, id, 0), true);
                continue;
            }
        };
        match serde_json::from_slice::<ImportHeader>(json) {
            Ok(h) if h.is_consistent() => {
                found.insert(ImportId(id), ImportRecord::new(h));
            }
            _ => {
                log::warn!("catalog: import {id:032x} has a header that can't be read");
                *bad += 1;
                unread.values.insert((ImportTable::Header, id, 0), false);
            }
        }
    }
    let with_header: BTreeSet<ImportId> = found.keys().copied().collect();
    fn record(found: &mut BTreeMap<ImportId, ImportRecord>, id: u128) -> &mut ImportRecord {
        found.entry(ImportId(id)).or_insert_with(|| ImportRecord::new(ImportHeader::stand_in()))
    }
    fn each<V: DeserializeOwned>(
        r: &redb::ReadTransaction,
        (which, def, name): (ImportTable, ByChunk, &str),
        strict: bool,
        (bad, damaged): (&mut usize, &mut usize),
        unread: &mut Unread,
        mut put: impl FnMut(u128, u64, V) -> Option<()>,
    ) -> Result<()> {
        let t = match r.open_table(def) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(()),
            Err(e) => return Err(dberr(e)),
        };
        for e in t.iter().map_err(dberr)? {
            let (k, v) = e.map_err(dberr)?;
            let key = k.value();
            let opened = sealed::open_at::<(u128, u64)>(name, &key, v.value(), strict);
            let checksum_failed = opened.is_err();
            let value = opened.ok().and_then(|json| serde_json::from_slice::<V>(json).ok());
            // `put`: None when the value cannot be used (it is not well formed)
            let placed = value.and_then(|v| put(key.0, key.1, v)).is_some();
            if !placed {
                *bad += 1;
                if checksum_failed {
                    *damaged += 1;
                }
                unread.values.insert((which, key.0, key.1), checksum_failed);
            }
        }
        Ok(())
    }
    each::<ChunkRows>(r, (ImportTable::Chunk, IMPORT_CHUNK, T_IMPORT_CHUNK), strict, (bad, damaged), unread, |id, no, rows| {
        record(&mut found, id).chunks.insert(no, Arc::new(rows));
        Some(())
    })?;
    each::<BeforeChunk>(r, (ImportTable::Before, IMPORT_BEFORE, T_IMPORT_BEFORE), strict, (bad, damaged), unread, |id, no, b| {
        b.is_well_formed().then(|| record(&mut found, id).before.insert(no, Arc::new(b)))?;
        Some(())
    })?;
    each::<ExceptionChunk>(r, (ImportTable::Exceptions, IMPORT_EXCEPTIONS, T_IMPORT_EXCEPTIONS), strict, (bad, damaged), unread, |id, no, x| {
        x.is_well_formed().then(|| record(&mut found, id).exceptions.insert(no, Arc::new(x)))?;
        Some(())
    })?;
    // (an import of which nothing at all could be read is there to be forgotten too)
    for (_, id, _) in unread.values.keys() {
        record(&mut found, *id);
    }
    let no_header: BTreeSet<ImportId> = found.keys().filter(|id| !with_header.contains(id)).copied().collect();
    // (an exceptions value that cannot be read costs lines of a report, not data)
    let unreadable_data: BTreeSet<ImportId> =
        unread.values.keys().filter(|(table, _, _)| *table != ImportTable::Exceptions).map(|(_, id, _)| ImportId(*id)).collect();
    let is_damaged = |id: &ImportId, rec: &ImportRecord| no_header.contains(id) || unreadable_data.contains(id) || rec.has_gap();
    cat.set_damaged_imports(found.iter().filter(|(id, rec)| is_damaged(id, rec)).map(|(id, _)| *id).collect());
    cat.set_imports_without_header(no_header);
    let mut unread_exceptions: BTreeMap<ImportId, BTreeSet<u64>> = BTreeMap::new();
    for (table, id, no) in unread.values.keys() {
        if *table == ImportTable::Exceptions {
            unread_exceptions.entry(ImportId(*id)).or_default().insert(*no);
        }
    }
    cat.set_unread_exceptions(unread_exceptions);
    cat.imports = found.into_iter().map(|(id, rec)| (id, Arc::new(rec))).collect();
    Ok(())
}

/// What bringing the journal in line wrote and deleted.
#[derive(Default)]
pub(super) struct Written {
    /// Values written.
    pub(super) values: usize,
    /// Values deleted by the key range of an import's end (read or not), and the headers written or deleted.
    pub(super) cleared: Vec<ImportKey>,
}

/// Bring the journal's tables in line with `cat`, writing only what differs from `before` (`full`: everything, into empty
/// tables). A chunk's rows never change once written; its before-images and exceptions go when the import ends.
pub(super) fn write(
    txn: &redb::WriteTransaction,
    before: &BTreeMap<ImportId, Arc<ImportRecord>>,
    cat: &Catalog,
    full: bool,
) -> Result<Written> {
    let now = cat.imports();
    let mut out = Written::default();
    let mut ht = txn.open_table(IMPORT_HEADER).map_err(dberr)?;
    let mut ct = txn.open_table(IMPORT_CHUNK).map_err(dberr)?;
    let mut bt = txn.open_table(IMPORT_BEFORE).map_err(dberr)?;
    let mut xt = txn.open_table(IMPORT_EXCEPTIONS).map_err(dberr)?;
    // an import that is gone: all four tables, by its whole key range
    for id in before.keys().filter(|id| !now.contains_key(id)) {
        ht.remove(id.0).map_err(dberr)?;
        out.cleared.push((ImportTable::Header, id.0, 0));
        for (which, t) in [(ImportTable::Chunk, &mut ct), (ImportTable::Before, &mut bt), (ImportTable::Exceptions, &mut xt)] {
            clear_range(t, which, id.0, &mut out.cleared, |_| false)?;
        }
    }
    for (id, rec) in now {
        let old = before.get(id).filter(|_| !full);
        if old.is_some_and(|o| Arc::ptr_eq(o, rec)) {
            continue;
        }
        if old.is_none_or(|o| o.header != rec.header) && !cat.import_header_is_stand_in(*id) {
            let json = sealed::seal_json(T_IMPORT_HEADER, &id.0.to_le_bytes(), rec.header.as_ref()).map_err(|e| CatalogError::Io(e.to_string()))?;
            ht.insert(id.0, json.as_slice()).map_err(dberr)?;
            out.values += 1;
            out.cleared.push((ImportTable::Header, id.0, 0));
        }
        sync(&mut ct, T_IMPORT_CHUNK, id.0, old.map(|o| &o.chunks), &rec.chunks, &mut out.values)?;
        sync(&mut bt, T_IMPORT_BEFORE, id.0, old.map(|o| &o.before), &rec.before, &mut out.values)?;
        sync(&mut xt, T_IMPORT_EXCEPTIONS, id.0, old.map(|o| &o.exceptions), &rec.exceptions, &mut out.values)?;
        if rec.header.status.is_terminal() {
            // the import is over: no before-image or exception of it is any use, nor is a chunk the record does not hold
            clear_range(&mut bt, ImportTable::Before, id.0, &mut out.cleared, |_| false)?;
            clear_range(&mut xt, ImportTable::Exceptions, id.0, &mut out.cleared, |_| false)?;
            clear_range(&mut ct, ImportTable::Chunk, id.0, &mut out.cleared, |no| rec.chunks.contains_key(&no))?;
        }
    }
    Ok(out)
}

/// Delete from `t` every value of `import` whose chunk number `keep` does not keep, noting each in `cleared`.
fn clear_range(
    t: &mut redb::Table<(u128, u64), &[u8]>,
    which: ImportTable,
    import: u128,
    cleared: &mut Vec<ImportKey>,
    keep: impl Fn(u64) -> bool,
) -> Result<()> {
    t.retain_in((import, 0)..=(import, u64::MAX), |k, _| {
        let keep = keep(k.1);
        if !keep {
            cleared.push((which, k.0, k.1));
        }
        keep
    })
    .map_err(dberr)?;
    Ok(())
}

fn sync<V: serde::Serialize>(
    t: &mut redb::Table<(u128, u64), &[u8]>,
    name: &str,
    id: u128,
    old: Option<&BTreeMap<u64, Arc<V>>>,
    now: &BTreeMap<u64, Arc<V>>,
    written: &mut usize,
) -> Result<()> {
    if let Some(old) = old {
        for no in old.keys().filter(|no| !now.contains_key(no)) {
            t.remove((id, *no)).map_err(dberr)?;
        }
    }
    for (no, v) in now {
        if old.and_then(|o| o.get(no)).is_some_and(|b| Arc::ptr_eq(b, v)) {
            continue;
        }
        let key = (id, *no);
        let json = sealed::seal_json(name, <(u128, u64) as redb::Value>::as_bytes(&key).as_ref(), v.as_ref())
            .map_err(|e| CatalogError::Io(e.to_string()))?;
        t.insert(key, json.as_slice()).map_err(dberr)?;
        *written += 1;
    }
    Ok(())
}
