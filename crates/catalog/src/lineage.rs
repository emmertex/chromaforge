//! `lineage.json`: which library a folder is, and where its photo ids were forked.
//!
//! A cache keyed by photo id is right only for the catalog it was made against. Restoring an older catalog lowers the id
//! counter, and photos imported after the backup then get ids that older caches (or the folder's newer ones) already use.
//! The lineage is a chain of epochs, each a random id; the chain a folder carries and the chain a backup carries say
//! whether they share a history, and the `forkAt` of an epoch (the `next_photo` at which it was closed) bounds the ids
//! they certainly agree on. This module reads, checks and writes the file, and mints it; what a restore does with two
//! chains is the restore's.
//!
//! It is its own file, not a key of `catalog-settings.json`: an older build rewrites the settings struct and drops keys
//! it does not know, which would erase the proof on a round trip through one; an unknown file it leaves alone.
//!
//! `highWater` is the largest `next_photo` seen at a backup. It is written only when it rises, so a library nobody has
//! backed up since the last backup is not touched, and a failed write never fails the backup.

use std::path::Path;

use serde::{Deserialize, Serialize};

pub const LINEAGE_FILE: &str = "lineage.json";
/// A chain longer than this counts as unreadable. It is never cut from the front: that would destroy the prefix a chain
/// shares with another.
pub const MAX_EPOCHS: usize = 1_024;
/// The most a lineage file is read as: far above [`MAX_EPOCHS`] epochs.
const MAX_BYTES: u64 = 1 << 20;

/// One stretch of a library's history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Epoch {
    /// 32 lower-case hex digits: 128 random bits.
    pub id: String,
    /// The `next_photo` at which the epoch was closed; absent on the current (last) one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lineage {
    pub epochs: Vec<Epoch>,
    /// The largest `next_photo` seen at a backup.
    #[serde(default)]
    pub high_water: u64,
}

impl Lineage {
    /// A chain of one fresh epoch, its high water `next_photo`.
    pub fn minted(next_photo: u64) -> Result<Lineage, String> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|e| format!("no random ids: {e}"))?;
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        Ok(Lineage { epochs: vec![Epoch { id, fork_at: None }], high_water: next_photo })
    }

    /// The current epoch: the last.
    pub fn current(&self) -> Option<&Epoch> {
        self.epochs.last()
    }

    /// Whether the chain is one a restore may reason with: not empty, not over [`MAX_EPOCHS`], each id 32 lower-case hex
    /// digits and none twice, every epoch but the last closed at a `forkAt` (never before the one before it), the last
    /// not.
    pub fn check(&self) -> Result<(), String> {
        if self.epochs.is_empty() {
            return Err("the chain has no epoch".into());
        }
        if self.epochs.len() > MAX_EPOCHS {
            return Err(format!("the chain has more than {MAX_EPOCHS} epochs"));
        }
        let last = self.epochs.len() - 1;
        let mut before = 0u64;
        for (i, e) in self.epochs.iter().enumerate() {
            if e.id.len() != 32 || !e.id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
                return Err(format!("epoch {i} has an id that is not 32 hex digits"));
            }
            if self.epochs.iter().take(i).any(|p| p.id == e.id) {
                return Err(format!("epoch {i} repeats an earlier id"));
            }
            match (i == last, e.fork_at) {
                (true, Some(_)) => return Err("the current epoch is closed".into()),
                (false, None) => return Err(format!("epoch {i} is not the last and is not closed")),
                (false, Some(at)) => {
                    if at < before {
                        return Err(format!("epoch {i} was closed before the one before it"));
                    }
                    before = at;
                }
                (true, None) => {}
            }
        }
        Ok(())
    }
}

/// The lineage of the library folder `dir`: `None` when it has none, and an error (with the reason) when the file is
/// there and cannot be used (unreadable, not a regular file, too large, not JSON, or a chain [`Lineage::check`] refuses).
pub fn read(dir: &Path) -> Result<Option<Lineage>, String> {
    let bytes = match crate::safe_file::read_no_follow_max(&dir.join(LINEAGE_FILE), MAX_BYTES) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{LINEAGE_FILE} can't be read: {e}")),
    };
    let lineage: Lineage = serde_json::from_slice(&bytes).map_err(|e| format!("{LINEAGE_FILE} isn't a lineage: {e}"))?;
    lineage.check().map_err(|why| format!("{LINEAGE_FILE} can't be used: {why}"))?;
    Ok(Some(lineage))
}

/// Write `lineage` as the lineage of `dir`, atomically.
pub fn write(dir: &Path, lineage: &Lineage) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(lineage).map_err(|e| e.to_string())?;
    crate::safe_file::write_atomic(&dir.join(LINEAGE_FILE), &json).map_err(|e| format!("{LINEAGE_FILE} can't be written: {e}"))
}

/// The lineage of `dir` at a backup, with `next_photo` the id counter now: minted when the folder has none, and its high
/// water raised (and only then written) when `next_photo` is above it. A file that is there and cannot be used is not
/// overwritten: the error says why, and the caller goes on without a lineage.
pub fn ensure(dir: &Path, next_photo: u64) -> Result<Lineage, String> {
    match read(dir)? {
        None => {
            let minted = Lineage::minted(next_photo)?;
            write(dir, &minted)?;
            Ok(minted)
        }
        Some(mut lineage) => {
            if next_photo > lineage.high_water {
                lineage.high_water = next_photo;
                write(dir, &lineage)?;
            }
            Ok(lineage)
        }
    }
}
