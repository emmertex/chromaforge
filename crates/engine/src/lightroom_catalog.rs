//! Direct, read-only Lightroom Classic catalog import. SQLite pages are read in Rust;
//! Lightroom, Python and a C SQLite runtime are not needed. Original paths stay in place.
//! Raw settings are archived before mutation; mapped edits are approximations, not Adobe renders.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::SystemTime;

#[cfg(test)]
static AFTER_DATABASE_INIT_HOOK: std::sync::Mutex<Vec<(PathBuf, fn(&Path))>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
use crate::lightroom_sqlite::wal_checksum;
use crate::lightroom_sqlite::{Database, Value as SqlValue};
use lcc_catalog::{Album, Flag, Op, Photo, PhotoId, Source};
use lcc_geom::{Affine, Orientation, Point, Rect};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) type Row = BTreeMap<String, Value>;
const COMMAND: &str = "library.importLightroom";

fn error(why: impl Into<String>) -> crate::EngineError {
    crate::EngineError::BadParams { cmd: COMMAND.into(), msg: why.into() }
}

fn text<'a>(r: &'a Row, k: &str) -> &'a str {
    r.get(k).and_then(Value::as_str).unwrap_or("")
}
/// Whether a collection row is a smart collection: its `creationId` names one (`com.adobe.ag.library.smart_collection`).
/// The import's smart albums and the collections a Collection rule can match both go by this one test.
fn is_smart_collection(r: &Row) -> bool {
    text(r, "creationId").contains("smart")
}
/// Whether a collection row is a collection set: its `creationId` names one (`com.adobe.ag.library.group`). The
/// import's folders and the collections a Collection rule can match both go by this one test.
fn is_collection_set(r: &Row) -> bool {
    text(r, "creationId").contains("group")
}
/// Whether a collection row is a saved print (`com.adobe.ag.print`; an unsaved one is `….print.unsaved`).
fn is_saved_print(r: &Row) -> bool {
    text(r, "creationId") == "com.adobe.ag.print"
}
/// Seconds from the Unix epoch to 2001-01-01T00:00:00Z, where Lightroom's times start.
const LIGHTROOM_EPOCH: i64 = 978_307_200;
/// When Lightroom last changed the image (`Adobe_images.touchTime`: seconds since 2001-01-01T00:00:00Z, also for
/// metadata changes), as the library writes times. `None` when it is missing, not a number, not after 2001 or past
/// the years a date holds.
fn touch_time(image: &Row) -> Option<String> {
    let secs = image.get("touchTime").and_then(Value::as_f64).filter(|t| t.is_finite() && *t > 0.0)?;
    // (a cast saturates: a huge time fails the checked add or the year check)
    lcc_catalog::dates::local((secs.floor() as i64).checked_add(LIGHTROOM_EPOCH)?)
}
/// Whether Lightroom never touched the image: `Adobe_images.touchTime` and `touchCount` are both 0 (Lightroom 6 to
/// Lightroom Classic 16 write that for a photo imported and left alone). A 0 time with a count above 0, or with no
/// count in the catalog, is not this: the time is then one that can't be read.
fn never_touched(image: &Row) -> bool {
    let zero = |k: &str| image.get(k).and_then(Value::as_f64) == Some(0.0);
    zero("touchTime") && zero("touchCount")
}
fn number(r: &Row, k: &str) -> i64 {
    r.get(k).and_then(Value::as_f64).filter(|n| n.is_finite()).unwrap_or(0.0) as i64
}

pub(crate) fn number_for_job(r: &Row, k: &str) -> i64 {
    number(r, k)
}
/// The photo a side-table row (develop settings, XMP, keywords, history, snapshots, collection members) belongs to:
/// its `image` as a whole number, or `None` when that is missing, NULL, text or a fraction. [`number`] would read
/// those as 0, giving the row to a photo whose `id_local` is 0, and 2.5 as 2, giving it to photo 2.
fn image_of(r: &Row) -> Option<i64> {
    id_of(r, "image")
}
/// The record a row's `k` column names: its value as a whole number, or `None` when that is missing, NULL, text, a
/// fraction or out of `i64` range. [`number`] reads a missing, NULL or text value as 0, naming the record whose
/// `id_local` is 0, and truncates a fraction (1.5 names record 1).
fn id_of(r: &Row, k: &str) -> Option<i64> {
    let n = r.get(k)?.as_number()?;
    let f = n.as_f64()?;
    // An integer goes through f64 as [`number`] takes the `id_local` of the record it names, so both get the same key
    // past 2^53 too (read exactly, the row would miss its rounded record and be lost without a warning).
    if n.is_i64() {
        return Some(f as i64);
    }
    // (2^63 is the first value past i64::MAX; a cast would saturate onto a real id)
    (f.fract() == 0.0 && f >= i64::MIN as f64 && f < 9_223_372_036_854_775_808.0).then_some(f as i64)
}
/// One warning for the `count` rows of `table` whose `image` names no photo; `outcome` says what became of them.
fn warn_unkeyed(table: &str, count: usize, outcome: &str, warnings: &mut Vec<String>) {
    match count {
        0 => {}
        1 => warnings.push(format!("{table}: 1 record {outcome}; its image is not a photo id")),
        n => warnings.push(format!("{table}: {n} records {outcome}; their image is not a photo id")),
    }
}
pub(crate) fn key(path: &str) -> String {
    let p = path.replace('\\', "/");
    if cfg!(windows) { p.to_lowercase() } else { p }
}
pub(crate) fn source_path(p: &Photo) -> Option<&str> {
    match &p.source {
        Source::File { path } => Some(path),
        _ => None,
    }
}

/// Tables that hold what a user made in Lightroom and that the import doesn't read, with what they hold: one that
/// has rows is named in the import's warnings ([`Reader::report_unread_tables`]). The names are as other catalog
/// readers describe them, not checked against every Lightroom version (issue #1591, entry 6).
const UNREAD_TABLES: [(&str, &str); 5] = [
    ("AgLibraryFace", "face regions and people"),
    ("AgLibraryKeywordSynonym", "keyword synonyms"),
    ("AgLibraryPublishedCollection", "publish services (Import Lightroom Publish Services brings in Immich ones)"),
    ("AgPhotoProperty", "plug-in metadata"),
    ("AgPhotoComment", "comments from publish services"),
];

/// The key an image row carries its Exif camera model under, where that camera corrects its lens itself
/// ([`Reader::own_lens_cameras`]). Not `cameraModel`: that fills the record's camera fields.
const EXIF_CAMERA_MODEL: &str = "exifCameraModel";

/// The columns the import reads of each table it reads, as Lightroom 6 to Lightroom Classic 16 define them: one
/// that is missing reads as blank or 0, so [`Reader::report_schema`] names it (issue #1590, entry 4).
const READ_COLUMNS: [(&str, &[&str]); 10] = [
    (
        "Adobe_images",
        &["id_local", "rootFile", "masterImage", "copyName", "rating", "pick", "colorLabels", "captureTime", "orientation", "fileFormat"],
    ),
    ("AgLibraryFile", &["id_local", "folder", "idx_filename"]),
    ("AgLibraryFolder", &["id_local", "rootFolder", "pathFromRoot"]),
    ("AgLibraryRootFolder", &["id_local", "absolutePath"]),
    ("Adobe_imageDevelopSettings", &["image", "text"]),
    ("Adobe_AdditionalMetadata", &["image", "xmp"]),
    ("AgLibraryIPTC", &["image", "caption"]),
    ("AgLibraryKeyword", &["id_local", "name", "parent"]),
    ("AgLibraryKeywordImage", &["image", "tag"]),
    ("Adobe_libraryImageDevelopHistoryStep", &["image", "text"]),
];

/// The catalog versions the import has been checked against: 3 to 15. "Checked" means a real catalog of that version
/// imports with no missing-column warning. A catalog's `Adobe_DBVersion` is the catalog's own version, not the
/// app's, and starts with its major version in two digits, as other catalog readers parse it. Catalogs tried:
/// `0600008` (Lightroom 6.3, 6.6 and 6.14 alike), `1300000` (Lightroom Classic 13), `1500000` (Classic 15.3) and
/// `1504001` (Classic 16.0). The majors between are assumed to follow, so the range stays contiguous; 14 is the one
/// no catalog has been seen for.
const CHECKED_MAJOR_VERSIONS: std::ops::RangeInclusive<u32> = 3..=15;

/// The warning for a catalog whose `Adobe_DBVersion` is outside [`CHECKED_MAJOR_VERSIONS`] or can't be read; none
/// for a checked one, or a catalog without the variable (a test's, or a tool's).
fn version_note(version: Option<&str>) -> Option<String> {
    let version = version?.trim();
    let shown: String = version.chars().take(32).collect();
    let major = version.get(..2).filter(|d| d.bytes().all(|b| b.is_ascii_digit())).and_then(|d| d.parse::<u32>().ok());
    match major {
        Some(n) if CHECKED_MAJOR_VERSIONS.contains(&n) => None,
        Some(_) => Some(format!(
            "this catalog's version ({shown}) is one this import hasn't been checked against (catalog versions 3 to 15, the newest being Lightroom Classic 16's): check the imported photos"
        )),
        None => Some(format!("this catalog's version ({shown}) can't be read: check the imported photos")),
    }
}

pub(crate) struct Reader {
    db: Database,
    /// Bytes of history-step or snapshot settings one table may decode ([`settings_budget`]).
    settings_budget: usize,
    /// The memory the whole read may keep ([`import_memory_budget`]), and how much of it is spent.
    memory: MemoryBudget,
    /// What table walks left out record by record (see [`crate::lightroom_sqlite::WalkStats`]), for the warnings.
    notes: std::sync::Mutex<Vec<String>>,
}
/// The longest XMP packet kept for one image (what a compressed one may expand to). The bound is per
/// image, never a running total, so the size of a catalog alone cannot drop a packet (upstream #3674).
const MAX_XMP_PACKET: usize = 16 << 20;
/// The least memory a catalog read may keep, on any machine (a catalog of tens of thousands of photos fits).
const MIN_IMPORT_MEMORY: u64 = 1 << 30;
/// The memory a catalog read may keep when the platform says nothing about its memory.
const IMPORT_MEMORY_UNKNOWN: u64 = 8 << 30;
/// The setting (an environment variable, `<PREFIX>_LIGHTROOM_IMPORT_MEMORY`, in GiB) that sets the memory a
/// catalog read may keep, past or below [`import_memory_budget`]'s choice.
pub(crate) const IMPORT_MEMORY_ENV: &str = "LIGHTROOM_IMPORT_MEMORY";

/// The memory a Lightroom catalog read may keep (issue #1361), in place of the fixed row count it had: three quarters
/// of what is free now (`free_memory`), or half the machine (`total_memory`) when that isn't known, and never less
/// than [`MIN_IMPORT_MEMORY`]. `override_gib` (from [`IMPORT_MEMORY_ENV`]) replaces it. What the read keeps grows
/// with the catalog's rows and what they hold, not their number, so a count suited one machine and failed the rest.
pub(crate) fn import_memory_budget(total_memory: Option<u64>, free_memory: Option<u64>, override_gib: Option<f64>) -> usize {
    if let Some(gib) = override_gib.filter(|g| g.is_finite() && *g > 0.0) {
        // saturating float to int: a huge figure is "all of it"
        return ((gib * f64::from(1u32 << 30)) as u64).try_into().unwrap_or(usize::MAX);
    }
    let bytes = match (free_memory, total_memory) {
        (Some(free), _) => free / 4 * 3,
        (None, Some(total)) => total / 2,
        (None, None) => IMPORT_MEMORY_UNKNOWN,
    };
    usize::try_from(bytes.max(MIN_IMPORT_MEMORY)).unwrap_or(usize::MAX)
}

/// [`import_memory_budget`] on this machine, with the [`IMPORT_MEMORY_ENV`] override.
fn import_memory_budget_here() -> usize {
    let total = crate::memory::total_ram().map(|m| m as u64);
    let override_gib = lcc_brand::env(IMPORT_MEMORY_ENV).and_then(|v| v.trim().parse::<f64>().ok());
    import_memory_budget(total, lcc_sysmem::available(), override_gib)
}

/// What a catalog read keeps in memory, charged as it is kept, against one budget for the whole read.
pub(crate) struct MemoryBudget {
    limit: usize,
    used: std::sync::atomic::AtomicUsize,
    /// Set once a charge passed the limit: the read can't finish, so no table is skipped for it.
    exceeded: AtomicBool,
}

impl MemoryBudget {
    pub(crate) fn new(limit: usize) -> Self {
        Self { limit, used: std::sync::atomic::AtomicUsize::new(0), exceeded: AtomicBool::new(false) }
    }

    /// Charge `bytes` that are kept; past the budget, an error that says what was kept, what may be, and how to
    /// allow more.
    fn charge(&self, bytes: usize) -> Result<(), String> {
        let before = self.used.fetch_add(bytes, Ordering::Relaxed);
        let now = before.saturating_add(bytes);
        if now <= self.limit {
            return Ok(());
        }
        self.exceeded.store(true, Ordering::Relaxed);
        let gib = |b: usize| b as f64 / f64::from(1u32 << 30);
        Err(format!(
            "the catalog needs more memory than the import may use on this computer ({:.1} GiB read when the \
             limit of {:.1} GiB was reached); close other apps and retry, or set {}=<GiB> to allow more",
            gib(now),
            gib(self.limit),
            lcc_brand::env_var(IMPORT_MEMORY_ENV)
        ))
    }
}

/// About what `row` takes in memory: each column's name and value, and the map's share per entry.
fn row_bytes(row: &Row) -> usize {
    row.iter().fold(0usize, |sum, (k, v)| sum.saturating_add(72).saturating_add(k.len()).saturating_add(value_bytes(v)))
}

/// About what `v`'s own allocations take (the [`Value`] itself is counted by its holder).
fn value_bytes(v: &Value) -> usize {
    match v {
        Value::String(s) => s.len(),
        Value::Array(a) => a.iter().fold(a.len().saturating_mul(32), |sum, v| sum.saturating_add(value_bytes(v))),
        Value::Object(o) => o.iter().fold(0usize, |sum, (k, v)| sum.saturating_add(72).saturating_add(k.len()).saturating_add(value_bytes(v))),
        _ => 0,
    }
}
/// The fewest bytes of history-step or snapshot settings one table may decode, on any machine: the fixed budget
/// every catalog had before the budget was derived from the catalog and the machine (issue #1312).
const MIN_DECODED_SETTINGS: usize = 32 << 20;
/// How many times its share of the catalog file a table's settings may decode to. Lightroom's settings text
/// compresses about 10:1, so a real catalog's settings always fit; a hostile file whose BLOBs claim more than this
/// can't make the reader allocate past it.
const SETTINGS_EXPANSION: u64 = 32;
/// The memory one table's settings may take when the platform doesn't say how much it has.
const SETTINGS_MEMORY_UNKNOWN: u64 = 1 << 30;

/// Bytes of history-step or snapshot settings one table may decode (issue #1312): no more than the catalog's
/// `source_bytes` can hold ([`SETTINGS_EXPANSION`] times them), no more than a quarter of the machine's memory
/// (`total_memory`) or half of what is free now (`free_memory`), and never less than [`MIN_DECODED_SETTINGS`]. A
/// bigger catalog or a bigger machine gets proportionally more, and a table past it still keeps every photo's
/// newest settings first ([`admit_newest_first`]).
pub(crate) fn settings_budget(source_bytes: u64, total_memory: Option<u64>, free_memory: Option<u64>) -> usize {
    let from_file = source_bytes.saturating_mul(SETTINGS_EXPANSION);
    let from_memory = match (total_memory.map(|m| m / 4), free_memory.map(|m| m / 2)) {
        (Some(total), Some(free)) => total.min(free),
        (Some(one), None) | (None, Some(one)) => one,
        (None, None) => SETTINGS_MEMORY_UNKNOWN,
    };
    usize::try_from(from_file.min(from_memory)).unwrap_or(usize::MAX).max(MIN_DECODED_SETTINGS)
}

/// [`settings_budget`] for a catalog of `source_bytes` on this machine.
fn settings_budget_here(source_bytes: u64) -> usize {
    let total = crate::memory::total_ram().map(|m| m as u64);
    settings_budget(source_bytes, total, lcc_sysmem::available())
}

/// A compressed settings value [`Reader::grouped_within`] met, kept so the budget can be spent again, newest first,
/// when the table holds more than it.
struct Charged {
    image: i64,
    /// Where its row is in its image's rows.
    slot: usize,
    /// Its row's `dateCreated` (0 without one) and `id_local`: the newest of an image is the largest.
    when: f64,
    id: i64,
    declared: usize,
    decoded: bool,
}

/// Which of `charged` fit `budget` when it is spent on every image's newest value first, then every image's second
/// newest, and so on: a table past its budget leaves each photo its latest steps rather than spending all of it on
/// the photos that come first in the table (issue #1312). Ties go in table order.
fn admit_newest_first(charged: &[Charged], budget: usize) -> Vec<bool> {
    let mut by_image: HashMap<i64, Vec<usize>> = HashMap::new();
    for (i, c) in charged.iter().enumerate() {
        by_image.entry(c.image).or_default().push(i);
    }
    let mut rank = vec![0usize; charged.len()];
    for list in by_image.values_mut() {
        list.sort_by(|&a, &b| match (charged.get(a), charged.get(b)) {
            (Some(a), Some(b)) => b.when.total_cmp(&a.when).then(b.id.cmp(&a.id)),
            _ => std::cmp::Ordering::Equal,
        });
        for (r, &i) in list.iter().enumerate() {
            if let Some(slot) = rank.get_mut(i) {
                *slot = r;
            }
        }
    }
    let mut order: Vec<usize> = (0..charged.len()).collect();
    order.sort_by_key(|&i| (rank.get(i).copied().unwrap_or(usize::MAX), i));
    let mut admitted = vec![false; charged.len()];
    let mut left = budget;
    for i in order {
        let (Some(c), Some(yes)) = (charged.get(i), admitted.get_mut(i)) else { continue };
        if c.declared <= left {
            left -= c.declared;
            *yes = true;
        }
    }
    admitted
}
/// Set (to `true`) on a history-step or snapshot row left past its table's settings budget ([`settings_budget`]), whose settings were left
/// undecoded. Not a Lightroom column: it tells the archive's reader why the row has no `text`, and keeps the row out
/// of the per-image "could not be read" count, since the table's one warning already covers it.
const OVER_DECODE_BUDGET: &str = "_overDecodeBudget";

/// The column of table `name` that Lightroom Classic 13 and later store as compressed text (see [`decode_compressed`]),
/// and what a warning calls one and several of its rows.
fn compressed_settings(name: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match name {
        "Adobe_libraryImageDevelopHistoryStep" => Some(("text", "history step", "history steps")),
        "Adobe_libraryImageDevelopSnapshot" => Some(("text", "snapshot", "snapshots")),
        _ => None,
    }
}

impl Reader {
    /// A reader of `db`, a catalog of `source_bytes` (its file and committed WAL together).
    pub(crate) fn new(db: Database, source_bytes: u64) -> Self {
        Self::with_memory(db, source_bytes, import_memory_budget_here())
    }

    /// [`Reader::new`] that may keep `memory` bytes in all.
    pub(crate) fn with_memory(db: Database, source_bytes: u64, memory: usize) -> Self {
        Self { db, settings_budget: settings_budget_here(source_bytes), memory: MemoryBudget::new(memory), notes: std::sync::Mutex::new(Vec::new()) }
    }

    /// Charge `bytes` that the read keeps for `what` to its memory budget ([`import_memory_budget`]).
    fn charge(&self, what: &str, bytes: usize) -> Result<(), String> {
        self.memory.charge(bytes).map_err(|e| format!("{what}: {e}"))
    }

    /// Whether the read has needed more memory than its budget: it fails then, rather than skipping a table and
    /// importing every photo without what that table holds.
    fn out_of_memory(&self) -> bool {
        self.memory.exceeded.load(Ordering::Relaxed)
    }

    /// The notes table walks have left so far, taken (each is reported once).
    pub(crate) fn take_notes(&self) -> Vec<String> {
        std::mem::take(&mut *self.notes.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// Stream `name`'s rows to `f`, one at a time: the table is never collected whole, so a catalog's large develop,
    /// history and metadata tables cost only what `f` keeps, and its pages are read from the file one at a time. A
    /// missing table yields no rows unless `required`. `Blob` columns never become JSON; they reach `f` separately,
    /// as (column, bytes), and are dropped after it. `kept` says that `f` keeps every row: each is charged to the
    /// read's memory budget ([`import_memory_budget`]), which stops the walk once the catalog needs more than it.
    pub(crate) fn each_row(
        &self,
        name: &str,
        required: bool,
        kept: bool,
        cancel: &AtomicBool,
        f: impl FnMut(Row, Vec<(&str, Vec<u8>)>) -> Result<(), String>,
    ) -> Result<(), String> {
        self.each_row_with(name, required, kept, None, cancel, f)
    }

    /// [`Self::each_row`] that, given `large`, also reads records past the reader's size limit, their large values
    /// through `large`'s filter for the column (named) they are in (issue #1311).
    pub(crate) fn each_row_with(
        &self,
        name: &str,
        required: bool,
        kept: bool,
        large: Option<&dyn Fn(&str, bool) -> Option<Box<dyn crate::lightroom_sqlite::ValueFilter>>>,
        cancel: &AtomicBool,
        mut f: impl FnMut(Row, Vec<(&str, Vec<u8>)>) -> Result<(), String>,
    ) -> Result<(), String> {
        // one step per table (issue #1363): a read that hangs or is killed names the table and how many rows it had
        // read; table names are the catalog's schema, never a user's text
        let mut span = lcc_diag::span(lcc_diag::Subsystem::Reader, "read_table", lcc_diag::Class::Top, &[("table", lcc_diag::Val::text(name))]);
        let mut rows = 0u64;
        let read = self.walk_rows(name, required, kept, large, cancel, |row, blobs| {
            rows = rows.saturating_add(1);
            span.note("rows", lcc_diag::Val::U64(rows));
            f(row, blobs)
        });
        span.set("rows", lcc_diag::Val::U64(rows));
        span.finish(match &read {
            Ok(()) => lcc_diag::Outcome::Ok,
            Err(_) if cancel.load(Ordering::Relaxed) => lcc_diag::Outcome::Cancelled,
            Err(_) => lcc_diag::Outcome::Failed,
        });
        read
    }

    /// [`Self::each_row_with`]'s walk, without its diagnostics step.
    fn walk_rows(
        &self,
        name: &str,
        required: bool,
        kept: bool,
        large: Option<&dyn Fn(&str, bool) -> Option<Box<dyn crate::lightroom_sqlite::ValueFilter>>>,
        cancel: &AtomicBool,
        mut f: impl FnMut(Row, Vec<(&str, Vec<u8>)>) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(t) = self.db.live_table(name, cancel)? else {
            // a table the schema defines in a way this reader can't use is not an absent one: say so, rather than
            // import every photo without what it holds (issue #1590)
            if self.db.is_unreadable_table(name) {
                return Err(format!("Lightroom table {name} is defined in a way this reader can't read (for example WITHOUT ROWID)"));
            }
            return if required { Err(format!("unsupported Lightroom catalog: missing {name}")) } else { Ok(()) };
        };
        let columns = t.column_names.as_ref().ok_or_else(|| format!("cannot read {name} columns"))?;
        let mut sink = |r: crate::lightroom_sqlite::Record| {
            ensure_read_active(cancel)?;
            let mut row = Row::new();
            let mut blobs = Vec::new();
            for (column, value) in columns.iter().zip(r.values) {
                let value = match value {
                    SqlValue::Null => Value::Null,
                    SqlValue::Integer(n) => json!(n),
                    SqlValue::Real(n) => json!(n),
                    SqlValue::Text(s) => json!(s),
                    SqlValue::Blob(bytes) => {
                        blobs.push((column.as_str(), bytes));
                        continue;
                    }
                };
                row.insert(column.clone(), value);
            }
            if kept {
                self.memory.charge(row_bytes(&row))?;
            }
            f(row, blobs)
        };
        let by_index = large.map(|large| move |i: usize, text: bool| columns.get(i).and_then(|c| large(c, text)));
        // no row cap: what a kept row holds is charged against the read's memory budget above (#1361)
        let walked = if let Some(by_index) = &by_index {
            self.db.for_each_row_with_large(t.rootpage, columns.len(), cancel, by_index, &mut sink)
        } else {
            self.db.for_each_row_with_cancel(t.rootpage, columns.len(), cancel, &mut sink)
        };
        let stats = walked.map_err(|e| format!("{name}: {e}"))?;
        let mut notes = stats.notes(name);
        if required && stats.skipped > 0 {
            // a required table's lost record is a photo, folder or file that can't come in: say so plainly
            notes.push(format!("Lightroom table {name} is required: the photos its unreadable records describe may be missing from the import"));
        }
        if !notes.is_empty() {
            self.notes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend(notes);
        }
        Ok(())
    }

    pub(crate) fn table(&self, name: &str, required: bool, cancel: &AtomicBool) -> Result<Vec<Row>, String> {
        let mut out = Vec::new();
        self.each_row(name, required, true, cancel, |row, _| {
            out.try_reserve(1).map_err(|_| format!("{name}: unable to reserve bounded rows"))?;
            out.push(row);
            Ok(())
        })?;
        Ok(out)
    }

    /// An optional table's read failed: cancellation and a failing or changed source file fail the import (a partial
    /// read of a catalog that is being written must not import); anything else skips the table with a warning.
    fn skip_optional(&self, name: &str, error: String, warnings: &mut Vec<String>, cancel: &AtomicBool) -> Result<(), String> {
        ensure_read_active(cancel)?;
        if self.db.has_observed_source_failure() || self.out_of_memory() {
            return Err(error);
        }
        warnings.push(format!("skipping optional Lightroom table {name}: {error}"));
        Ok(())
    }

    /// Each image's creator, from the IPTC values Lightroom harvests into `AgHarvestedIptcMetadata.creatorDataRef`,
    /// which points into `AgInternedIptcCreator.value` (issue #1591, entry 6). These names are as other catalog
    /// readers describe them, not checked against every Lightroom version: a catalog without both tables, or
    /// without those columns, gives no creators (the cached packet's stays).
    fn creators(&self, warnings: &mut Vec<String>, cancel: &AtomicBool) -> Result<Vec<(i64, String)>, String> {
        let names: HashMap<i64, String> = self
            .optional_table("AgInternedIptcCreator", warnings, cancel)?
            .into_iter()
            .filter(|r| !text(r, "value").trim().is_empty())
            .map(|r| (number(&r, "id_local"), text(&r, "value").trim().to_string()))
            .collect();
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for r in self.optional_table("AgHarvestedIptcMetadata", warnings, cancel)? {
            let (Some(image), Some(name)) = (image_of(&r), names.get(&number(&r, "creatorDataRef"))) else { continue };
            out.try_reserve(1).map_err(|_| "AgHarvestedIptcMetadata: unable to reserve creators".to_string())?;
            out.push((image, name.clone()));
        }
        Ok(out)
    }

    /// Each image whose camera corrects its lens itself (a checked Nikon Z body), with its Exif model:
    /// `AgHarvestedExifMetadata.cameraModelRef` into `AgInternedExifCameraModel.value`. Streamed, keeping only those
    /// images (a catalog holds millions of rows). A catalog without the tables gives none.
    fn own_lens_cameras(&self, warnings: &mut Vec<String>, cancel: &AtomicBool) -> Result<HashMap<i64, String>, String> {
        let models: HashMap<i64, String> = self
            .optional_table("AgInternedExifCameraModel", warnings, cancel)?
            .into_iter()
            .filter(|r| lcc_raw::nikon_corrects_lens(text(r, "value")))
            .map(|r| (number(&r, "id_local"), text(&r, "value").trim().to_string()))
            .collect();
        let mut out = HashMap::new();
        if models.is_empty() {
            return Ok(out);
        }
        let read = self.each_row("AgHarvestedExifMetadata", false, false, cancel, |r, _| {
            if let (Some(image), Some(model)) = (image_of(&r), id_of(&r, "cameraModelRef").and_then(|id| models.get(&id))) {
                self.memory.charge(model.len().saturating_add(64))?;
                out.try_reserve(1).map_err(|_| "AgHarvestedExifMetadata: unable to reserve camera models".to_string())?;
                out.insert(image, model.clone());
            }
            Ok(())
        });
        if let Err(e) = read {
            self.skip_optional("AgHarvestedExifMetadata", e, warnings, cancel)?;
        }
        Ok(out)
    }

    /// A warning for each table of [`UNREAD_TABLES`] that holds rows: what it keeps doesn't come across, and the
    /// import report says so instead of leaving it out unseen (issue #1591, entry 6). Only the first row is read.
    fn report_unread_tables(&self, warnings: &mut Vec<String>, cancel: &AtomicBool) -> Result<(), String> {
        for (table, what) in UNREAD_TABLES {
            ensure_read_active(cancel)?;
            if self.db.live_table(table, cancel)?.is_none() {
                continue;
            }
            // the walk stops at its first row; a table that can't be read is left unnamed, as it isn't imported anyway
            let mut found = false;
            let _stopped = self.each_row(table, false, false, cancel, |_, _| {
                found = true;
                Err("stop at the first row".to_string())
            });
            ensure_read_active(cancel)?;
            if found {
                warnings.push(format!("the catalog has {what} (Lightroom table {table}), which this import doesn't bring in"));
            }
        }
        Ok(())
    }

    /// A warning when the catalog's `Adobe_DBVersion` is outside the versions the import has been checked against,
    /// or can't be read, and one per table the import reads that lacks a column it reads (issue #1590, entry 4): a
    /// column renamed or dropped in another Lightroom version would otherwise read as blank or 0 unannounced.
    fn report_schema(&self, warnings: &mut Vec<String>, cancel: &AtomicBool) -> Result<(), String> {
        let mut version = None;
        if self.db.live_table("Adobe_variablesTable", cancel)?.is_some() {
            let read = self.each_row("Adobe_variablesTable", false, false, cancel, |r, _| {
                if text(&r, "name") == "Adobe_DBVersion" {
                    version = Some(r.get("value").map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string)).unwrap_or_default());
                }
                Ok(())
            });
            if let Err(e) = read {
                ensure_read_active(cancel)?;
                warnings.push(format!("the catalog's Lightroom version could not be read: {e}"));
            }
        }
        if let Some(note) = version_note(version.as_deref()) {
            warnings.push(note);
        }
        // only a catalog Lightroom wrote (one that carries its version) is held to Lightroom's columns
        if version.is_none() {
            return Ok(());
        }
        for (table, columns) in READ_COLUMNS {
            let Some(t) = self.db.live_table(table, cancel)? else { continue };
            let Some(have) = t.column_names.as_ref() else { continue };
            let missing: Vec<&str> = columns.iter().copied().filter(|c| !have.iter().any(|h| h.eq_ignore_ascii_case(c))).collect();
            if !missing.is_empty() {
                warnings.push(format!(
                    "Lightroom table {table} has no {} column: what it holds imports as blank (perhaps a Lightroom release this import wasn't checked against)",
                    missing.join(", ")
                ));
            }
        }
        Ok(())
    }

    fn optional_table(&self, name: &str, warnings: &mut Vec<String>, cancel: &AtomicBool) -> Result<Vec<Row>, String> {
        match self.table(name, false, cancel) {
            Ok(rows) => Ok(rows),
            Err(error) => {
                self.skip_optional(name, error, warnings, cancel)?;
                Ok(Vec::new())
            }
        }
    }

    /// An optional per-image table (history steps, snapshots), streamed into rows grouped by their `image` column.
    fn grouped(&self, name: &str, warnings: &mut Vec<String>, cancel: &AtomicBool) -> Result<HashMap<i64, Vec<Row>>, String> {
        self.grouped_within(name, self.settings_budget, warnings, cancel)
    }

    /// [`Self::grouped`], with the table's compressed settings column ([`compressed_settings`]) decoded within
    /// `budget` bytes for the whole table: each value is charged its declared length before it is inflated, even one
    /// that then fails to decode. When the table holds more than `budget`, it is spent again newest first
    /// ([`admit_newest_first`]) and the table read a second time for the values that now fit, so every photo keeps
    /// its latest settings; the rest get [`OVER_DECODE_BUDGET`], with one warning for all. A value that can't be
    /// decoded is left out of its row with a warning naming the image. Other BLOB columns are always left out.
    fn grouped_within(&self, name: &str, budget: usize, warnings: &mut Vec<String>, cancel: &AtomicBool) -> Result<HashMap<i64, Vec<Row>>, String> {
        let compressed = compressed_settings(name);
        let mut out: HashMap<i64, Vec<Row>> = HashMap::new();
        let mut decoding = Vec::new();
        let mut charged: Vec<Charged> = Vec::new();
        let mut left = budget;
        let mut over_budget = 0usize;
        let mut unkeyed = 0usize;
        let read = self.each_row(name, false, false, cancel, |mut r, blobs| {
            // a row that names no photo is left out (one warning for the table), not given to photo 0
            let Some(image) = image_of(&r) else {
                unkeyed += 1;
                return Ok(());
            };
            let rows = out.entry(image).or_default();
            if let Some((settings, what, _)) = compressed {
                for (column, bytes) in blobs.into_iter().filter(|(column, _)| *column == settings) {
                    // charged at its declared length before it is inflated (which never goes past that length), so
                    // a row that then fails to decode counts too; past the budget, the rest aren't inflated now
                    let declared = compressed_len(&bytes);
                    if let Some(declared) = declared {
                        charged.try_reserve(1).map_err(|_| format!("{name}: unable to reserve bounded rows"))?;
                        let when = r.get("dateCreated").and_then(Value::as_f64).filter(|n| n.is_finite()).unwrap_or(0.0);
                        let decoded = over_budget == 0 && declared <= left;
                        charged.push(Charged { image, slot: rows.len(), when, id: number(&r, "id_local"), declared, decoded });
                        if !decoded {
                            over_budget += 1;
                            r.insert(OVER_DECODE_BUDGET.to_string(), Value::Bool(true));
                            continue;
                        }
                    }
                    left -= declared.unwrap_or(0);
                    match decode_compressed(&bytes, "settings") {
                        Ok(text) => {
                            r.insert(column.to_string(), Value::String(text));
                        }
                        Err(why) => decoding.push(format!("image {image}: {what} {}: {why}", number(&r, "id_local"))),
                    }
                }
            }
            self.memory.charge(row_bytes(&r))?;
            rows.push(r);
            Ok(())
        });
        if let Err(error) = read {
            self.skip_optional(name, error, warnings, cancel)?;
            out.clear();
            return Ok(out);
        }
        if over_budget > 0
            && let Some((settings, what, _)) = compressed
        {
            over_budget = self.respend_newest_first(name, settings, what, budget, &charged, &mut out, &mut decoding, cancel).or_else(|error| {
                self.skip_optional(name, error, warnings, cancel)?;
                out.clear();
                Ok::<_, String>(0)
            })?;
        }
        warn_unkeyed(name, unkeyed, "skipped", warnings);
        warnings.extend(decoding);
        if let (Some((_, one, many)), 1..) = (compressed, over_budget) {
            let what = if over_budget == 1 { one } else { many };
            warnings.push(format!(
                "{over_budget} {what} read without their settings: more than {} MiB of settings in {name}, so each photo kept its newest ones",
                budget >> 20
            ));
        }
        Ok(out)
    }

    /// The second pass of [`Self::grouped_within`] for a table past its budget: settings decoded the first time that
    /// [`admit_newest_first`] leaves out are dropped, and the table is walked again (in the same order) to decode the
    /// ones it now lets in. Returns how many are still left out.
    #[allow(clippy::too_many_arguments)]
    fn respend_newest_first(
        &self,
        name: &str,
        settings: &str,
        what: &str,
        budget: usize,
        charged: &[Charged],
        out: &mut HashMap<i64, Vec<Row>>,
        decoding: &mut Vec<String>,
        cancel: &AtomicBool,
    ) -> Result<usize, String> {
        let admitted = admit_newest_first(charged, budget);
        let mut wanted = 0usize;
        for (c, &yes) in charged.iter().zip(&admitted) {
            let Some(row) = out.get_mut(&c.image).and_then(|rows| rows.get_mut(c.slot)) else { continue };
            match (c.decoded, yes) {
                // frees its memory before the second pass decodes what replaces it (one that failed to decode has
                // nothing to free, and its warning already says what happened to it)
                (true, false) if row.contains_key(settings) => {
                    row.remove(settings);
                    row.insert(OVER_DECODE_BUDGET.to_string(), Value::Bool(true));
                }
                (false, true) => wanted += 1,
                _ => {}
            }
        }
        if wanted > 0 {
            let mut seen = 0usize;
            self.each_row(name, false, false, cancel, |r, blobs| {
                let Some(image) = image_of(&r) else { return Ok(()) };
                for (_, bytes) in blobs.into_iter().filter(|(column, _)| *column == settings) {
                    if compressed_len(&bytes).is_none() {
                        continue;
                    }
                    let index = seen;
                    seen += 1;
                    let (Some(c), Some(true)) = (charged.get(index), admitted.get(index).copied()) else { continue };
                    // the file is checked for changes after the read; a walk that disagrees decodes nothing more
                    if c.decoded || c.image != image || c.id != number(&r, "id_local") {
                        continue;
                    }
                    let Some(row) = out.get_mut(&image).and_then(|rows| rows.get_mut(c.slot)) else { continue };
                    row.remove(OVER_DECODE_BUDGET);
                    match decode_compressed(&bytes, "settings") {
                        Ok(text) => {
                            row.insert(settings.to_string(), Value::String(text));
                        }
                        Err(why) => decoding.push(format!("image {image}: {what} {}: {why}", c.id)),
                    }
                }
                Ok(())
            })?;
        }
        Ok(out.values().flatten().filter(|r| r.contains_key(OVER_DECODE_BUDGET)).count())
    }

    /// Fill `out` with the as-shot white of each image in `wanted`, from the last of its history steps that has one.
    /// Streamed, a row at a time and none kept: only a wanted image's step is decoded, and each is bounded on its own.
    fn as_shot_whites(&self, wanted: &HashSet<i64>, cancel: &AtomicBool, out: &mut HashMap<i64, (f64, f64)>) -> Result<(), String> {
        self.each_row("Adobe_libraryImageDevelopHistoryStep", false, false, cancel, |r, blobs| {
            let Some(image) = image_of(&r) else { return Ok(()) };
            if !wanted.contains(&image) {
                return Ok(());
            }
            let white = match blobs.into_iter().find(|(column, _)| *column == "text") {
                Some((_, bytes)) => decode_compressed(&bytes, "settings").ok().as_deref().and_then(step_as_shot_white),
                None => step_as_shot_white(text(&r, "text")),
            };
            if let Some(white) = white {
                out.insert(image, white);
            }
            Ok(())
        })
    }

    /// `Adobe_imageDevelopSettings`, streamed into image id -> settings text. The photos' edits come from here, so a
    /// failure to read it fails the import rather than quietly bringing every photo in unedited.
    fn develop_settings(&self, cancel: &AtomicBool, warnings: &mut Vec<String>) -> Result<HashMap<i64, String>, String> {
        let mut out = HashMap::new();
        let mut unkeyed = 0usize;
        let read = self.each_row("Adobe_imageDevelopSettings", false, false, cancel, |r, _| {
            let Some(image) = image_of(&r) else {
                unkeyed += 1;
                return Ok(());
            };
            let settings = text(&r, "text");
            if !settings.is_empty() {
                self.memory.charge(settings.len().saturating_add(64))?;
                out.insert(image, settings.to_string());
            }
            Ok(())
        });
        warn_unkeyed("Adobe_imageDevelopSettings", unkeyed, "skipped", warnings);
        read.map_err(|e| {
            if cancel.load(Ordering::Relaxed) {
                e
            } else {
                format!("the Lightroom develop settings could not be read, so no photo would get its edits: {e}")
            }
        })?;
        Ok(out)
    }

    /// `Adobe_AdditionalMetadata`, streamed into image id -> its (decompressed) `xmp` packet. Only the packet is kept:
    /// it is all the import reads of the table, and at about 10 KB a photo it is most of what a large catalog's read
    /// keeps (issue #1361).
    fn xmp_table(&self, cancel: &AtomicBool) -> Result<(HashMap<i64, Value>, Vec<String>), String> {
        self.xmp_table_within(cancel, MAX_XMP_PACKET)
    }

    /// [`Self::xmp_table`] with each packet held to `max_packet` decoded bytes: a packet past it is left off
    /// its row and named in the warnings; the bound is per image, so the size of the catalog alone never
    /// drops a packet (upstream #3674).
    fn xmp_table_within(&self, cancel: &AtomicBool, max_packet: usize) -> Result<(HashMap<i64, Value>, Vec<String>), String> {
        let mut warnings = Vec::new();
        let mut out = HashMap::new();
        let mut unkeyed = 0usize;
        // a record past the reader's limit (a packet carrying a camera profile's table data) is read in pieces, its
        // `xmp` without those tables (issue #1311)
        let large = |column: &str, text: bool| -> Option<Box<dyn crate::lightroom_sqlite::ValueFilter>> {
            (column == "xmp").then(|| Box::new(XmpPacketFilter::new(!text, max_packet)) as Box<dyn crate::lightroom_sqlite::ValueFilter>)
        };
        let read = self.each_row_with("Adobe_AdditionalMetadata", false, false, Some(&large), cancel, |mut r, blobs| {
            let Some(image) = image_of(&r) else {
                unkeyed += 1;
                return Ok(());
            };
            let blobs_had_xmp = blobs.iter().any(|(column, _)| *column == "xmp");
            for (column, bytes) in blobs {
                if column != "xmp" {
                    continue;
                }
                // the declared size (the decode checks it) against what is left, before inflating
                let declared = bytes.get(..4).and_then(|s| <[u8; 4]>::try_from(s).ok()).map_or(0, |s| u32::from_be_bytes(s) as usize);
                let over = |n: usize| n > max_packet;
                // a packet declared past the bound is read without its camera-profile tables, which are most of it
                let decoded =
                    if over(declared) { strip_packet(&bytes, true, max_packet).map(Some) } else { decode_compressed(&bytes, "XMP").map(Some) };
                match decoded {
                    Ok(Some(packet)) if !over(packet.len()) => {
                        r.insert(column.to_string(), Value::String(packet));
                    }
                    Ok(_) => warnings.push(format!("image {image}: the XMP packet exceeds {} MiB; it is left out", max_packet >> 20)),
                    Err(error) => warnings.push(format!("image {image}: {error}")),
                }
            }
            // a text packet is held to the same bound as a decoded one (its tables taken out first)
            if let Some(len) = r.get("xmp").and_then(Value::as_str).map(str::len)
                && !blobs_had_xmp
                && len > max_packet
            {
                let text = r.remove("xmp");
                match text.as_ref().and_then(Value::as_str).map(|t| strip_packet(t.as_bytes(), false, max_packet)) {
                    Some(Ok(packet)) => {
                        r.insert("xmp".into(), Value::String(packet));
                    }
                    _ => warnings.push(format!("image {image}: the XMP packet exceeds {} MiB; it is left out", max_packet >> 20)),
                }
            }
            if let Some(packet) = r.remove("xmp").filter(|v| !v.is_null()) {
                self.memory.charge(value_bytes(&packet).saturating_add(64))?;
                out.insert(image, packet);
            }
            Ok(())
        });
        warn_unkeyed("Adobe_AdditionalMetadata", unkeyed, "skipped", &mut warnings);
        read?;
        Ok((out, warnings))
    }
}

/// A catalog photo's copyright notice and creator ([`CatalogPhoto::rights`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogRights {
    #[serde(default)]
    pub copyright: String,
    #[serde(default)]
    pub creator: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogPhoto {
    pub source_id: i64,
    pub uuid: String,
    pub path: String,
    pub image: Row,
    pub settings: String,
    pub xmp: String,
    pub keywords: Vec<String>,
    pub history: Vec<Row>,
    pub snapshots: Vec<Row>,
    /// The caption Lightroom shows, from its `AgLibraryIPTC` table: the cached XMP packet ([`CatalogPhoto::xmp`]) can
    /// lack it (upstream #4293, issue #4043). Empty when the table has none.
    #[serde(default)]
    pub caption: String,
    /// The copyright notice and creator Lightroom shows, from its IPTC tables, which win over the cached packet's
    /// as the caption does (issue #1591, entry 6). Empty where the catalog has none.
    #[serde(default)]
    pub rights: CatalogRights,
    /// Whether `path` may be looked at (derived when the catalog is read; not archived).
    #[serde(skip)]
    pub original: Original,
    /// Lightroom's as-shot `(Temperature, Tint)` for a Custom white balance, from its history: what the Kelvin in
    /// `settings` is measured from (upstream #3906; [`custom_as_shot`]). Not archived.
    #[serde(skip)]
    pub as_shot_white: Option<(f64, f64)>,
    /// A Capture One variant's develop settings ([`crate::capture_one_develop`]), in place of `settings`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_one: Option<Box<crate::capture_one_develop::CaptureOneDevelop>>,
}

/// Whether the original a catalog lists may be looked at. Its path is resolved with the catalog
/// as the document ([`crate::doc_path::resolve`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Original {
    /// `path` is a local file path, or one on the network share the catalog is on.
    Local,
    /// `path` is not a path on this computer (a catalog made on another system): the photo is
    /// kept as an offline record for later relinking, and the path is not looked at.
    #[default]
    NotHere,
    /// `path` is refused (why): it is on another computer or a device, or its folder or file name
    /// is an absolute path. The photo is reported missing and not added to the library.
    Refused(String),
}

impl CatalogPhoto {
    /// Whether the original is a file here; only a [`Original::Local`] path is looked at.
    pub fn original_is_file(&self) -> bool {
        self.original == Original::Local && Path::new(&self.path).is_file()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogImport {
    pub source: String,
    pub photos: Vec<CatalogPhoto>,
    pub collections: Vec<Row>,
    pub members: Vec<Row>,
    pub collection_content: Vec<Row>,
    /// `AgLibraryFolderStackImage` rows (`stack`, `image`, `position`, `collapsed`).
    #[serde(default)]
    pub stacks: Vec<Row>,
    pub warnings: Vec<String>,
    /// Catalog images left out because their records are incomplete; reported as data (not text)
    /// so each front end can say so in its own language.
    #[serde(default)]
    pub skipped: Vec<SkippedImage>,
}

/// A catalog image that was not imported, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedImage {
    /// The image's `Adobe_images.id_local`.
    pub image: i64,
    pub reason: SkipReason,
}

/// Why a catalog image was not imported. Lightroom leaves such records behind and ignores them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkipReason {
    /// Its `AgLibraryFile` record is gone, or its `rootFile` is not a whole number.
    MissingFile,
    /// Its file's `AgLibraryFolder` record is gone, or the file's `folder` is not a whole number.
    MissingFolder,
    /// Its folder's `AgLibraryRootFolder` record is gone, or the folder's `rootFolder` is not a whole number.
    MissingRoot,
    /// Its file name or root folder path is empty.
    IncompletePath,
    /// A virtual copy whose master was skipped.
    MasterSkipped,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct ImportIndex {
    pub(crate) photos: BTreeMap<String, u64>,
    pub(crate) collections: BTreeMap<String, u64>,
}

/// Largest import index read or written (`Interop/lightroom-index.json`). It grows with the catalog, about 45 bytes
/// a photo plus its albums; 16 MiB was reached near 370,000 photos and a re-import then duplicated virtual copies and
/// albums (issue #1312). This bound is over twenty times what the largest catalog the reader accepts needs, and the file's own length
/// is checked before reading, so a hostile index still can't make the import allocate without bound.
pub(crate) const MAX_INDEX_BYTES: u64 = 1 << 30;

pub(crate) fn load_index(path: Option<&Path>) -> crate::Result<ImportIndex> {
    match path {
        Some(path) => {
            // (a FIFO or a device named for the index is not opened; nothing larger than the file is reserved, and a memory
            // shortage is an error, not an abort)
            let bytes = match lcc_readcap::read(path, MAX_INDEX_BYTES) {
                Ok(bytes) => bytes,
                Err(lcc_readcap::ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ImportIndex::default()),
                Err(lcc_readcap::ReadError::TooLarge(_)) => return Err(error("Lightroom import index exceeds 1 GiB")),
                Err(e) => return Err(error(e.to_string())),
            };
            serde_json::from_slice(&bytes).map_err(|e| error(format!("invalid Lightroom import index: {e}")))
        }
        None => Ok(ImportIndex::default()),
    }
}

pub(crate) struct AppliedImport {
    pub(crate) report: Value,
    pub(crate) index: ImportIndex,
}

pub(crate) fn identity(data: &CatalogImport, photo: &CatalogPhoto) -> String {
    if photo.uuid.is_empty() { format!("{}:{}", key(&data.source), photo.source_id) } else { photo.uuid.clone() }
}

fn validate(data: &CatalogImport) -> Result<(), String> {
    let photos: HashMap<_, _> = data.photos.iter().map(|p| (p.source_id, p)).collect();
    if photos.len() != data.photos.len() {
        return Err("duplicate source photo ids".into());
    }
    for photo in &data.photos {
        let master = number(&photo.image, "masterImage");
        if master != 0
            && (master == photo.source_id
                || !photos.contains_key(&master)
                || photos.get(&master).is_some_and(|p| number(&p.image, "masterImage") != 0))
        {
            return Err(format!("invalid virtual copy master for {}", photo.source_id));
        }
    }
    let collections: HashMap<_, _> = data.collections.iter().map(|r| (number(r, "id_local"), r)).collect();
    for id in collections.keys() {
        let mut seen = HashSet::new();
        let mut at = *id;
        while let Some(r) = collections.get(&at) {
            if seen.len() >= 64 || !seen.insert(at) {
                return Err("cyclic or overly deep collection hierarchy".into());
            }
            at = number(r, "parent");
            if at == 0 {
                break;
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_for_job(data: &CatalogImport) -> Result<(), String> {
    validate(data)
}

fn xmp(v: Option<Value>) -> Result<String, String> {
    match v {
        Some(Value::String(s)) => Ok(s),
        Some(Value::Array(a)) if !a.is_empty() => {
            let b: Vec<u8> = a.iter().filter_map(|n| n.as_u64().and_then(|n| u8::try_from(n).ok())).collect();
            let size = b.get(..4).and_then(|s| <[u8; 4]>::try_from(s).ok()).map(u32::from_be_bytes).ok_or("truncated XMP header")?;
            if size > 16 << 20 {
                return Err("XMP packet exceeds 16 MiB".into());
            }
            let compressed = b.get(4..).ok_or("truncated XMP")?;
            let decoded = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(compressed, 16 << 20).map_err(|_| "invalid compressed XMP")?;
            if decoded.len() != size as usize {
                return Err("XMP packet length mismatch".into());
            }
            String::from_utf8(decoded).map_err(|e| e.to_string())
        }
        _ => Ok(String::new()),
    }
}

/// The decoded length [`decode_compressed`] reads from `bytes`' header, when it has one of at most 16 MiB.
fn compressed_len(bytes: &[u8]) -> Option<usize> {
    let size = bytes.get(..4).and_then(|s| <[u8; 4]>::try_from(s).ok()).map(u32::from_be_bytes)?;
    usize::try_from(size).ok().filter(|size| *size <= 16 << 20)
}

/// Lightroom's compressed text (`Adobe_AdditionalMetadata.xmp`, and history-step and snapshot settings since Lightroom
/// Classic 13): the decoded length as 4 big-endian bytes, then a zlib stream, at most 16 MiB decoded. Errors name it
/// `what`.
/// The name Lightroom gives the attributes carrying a camera profile's table data in a photo's cached XMP
/// (`crs:Table_<digest>="…"`, up to about 120 MB each): nothing the import reads, and nearly all of such a packet.
const XMP_TABLE_ATTRIBUTE: &[u8] = b"crs:Table_";

/// A photo's cached XMP packet read a piece at a time (issue #1311): zlib-compressed after a 4-byte length (`blob`) or
/// plain text, with every `crs:Table_<digest>` attribute left out, held to `max` bytes. Constant memory beyond what
/// it keeps.
struct XmpPacketFilter {
    blob: bool,
    max: usize,
    /// The compressed stream's 4-byte length prefix, while it is read.
    prefix: usize,
    inflate: Option<Box<miniz_oxide::inflate::stream::InflateState>>,
    strip: TableStripper,
}

impl XmpPacketFilter {
    fn new(blob: bool, max: usize) -> Self {
        let inflate = blob.then(|| miniz_oxide::inflate::stream::InflateState::new_boxed(miniz_oxide::DataFormat::Zlib));
        XmpPacketFilter { blob, max, prefix: 0, inflate, strip: TableStripper::default() }
    }

    fn text(&mut self, text: &[u8]) -> Result<(), String> {
        self.strip.feed(text);
        if self.strip.out.len() > self.max {
            return Err(format!("the XMP packet exceeds {} MiB even without its camera-profile tables", self.max >> 20));
        }
        Ok(())
    }
}

impl crate::lightroom_sqlite::ValueFilter for XmpPacketFilter {
    fn feed(&mut self, mut piece: &[u8]) -> Result<(), String> {
        if !self.blob {
            return self.text(piece);
        }
        if self.prefix < 4 {
            let skip = (4 - self.prefix).min(piece.len());
            self.prefix += skip;
            piece = piece.get(skip..).unwrap_or_default();
        }
        let mut out = [0u8; 64 * 1024];
        while !piece.is_empty() {
            let Some(state) = self.inflate.as_mut() else { return Ok(()) };
            let r = miniz_oxide::inflate::stream::inflate(state, piece, &mut out, miniz_oxide::MZFlush::None);
            let written = out.get(..r.bytes_written).unwrap_or_default().to_vec();
            self.text(&written)?;
            piece = piece.get(r.bytes_consumed..).unwrap_or_default();
            match r.status {
                Ok(miniz_oxide::MZStatus::StreamEnd) => {
                    self.inflate = None;
                }
                Ok(_) if r.bytes_consumed == 0 && r.bytes_written == 0 => return Err("invalid compressed XMP".into()),
                Ok(_) => {}
                Err(_) => return Err("invalid compressed XMP".into()),
            }
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<crate::lightroom_sqlite::Value, String> {
        // what the inflater still holds
        if let Some(mut state) = self.inflate.take() {
            let mut out = [0u8; 64 * 1024];
            loop {
                let r = miniz_oxide::inflate::stream::inflate(&mut state, &[], &mut out, miniz_oxide::MZFlush::Finish);
                let written = out.get(..r.bytes_written).unwrap_or_default().to_vec();
                self.text(&written)?;
                match r.status {
                    Ok(miniz_oxide::MZStatus::StreamEnd) => break,
                    Ok(_) if r.bytes_written > 0 => {}
                    _ => return Err("truncated compressed XMP".into()),
                }
            }
        }
        let text = self.strip.finish();
        String::from_utf8(text).map(crate::lightroom_sqlite::Value::Text).map_err(|e| format!("XMP not UTF-8: {e}"))
    }
}

/// A packet already in memory read as [`XmpPacketFilter`] reads one in pieces.
fn strip_packet(bytes: &[u8], blob: bool, max: usize) -> Result<String, String> {
    use crate::lightroom_sqlite::ValueFilter;
    let mut f = Box::new(XmpPacketFilter::new(blob, max));
    for piece in bytes.chunks(1 << 20) {
        f.feed(piece)?;
    }
    match f.finish()? {
        crate::lightroom_sqlite::Value::Text(t) => Ok(t),
        _ => Err("XMP is not text".into()),
    }
}

/// Copies XML text, leaving out each `crs:Table_<digest>="…"` attribute (name, `=` and quoted value), fed in pieces
/// that may split anywhere.
#[derive(Default)]
struct TableStripper {
    out: Vec<u8>,
    /// How much of [`XMP_TABLE_ATTRIBUTE`] the latest bytes matched (held back until it is known).
    matched: usize,
    state: StripState,
}

#[derive(Default, Clone, Copy, PartialEq)]
enum StripState {
    #[default]
    Text,
    /// In a table attribute's name, until `=`.
    Name,
    /// After its `=`, before the quote.
    Equals,
    /// In its value, until this quote.
    Value(u8),
}

impl TableStripper {
    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            match self.state {
                StripState::Text => {
                    if XMP_TABLE_ATTRIBUTE.get(self.matched) == Some(&b) {
                        self.matched += 1;
                        if self.matched == XMP_TABLE_ATTRIBUTE.len() {
                            self.matched = 0;
                            self.state = StripState::Name;
                        }
                        continue;
                    }
                    // a partial match that failed is text after all
                    self.out.extend_from_slice(XMP_TABLE_ATTRIBUTE.get(..self.matched).unwrap_or_default());
                    self.matched = 0;
                    if XMP_TABLE_ATTRIBUTE.first() == Some(&b) {
                        self.matched = 1;
                    } else {
                        self.out.push(b);
                    }
                }
                StripState::Name => {
                    if b == b'=' {
                        self.state = StripState::Equals;
                    }
                }
                StripState::Equals => {
                    if b == b'"' || b == b'\'' {
                        self.state = StripState::Value(b);
                    }
                }
                StripState::Value(q) => {
                    if b == q {
                        self.state = StripState::Text;
                    }
                }
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.state == StripState::Text {
            self.out.extend_from_slice(XMP_TABLE_ATTRIBUTE.get(..self.matched).unwrap_or_default());
        }
        self.out
    }
}

fn decode_compressed(bytes: &[u8], what: &str) -> Result<String, String> {
    if bytes.len() < 4 {
        return Err(format!("truncated {what} header"));
    }
    let size = compressed_len(bytes).ok_or_else(|| format!("{what} longer than 16 MiB"))?;
    // inflated no further than its declared length: a stream that goes on is invalid, at no more cost than a valid one
    let decoded = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(bytes.get(4..).ok_or_else(|| format!("truncated {what}"))?, size)
        .map_err(|_| format!("invalid compressed {what}"))?;
    if decoded.len() != size {
        return Err(format!("{what} length mismatch"));
    }
    String::from_utf8(decoded).map_err(|e| format!("{what} not UTF-8: {e}"))
}

#[cfg(test)]
fn be_word(bytes: &[u8], at: usize) -> Result<u32, String> {
    let word = bytes.get(at..at + 4).and_then(|s| <[u8; 4]>::try_from(s).ok()).ok_or("truncated WAL")?;
    Ok(u32::from_be_bytes(word))
}

// SQLite file format §4: validate the live checksum chain in constant space, then overlay
// only its last committed prefix. The forensic timeline materializes EVERY historical
// database snapshot; it must never be used to validate a large, actively used catalog.
#[cfg(test)]
fn committed_wal_len(main: &[u8], wal: &[u8]) -> Result<usize, String> {
    if wal.is_empty() {
        return Ok(0);
    }
    let header = wal.get(..32).ok_or("truncated WAL header")?;
    let magic = be_word(header, 0)?;
    if !matches!(magic, 0x377f0682 | 0x377f0683) || be_word(header, 4)? != 3_007_000 {
        return Err("invalid WAL header".into());
    }
    let size = main.get(16..18).and_then(|s| <[u8; 2]>::try_from(s).ok()).map(u16::from_be_bytes).ok_or("truncated SQLite header")?;
    let size = if size == 1 { 65536 } else { u32::from(size) };
    if !(512..=65536).contains(&size) || !size.is_power_of_two() || be_word(header, 8)? != size {
        return Err("WAL page size mismatch".into());
    }
    let big = magic == 0x377f0683;
    let mut sum = wal_checksum(&header[..24], big, (0, 0));
    if sum != (be_word(header, 24)?, be_word(header, 28)?) {
        return Err("invalid WAL header checksum".into());
    }
    let salt = (be_word(header, 16)?, be_word(header, 20)?);
    let mut committed = 0;
    let stride = size as usize + 24;
    for (i, frame) in wal[32..].chunks_exact(stride).enumerate() {
        if be_word(frame, 0)? == 0 || salt != (be_word(frame, 8)?, be_word(frame, 12)?) {
            break;
        }
        sum = wal_checksum(&frame[..8], big, sum);
        sum = wal_checksum(&frame[24..], big, sum);
        if sum != (be_word(frame, 16)?, be_word(frame, 20)?) {
            break;
        }
        if be_word(frame, 4)? != 0 {
            committed = 32 + (i + 1) * stride;
        }
    }
    Ok(committed)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct FileStamp {
    len: u64,
    modified: SystemTime,
    is_file: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct FileSnapshot {
    stamp: FileStamp,
    prefix: Vec<u8>,
}

struct GuardedFile {
    path: PathBuf,
    handle: File,
    initial: FileSnapshot,
    path_stamp: FileStamp,
    prefix_limit: usize,
}

impl GuardedFile {
    fn capture(path: &Path, source: &File, prefix_limit: usize) -> Result<Self, String> {
        let path_stamp = file_stamp(&std::fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?)?;
        let initial = file_snapshot(source, prefix_limit)?;
        if path_stamp != initial.stamp {
            return Err("catalog changed during reading; close Lightroom and retry".into());
        }
        let handle = source.try_clone().map_err(|error| format!("{}: clone read-only source: {error}", path.display()))?;
        Ok(Self { path: path.to_path_buf(), handle, initial, path_stamp, prefix_limit })
    }

    fn verify(&self) -> Result<(), String> {
        let current = file_snapshot(&self.handle, self.prefix_limit)?;
        let path_stamp = file_stamp(&std::fs::metadata(&self.path).map_err(|error| format!("{}: {error}", self.path.display()))?)?;
        if current != self.initial || path_stamp != self.path_stamp || path_stamp != current.stamp {
            return Err("catalog changed during reading; close Lightroom and retry".into());
        }
        Ok(())
    }
}

pub(crate) struct SourceGuard {
    main: GuardedFile,
    wal_path: PathBuf,
    wal: Option<GuardedFile>,
}

impl SourceGuard {
    fn capture(main_path: &Path, main: &File, wal_path: &Path, wal: Option<&File>) -> Result<Self, String> {
        let main = GuardedFile::capture(main_path, main, 100)?;
        let wal_path_stamp = optional_path_stamp(wal_path)?;
        let wal = match (wal, wal_path_stamp) {
            (Some(file), Some(_)) => Some(GuardedFile::capture(wal_path, file, 32)?),
            (None, None) => None,
            _ => return Err("catalog changed during reading; close Lightroom and retry".into()),
        };
        Ok(Self { main, wal_path: wal_path.to_path_buf(), wal })
    }

    fn main_len(&self) -> u64 {
        self.main.initial.stamp.len
    }

    fn wal_len(&self) -> Option<u64> {
        self.wal.as_ref().map(|file| file.initial.stamp.len)
    }

    pub(crate) fn verify(&self) -> Result<(), String> {
        self.main.verify()?;
        match (&self.wal, optional_path_stamp(&self.wal_path)?) {
            (Some(file), Some(_)) => file.verify(),
            (None, None) => Ok(()),
            _ => Err("catalog changed during reading; close Lightroom and retry".into()),
        }
    }
}

fn file_stamp(metadata: &Metadata) -> Result<FileStamp, String> {
    Ok(FileStamp {
        len: metadata.len(),
        modified: metadata.modified().map_err(|error| format!("read source modification time: {error}"))?,
        is_file: metadata.is_file(),
    })
}

fn optional_path_stamp(path: &Path) -> Result<Option<FileStamp>, String> {
    match std::fs::metadata(path) {
        Ok(metadata) => file_stamp(&metadata).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

fn file_snapshot(file: &File, prefix_limit: usize) -> Result<FileSnapshot, String> {
    let metadata = file.metadata().map_err(|error| format!("source metadata: {error}"))?;
    let stamp = file_stamp(&metadata)?;
    if !stamp.is_file {
        return Err("catalog source is not a regular file".into());
    }
    let prefix_len = usize::try_from(stamp.len.min(prefix_limit as u64)).map_err(|_| "source header length does not fit host")?;
    let mut prefix = vec![0; prefix_len];
    let mut reader = file.try_clone().map_err(|error| format!("clone read-only source: {error}"))?;
    reader.seek(SeekFrom::Start(0)).map_err(|error| format!("seek source header: {error}"))?;
    reader.read_exact(&mut prefix).map_err(|error| format!("read source header: {error}"))?;
    Ok(FileSnapshot { stamp, prefix })
}

/// Where a root folder is when its `absolutePath` isn't a folder here (the catalog came from
/// another computer): `relativePathFromCatalog`, which Lightroom records for roots on the
/// catalog's volume, resolved against the catalog's folder, if that is a folder. Both paths are
/// looked at only when [`crate::doc_path::resolve`] follows them.
fn relocated_root(absolute: &str, relative: &str, catalog: &Path) -> Option<PathBuf> {
    if relative.is_empty() || !Path::new(relative).is_relative() || crate::doc_path::resolve(absolute, Some(catalog)).is_ok_and(|p| p.is_dir()) {
        return None;
    }
    crate::doc_path::resolve(relative, Some(catalog)).ok().filter(|dir| dir.is_dir())
}

/// Whether a folder path or file name from the catalog is absolute: `Path::join` would put it in
/// place of the root folder.
fn is_absolute_part(part: &str) -> bool {
    let bytes = part.as_bytes();
    part.starts_with(['/', '\\'])
        || (bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':'))
        || Path::new(part).is_absolute()
}

/// The path of an original under `root` and whether it may be looked at, resolved with the
/// catalog at `catalog` as the document.
fn original_path(root: &str, folder: &str, name: &str, catalog: &Path) -> (String, Original) {
    let stored = Path::new(root).join(folder).join(name).to_string_lossy().to_string();
    if is_absolute_part(folder) || is_absolute_part(name) {
        return (stored, Original::Refused("its folder or file name is an absolute path".into()));
    }
    match crate::doc_path::resolve(&stored, Some(catalog)) {
        Ok(found) => (found.to_string_lossy().to_string(), Original::Local),
        Err(crate::doc_path::NotFollowed::NotHere) => (stored, Original::NotHere),
        Err(crate::doc_path::NotFollowed::Refused(why)) => (stored, Original::Refused(why.to_string())),
    }
}

/// Inspect `.lrcat` plus committed WAL pages without modifying either source file.
pub fn read(path: &Path) -> Result<CatalogImport, String> {
    let cancel = AtomicBool::new(false);
    let total = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    read_with_progress(path, &cancel, &total, &done)
}

/// Read a Lightroom Classic catalog for import, counting the tables read in `total` / `done` and
/// stopping when `cancel` is set. Images whose catalog records are incomplete are left out and
/// listed in [`CatalogImport::skipped`] instead of failing the read.
pub fn read_with_progress(path: &Path, cancel: &AtomicBool, total: &AtomicUsize, done: &AtomicUsize) -> Result<CatalogImport, String> {
    // A Capture One catalog takes the same road from here on (the same model, job and report).
    if crate::capture_one_catalog::is_capture_one(path) {
        return crate::capture_one_catalog::read_with_progress(path, cancel, total, done);
    }
    // 14 catalog tables plus one validation stage; ImportJob adds one unit per original path.
    total.store(15, Ordering::Relaxed);
    done.store(0, Ordering::Relaxed);
    // the whole read, its tables as steps inside it (issue #1363)
    lcc_diag::traced(
        lcc_diag::Level::Normal,
        lcc_diag::Subsystem::Reader,
        "read_catalog",
        &[],
        |_| if cancel.load(Ordering::Relaxed) { lcc_diag::Outcome::Cancelled } else { lcc_diag::Outcome::Failed },
        |span| {
            let (reader, source_guard) = open_catalog(path, cancel)?;
            let read = read_lightroom(path, reader, source_guard, cancel, done)?;
            span.note("photos", lcc_diag::Val::U64(read.photos.len() as u64));
            Ok(read)
        },
    )
}

/// Open a catalog's SQLite file (and its committed `-wal` pages) read-only, with a guard that tells
/// whether either file changed while it was read.
pub(crate) fn open_catalog(path: &Path, cancel: &AtomicBool) -> Result<(Reader, SourceGuard), String> {
    ensure_read_active(cancel)?;
    let wal_path = PathBuf::from(format!("{}-wal", path.display()));
    // (a FIFO or a device named for the catalog is not opened, which would block; a link to a catalog is followed)
    let open = |p: &Path| lcc_readcap::open_read(p, lcc_readcap::Follow::Links).map(|(file, _)| file);
    let main_file = open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let wal_file = match open(&wal_path) {
        Ok(file) => Some(file),
        Err(lcc_readcap::ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", wal_path.display())),
    };
    let source_guard = SourceGuard::capture(path, &main_file, &wal_path, wal_file.as_ref())?;
    let main_len = source_guard.main_len();
    let wal_file = match (wal_file, source_guard.wal_len()) {
        (Some(file), Some(len)) => Some((file, len)),
        (None, None) => None,
        _ => return Err("catalog changed during reading; close Lightroom and retry".into()),
    };
    ensure_read_active(cancel)?;
    let db = Database::open_file_with_wal(main_file, main_len, wal_file, cancel).map_err(|e| format!("invalid SQLite catalog: {e:?}"))?;
    source_guard.verify()?;
    #[cfg(test)]
    {
        let mut hooks = AFTER_DATABASE_INIT_HOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = hooks.iter().position(|(target, _)| target == path) {
            let (_, hook) = hooks.remove(index);
            hook(path);
        }
    }
    let source_bytes = main_len.saturating_add(source_guard.wal_len().unwrap_or(0));
    Ok((Reader::new(db, source_bytes), source_guard))
}

/// What the import reads of an `AgLibraryFile` row: its folder (read strictly, as [`id_of`]) and file name. A catalog
/// holds one per original, millions in a working archive, and the whole row took about 2.5 KB of memory where these
/// take tens of bytes (issue #1361).
struct FileRecord {
    folder: Option<i64>,
    name: String,
}

/// `AgLibraryFile`, streamed into file id -> [`FileRecord`], each charged to the read's memory budget.
fn file_records(reader: &Reader, cancel: &AtomicBool) -> Result<HashMap<i64, FileRecord>, String> {
    ensure_read_active(cancel)?;
    let mut out = HashMap::new();
    reader.each_row("AgLibraryFile", true, false, cancel, |r, _| {
        let record = FileRecord { folder: id_of(&r, "folder"), name: text(&r, "idx_filename").to_string() };
        reader.memory.charge(record.name.len().saturating_add(64))?;
        out.try_reserve(1).map_err(|_| "AgLibraryFile: unable to reserve file records".to_string())?;
        out.insert(number(&r, "id_local"), record);
        Ok(())
    })?;
    Ok(out)
}

pub(crate) fn read_lightroom(
    path: &Path,
    reader: Reader,
    source_guard: SourceGuard,
    cancel: &AtomicBool,
    done: &AtomicUsize,
) -> Result<CatalogImport, String> {
    let mut warnings = Vec::new();
    reader.report_schema(&mut warnings, cancel)?;
    let table = |name: &str, required: bool| -> Result<Vec<Row>, String> {
        ensure_read_active(cancel)?;
        let rows = reader.table(name, required, cancel)?;
        done.fetch_add(1, Ordering::Relaxed);
        Ok(rows)
    };
    let optional_table = |name: &str, warnings: &mut Vec<String>| -> Result<Vec<Row>, String> {
        ensure_read_active(cancel)?;
        let rows = reader.optional_table(name, warnings, cancel)?;
        done.fetch_add(1, Ordering::Relaxed);
        Ok(rows)
    };
    let roots: HashMap<_, _> = table("AgLibraryRootFolder", true)?.into_iter().map(|r| (number(&r, "id_local"), r)).collect();
    let folders: HashMap<_, _> = table("AgLibraryFolder", true)?.into_iter().map(|r| (number(&r, "id_local"), r)).collect();
    let files = file_records(&reader, cancel)?;
    done.fetch_add(1, Ordering::Relaxed);
    ensure_read_active(cancel)?;
    let mut develops = reader.develop_settings(cancel, &mut warnings)?;
    done.fetch_add(1, Ordering::Relaxed);
    ensure_read_active(cancel)?;
    let (mut metadata, metadata_warnings) = match reader.xmp_table(cancel) {
        Ok(result) => result,
        Err(error) => {
            ensure_read_active(cancel)?;
            if reader.db.has_observed_source_failure() || reader.out_of_memory() {
                return Err(error);
            }
            warnings.push(format!("skipping optional Lightroom table Adobe_AdditionalMetadata: {error}"));
            (HashMap::new(), Vec::new())
        }
    };
    warnings.extend(metadata_warnings);
    done.fetch_add(1, Ordering::Relaxed);
    // the caption each image has in Lightroom's own IPTC table (the cached XMP may not restate it)
    // (a row whose image is not a photo id goes to no photo, as in the other side tables: issue #4090)
    // and its copyright notice (issue #1591, entry 6)
    let mut unkeyed_captions = 0usize;
    let mut captions: HashMap<i64, String> = HashMap::new();
    let mut rights: HashMap<i64, CatalogRights> = HashMap::new();
    for r in optional_table("AgLibraryIPTC", &mut warnings)? {
        let (caption, copyright) = (text(&r, "caption"), text(&r, "copyright"));
        if caption.trim().is_empty() && copyright.trim().is_empty() {
            continue;
        }
        let Some(image) = image_of(&r) else {
            unkeyed_captions += 1;
            continue;
        };
        if !caption.trim().is_empty() {
            captions.insert(image, caption.to_string());
        }
        if !copyright.trim().is_empty() {
            rights.entry(image).or_default().copyright = copyright.trim().to_string();
        }
    }
    warn_unkeyed("AgLibraryIPTC", unkeyed_captions, "skipped", &mut warnings);
    for (image, creator) in reader.creators(&mut warnings, cancel)? {
        rights.entry(image).or_default().creator = creator;
    }
    reader.report_unread_tables(&mut warnings, cancel)?;
    let keyword_rows: HashMap<_, _> = optional_table("AgLibraryKeyword", &mut warnings)?.into_iter().map(|r| (number(&r, "id_local"), r)).collect();
    let mut keywords: HashMap<i64, Vec<String>> = HashMap::new();
    // each keyword's path is resolved once, however many photos carry it
    let mut paths: HashMap<i64, Option<String>> = HashMap::new();
    // Keyword assignments are streamed into (image, tag) pairs, 16 bytes each, never kept as rows: a working
    // archive holds millions of them, past any whole-table cap (issue #1312).
    let mut keyword_images: Vec<(i64, i64)> = Vec::new();
    let mut unkeyed_keywords = 0usize;
    ensure_read_active(cancel)?;
    let streamed = reader.each_row("AgLibraryKeywordImage", false, false, cancel, |r, _| {
        match image_of(&r) {
            Some(image) => {
                keyword_images.try_reserve(1).map_err(|_| "AgLibraryKeywordImage: unable to reserve keyword assignments".to_string())?;
                reader.memory.charge(std::mem::size_of::<(i64, i64)>())?;
                keyword_images.push((image, number(&r, "tag")));
            }
            None => unkeyed_keywords += 1,
        }
        Ok(())
    });
    done.fetch_add(1, Ordering::Relaxed);
    if let Err(error) = streamed {
        keyword_images.clear();
        unkeyed_keywords = 0;
        reader.skip_optional("AgLibraryKeywordImage", error, &mut warnings, cancel)?;
    }
    warn_unkeyed("AgLibraryKeywordImage", unkeyed_keywords, "skipped", &mut warnings);
    for (image, tag) in keyword_images {
        ensure_read_active(cancel)?;
        let path = match paths.get(&tag) {
            Some(p) => p.clone(),
            None => {
                let p = keyword_path(tag, &keyword_rows, &mut warnings);
                paths.insert(tag, p.clone());
                p
            }
        };
        if let Some(p) = path {
            let on_photo = keywords.entry(image).or_default();
            // (" Paris" and "Paris" are one keyword, as everywhere else in the app)
            if !on_photo.iter().any(|k| lcc_catalog::keywords::same(k, &p)) {
                reader.charge("keyword assignments", p.len().saturating_add(24))?;
                on_photo.push(p);
            }
        }
    }
    let mut root_paths = HashMap::new();
    let mut refused_roots = HashSet::new();
    let mut root_ids: Vec<_> = roots.keys().copied().collect();
    root_ids.sort_unstable();
    for (id, root) in root_ids.iter().filter_map(|id| Some((*id, roots.get(id)?))) {
        ensure_read_active(cancel)?;
        let absolute = text(root, "absolutePath");
        let resolved = match relocated_root(absolute, text(root, "relativePathFromCatalog"), path) {
            Some(found) => {
                let found = found.to_string_lossy().to_string();
                warnings.push(format!("root folder {}: {absolute} not found; using {found} (relative to the catalog)", text(root, "name")));
                found
            }
            None => absolute.to_string(),
        };
        if let Err(crate::doc_path::NotFollowed::Refused(why)) = crate::doc_path::resolve(&resolved, Some(path)) {
            warnings
                .push(format!("root folder {}: {resolved} is not opened: {why}; its photos are listed as missing and not added", text(root, "name")));
            refused_roots.insert(id);
        }
        root_paths.insert(id, resolved);
    }
    ensure_read_active(cancel)?;
    let mut history = reader.grouped("Adobe_libraryImageDevelopHistoryStep", &mut warnings, cancel)?;
    done.fetch_add(1, Ordering::Relaxed);
    ensure_read_active(cancel)?;
    let mut snapshots = reader.grouped("Adobe_libraryImageDevelopSnapshot", &mut warnings, cancel)?;
    done.fetch_add(1, Ordering::Relaxed);
    let as_shot_whites = custom_as_shot(&reader, &develops, cancel, &mut warnings);
    let own_lens_cameras = reader.own_lens_cameras(&mut warnings, cancel)?;
    ensure_read_active(cancel)?;
    let collections = optional_table("AgLibraryCollection", &mut warnings)?;
    // members stay as read (the archive keeps them); the ones that name no photo join no album
    let members = optional_table("AgLibraryCollectionImage", &mut warnings)?;
    let unkeyed = members.iter().filter(|m| image_of(m).is_none()).count();
    warn_unkeyed("AgLibraryCollectionImage", unkeyed, "added to no album", &mut warnings);
    let mut out = CatalogImport {
        source: path.to_string_lossy().into(),
        photos: Vec::new(),
        collections,
        members,
        collection_content: optional_table("AgLibraryCollectionContent", &mut warnings)?,
        stacks: optional_table("AgLibraryFolderStackImage", &mut warnings)?,
        warnings,
        skipped: Vec::new(),
    };
    // An image row whose file, folder or root record is gone (Lightroom leaves such rows behind, and its integrity
    // check passes them) can't be located: it is left out with a warning, and the rest of the catalog imports
    // (issue #1588). The first few are named, then only counted.
    let mut left_out = 0usize;
    let mut leave_out = |warnings: &mut Vec<String>, why: String| {
        left_out += 1;
        if left_out <= LEFT_OUT_NAMED {
            warnings.push(format!("{why}; left out"));
        }
    };
    // images whose file, folder or root record is gone, or whose path is empty (Lightroom leaves
    // these behind and ignores them); they and their virtual copies are skipped and reported
    // instead of failing the import
    let mut orphans = HashSet::new();
    for image in table("Adobe_images", true)? {
        ensure_read_active(cancel)?;
        let id = number(&image, "id_local");
        // read strictly: a NULL, text or fractional reference names no record, not record 0 (or 1 for 1.5), whose
        // path would merge this image into another photo
        let record = id_of(&image, "rootFile").and_then(|f| files.get(&f)).ok_or(SkipReason::MissingFile).and_then(|file| {
            let folder = file.folder.and_then(|f| folders.get(&f)).ok_or(SkipReason::MissingFolder)?;
            let root = id_of(folder, "rootFolder").and_then(|r| roots.get(&r)).ok_or(SkipReason::MissingRoot)?;
            Ok((file, folder, root))
        });
        let (file, folder, root) = match record {
            Ok(found) => found,
            Err(reason) => {
                let what = match reason {
                    SkipReason::MissingFile => "file",
                    SkipReason::MissingFolder => "folder",
                    _ => "root",
                };
                leave_out(&mut out.warnings, format!("image {id}: missing {what} record"));
                out.skipped.push(SkippedImage { image: id, reason });
                orphans.insert(id);
                continue;
            }
        };
        let root_id = number(root, "id_local");
        let root_path = root_paths.get(&root_id).map_or("", String::as_str);
        let folder_path = text(folder, "pathFromRoot");
        let name = file.name.as_str();
        if root_path.is_empty() || name.is_empty() {
            leave_out(&mut out.warnings, format!("image {id}: incomplete original path"));
            out.skipped.push(SkippedImage { image: id, reason: SkipReason::IncompletePath });
            orphans.insert(id);
            continue;
        }
        let (photo_path, original) = original_path(root_path, folder_path, name, path);
        if let Original::Refused(why) = &original
            && !refused_roots.contains(&root_id)
        {
            out.warnings.push(format!("image {id}: {photo_path} is not opened: {why}; listed as missing and not added"));
        }
        // taken, not copied: the photo keeps the packet, and the map no longer needs it
        let packet = match xmp(metadata.remove(&id)) {
            Ok(s) => s,
            Err(e) => {
                out.warnings.push(format!("image {id}: {e}"));
                String::new()
            }
        };
        let mut image = image;
        if let Some(model) = own_lens_cameras.get(&id) {
            image.insert(EXIF_CAMERA_MODEL.into(), Value::String(model.clone()));
        }
        out.photos.push(CatalogPhoto {
            source_id: id,
            uuid: text(&image, "id_global").into(),
            path: photo_path,
            image,
            settings: develops.remove(&id).unwrap_or_default(),
            xmp: packet,
            keywords: keywords.remove(&id).unwrap_or_default(),
            history: history.remove(&id).unwrap_or_default(),
            snapshots: snapshots.remove(&id).unwrap_or_default(),
            caption: captions.remove(&id).unwrap_or_default(),
            rights: rights.remove(&id).unwrap_or_default(),
            original,
            as_shot_white: as_shot_whites.get(&id).copied(),
            capture_one: None,
        });
    }
    if left_out > LEFT_OUT_NAMED {
        out.warnings.push(format!("{left_out} images left out in all: their original's file, folder or root record is missing or incomplete"));
    }
    drop_copies_of(&mut out, &orphans);
    refuse_non_media(&mut out);
    ensure_read_active(cancel)?;
    source_guard.verify()?;
    // collected after the last table read, so every table's left-out records reach the warnings
    out.warnings.extend(reader.take_notes());
    Ok(out)
}

/// A video the catalog lists with the format `VIDEO` and a video extension
/// ([`crate::import::VIDEO_EXTENSIONS`], the one list; a clip of another kind, say AVI, is refused by
/// [`refuse_non_media`] before this is asked). It becomes a video record by reference, so the import never
/// runs an image probe on it (adapted from upstream #4741).
pub(crate) fn is_catalog_video(p: &CatalogPhoto) -> bool {
    text(&p.image, "fileFormat").eq_ignore_ascii_case("VIDEO") && crate::import::is_video_name(&p.path)
}

/// How many of the images left out of an import (no file, folder or root record) the warnings name one by one.
const LEFT_OUT_NAMED: usize = 20;
/// Drop the virtual copies whose master was skipped, adding them to the skipped images: a copy has
/// no original of its own.
fn drop_copies_of(data: &mut CatalogImport, masters: &HashSet<i64>) {
    if masters.is_empty() {
        return;
    }
    let mut skipped = Vec::new();
    data.photos.retain(|p| {
        let master = number(&p.image, "masterImage");
        // 0 marks a master, never a copy
        if master == 0 || !masters.contains(&master) {
            return true;
        }
        skipped.push(SkippedImage { image: p.source_id, reason: SkipReason::MasterSkipped });
        false
    });
    data.skipped.extend(skipped);
}

/// Drop the catalog's images whose original is not a file type the app reads, saying so in the
/// import's warnings.
///
/// The catalog decides these paths, and a record it leaves behind is one click from the system
/// opener (Photo ▸ Edit In ▸ Open Original in Other Editor). A record for `payload.exe`,
/// `start.lnk` or `Evil.app` would make a `.lrcat` someone was sent a way to have a program run
/// (issue #2135), so such an image never becomes a photo: not imported, not relinkable, not
/// openable. A virtual copy of a refused original goes with it — it has no original of its own.
///
/// Called where the catalog is read and again where its photos become records, so neither route
/// can keep one; the second pass finds nothing left to say.
pub(crate) fn refuse_non_media(data: &mut CatalogImport) {
    // masters first: a virtual copy may come before its master in the table
    let refused: HashSet<i64> = data
        .photos
        .iter()
        .filter(|p| number(&p.image, "masterImage") == 0 && !crate::open_path::is_media(Path::new(&p.path)))
        .map(|p| p.source_id)
        .collect();
    if refused.is_empty() {
        return;
    }
    let mut warnings = Vec::new();
    data.photos.retain(|p| {
        let master = number(&p.image, "masterImage");
        // `masterImage` is 0 for a master, so a refused id of 0 (a malformed catalog) must not
        // take every master of the catalog with it
        if master != 0 {
            if !refused.contains(&master) {
                return true;
            }
            warnings.push(format!("image {}: not imported; its original was not imported", p.source_id));
            return false;
        }
        if !refused.contains(&p.source_id) {
            return true;
        }
        warnings.push(format!("image {}: not imported; {} isn't one of the file types the app reads", p.source_id, p.path));
        false
    });
    data.warnings.extend(warnings);
}

pub(crate) fn ensure_read_active(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) { Err("Lightroom import cancelled".into()) } else { Ok(()) }
}

/// Lightroom's history steps (each a full settings table) → History entries, oldest first, each
/// mapped onto `base` like the photo's current settings. A step that can't be read is skipped and
/// counted. When the newest step doesn't match `current` (Lightroom records the state after the
/// last step separately), a final "Lightroom catalog" entry holds it, so History ends where the
/// photo is. A step whose settings the develop engine rejects is skipped and counted the same way.
/// Past [`lcc_catalog::HISTORY_LIMIT`] the oldest entries are left out; the third value counts them,
/// so the caller can say so (the report's `historySteps` counts only what was kept).
fn history_steps(
    rows: &[Row],
    base: &Arc<lcc_develop::DevelopSettings>,
    current: &Arc<lcc_develop::DevelopSettings>,
    map: impl Fn(&str) -> Result<(Value, Vec<String>), String>,
) -> (Vec<lcc_catalog::HistoryStep>, usize, usize) {
    let rows: Vec<&Row> = rows.iter().filter(|r| !r.contains_key(OVER_DECODE_BUDGET)).collect();
    let mut ordered: Vec<&Row> = rows.iter().copied().filter(|r| !text(r, "text").is_empty()).collect();
    let skipped_empty = rows.len() - ordered.len();
    let when = |r: &Row| r.get("dateCreated").and_then(Value::as_f64).filter(|n| n.is_finite()).unwrap_or(0.0);
    ordered.sort_by(|a, b| when(a).total_cmp(&when(b)).then(number(a, "id_local").cmp(&number(b, "id_local"))));
    let mut skipped = skipped_empty;
    let mut steps: Vec<lcc_catalog::HistoryStep> = Vec::new();
    for row in ordered {
        let Ok((partial, _)) = map(text(row, "text")) else {
            skipped += 1;
            continue;
        };
        let label = match text(row, "name").trim() {
            "" => "Lightroom step".to_string(),
            n => n.chars().take(120).collect(),
        };
        let Ok(mut settings) = lcc_develop::try_apply_partial(base, &partial, 1.0) else {
            skipped += 1;
            continue;
        };
        crate::crs::keep_chosen_dcp(base, &mut settings);
        steps.push(lcc_catalog::HistoryStep { label, settings: Arc::new(settings), batch: None });
    }
    if !steps.is_empty() && steps.last().is_some_and(|l| l.settings != *current) {
        steps.push(lcc_catalog::HistoryStep { label: "Lightroom catalog".into(), settings: current.clone(), batch: None });
    }
    let left_out = steps.len().saturating_sub(lcc_catalog::HISTORY_LIMIT);
    steps.drain(..left_out);
    (steps, skipped, left_out)
}

/// Lightroom's snapshots (named full settings tables) → Versions, in Lightroom's order (by
/// `id_local`), each mapped onto `base` like the photo's current settings. A snapshot that can't
/// be read, or whose settings the develop engine rejects, is skipped and counted; an unnamed one is
/// called "Lightroom snapshot".
fn snapshot_versions(
    rows: &[Row],
    base: &Arc<lcc_develop::DevelopSettings>,
    now: &str,
    map: impl Fn(&str) -> Result<(Value, Vec<String>), String>,
) -> (Vec<lcc_catalog::Version>, usize) {
    let mut ordered: Vec<&Row> = rows.iter().filter(|r| !r.contains_key(OVER_DECODE_BUDGET)).collect();
    ordered.sort_by_key(|r| number(r, "id_local"));
    let mut skipped = 0;
    let mut versions = Vec::new();
    for row in ordered {
        let settings = text(row, "text");
        let Some(Ok((partial, _))) = (!settings.is_empty()).then(|| map(settings)) else {
            skipped += 1;
            continue;
        };
        let name = match text(row, "name").trim() {
            "" => "Lightroom snapshot".to_string(),
            n => n.chars().take(120).collect(),
        };
        let Ok(mut settings) = lcc_develop::try_apply_partial(base, &partial, 1.0) else {
            skipped += 1;
            continue;
        };
        crate::crs::keep_chosen_dcp(base, &mut settings);
        versions.push(lcc_catalog::Version { name, created: now.to_string(), settings: Arc::new(settings), auto: false });
    }
    (versions, skipped)
}

/// A photo's mapped Lightroom settings (`mapped`, with the keys that didn't map) applied onto `base`. A partial the
/// develop engine rejects is an error like one that couldn't be mapped, so the photo is neither changed nor marked
/// edited, and the caller warns.
fn apply_mapped(
    base: &Arc<lcc_develop::DevelopSettings>,
    mapped: Result<(Value, Vec<String>), String>,
) -> Result<(lcc_develop::DevelopSettings, Vec<String>), String> {
    let (partial, unknown) = mapped?;
    let mut develop = lcc_develop::try_apply_partial(base, &partial, 1.0)
        .map_err(|e| format!("the develop engine rejected them ({e}); imported without its edits"))?;
    crate::crs::keep_chosen_dcp(base, &mut develop);
    Ok((develop, unknown))
}

fn mapped_settings(
    text: &str,
    target: crate::crs::Target,
    aspect: f64,
    orientation: Orientation,
    stored_aspect: f64,
) -> Result<(Value, Vec<String>), String> {
    mapped_settings_from(text, None, target, aspect, orientation, stored_aspect)
}

/// [`mapped_settings`] with `as_shot`, the white a Custom Kelvin is measured from, when the catalog's history gave one.
fn mapped_settings_from(
    text: &str,
    as_shot: Option<(f64, f64)>,
    target: crate::crs::Target,
    aspect: f64,
    orientation: Orientation,
    stored_aspect: f64,
) -> Result<(Value, Vec<String>), String> {
    let mut root = crate::preset_import::parse_lua(text)?;
    let deferred = strip_lua_sentinels(&mut root);
    // A catalog's develop settings carry no `HasCrop`: `crs::to_partial` takes any crop field as a crop.
    let (mut props, values) = crate::preset_import::lua_settings_props(&root)?;
    if let Some((temperature, tint)) = as_shot {
        props.entry("crs:AsShotTemperature".into()).or_insert_with(|| vec![temperature.to_string()]);
        props.entry("crs:AsShotTint".into()).or_insert_with(|| vec![tint.to_string()]);
    }
    // Lightroom's spots and mask shapes are on the stored image, before the photo's orientation: on a turned photo
    // they are read in that frame (spot sizes and radials fitted to it), then turned into the app's
    let turned = orientation != Orientation::Normal && stored_aspect.is_finite() && stored_aspect > 0.0;
    let frame = if turned { stored_aspect } else { aspect };
    let (mut partial, mut unknown) = crate::crs::to_partial_report(&props, Some(&values), target, frame);
    if turned {
        crate::crs_masks::orient_geometry(&mut partial, orientation, stored_aspect);
    }
    catalog_crop(&mut partial, orientation, stored_aspect);
    if deferred > 0 {
        unknown.push("Deferred Lightroom adjustments (-999999)".into());
    }
    Ok((partial, unknown))
}

/// The `(Temperature, Tint)` of a history step whose white balance is As Shot. Lightroom writes them there as it read
/// them from the file, and keeps them nowhere else once the photo has a Custom white balance. `None` for any other
/// step, and for a photo's first steps, which say As Shot without the values.
fn step_as_shot_white(text: &str) -> Option<(f64, f64)> {
    let props = settings_with_white_balance(text, "As Shot")?;
    let number = |k: &str| props.get(k)?.first()?.parse::<f64>().ok().filter(|v| v.is_finite());
    Some((number("crs:Temperature").filter(|t| *t > 0.0)?, number("crs:Tint")?))
}

/// The parsed develop settings in `text` when their white balance is `mode`; `None` for another mode or text that
/// does not parse. The substring test only skips parsing text that cannot match.
fn settings_with_white_balance(text: &str, mode: &str) -> Option<crate::crs::Props> {
    if !text.contains(mode) {
        return None;
    }
    let root = crate::preset_import::parse_lua(text).ok()?;
    let (props, _) = crate::preset_import::lua_settings_props(&root).ok()?;
    (props.get("crs:WhiteBalance")?.first()?.as_str() == mode).then_some(props)
}

/// The as-shot white of each photo with a Custom white balance (issue #510: without it a raw developed relative to
/// its as-shot look can't take the Kelvin). Optional: what was read before a failure is kept, with a warning.
fn custom_as_shot(reader: &Reader, develops: &HashMap<i64, String>, cancel: &AtomicBool, warnings: &mut Vec<String>) -> HashMap<i64, (f64, f64)> {
    let wanted: HashSet<i64> = develops.iter().filter(|(_, t)| settings_with_white_balance(t, "Custom").is_some()).map(|(id, _)| *id).collect();
    let mut found = HashMap::new();
    if !wanted.is_empty()
        && let Err(error) = reader.as_shot_whites(&wanted, cancel, &mut found)
        && !cancel.load(Ordering::Relaxed)
    {
        warnings.push(format!("as-shot white balance from Lightroom history: {error}"));
    }
    found
}

/// The id of the installed base curve whose file stem is `stem` (a Capture One film curve's file name), or `None`
/// when no such curve file is installed. The folder is read when nothing is installed yet, and once more per import
/// when a curve is missing but its file is in the folder (it was added since the last scan).
fn capture_one_curve_installed(stem: &str, rescanned: &mut bool) -> Option<String> {
    use lcc_develop::base_curve;
    if base_curve::library().is_empty() {
        crate::base_curves::install_once();
    }
    let id = base_curve::id_for(stem);
    if base_curve::get(&id).is_some() {
        return Some(id);
    }
    if !*rescanned && crate::base_curves::dir().is_some_and(|d| d.join(format!("{stem}.json")).is_file()) {
        *rescanned = true;
        crate::base_curves::refresh();
        return base_curve::get(&id).map(|_| id);
    }
    None
}

/// Lightroom's `Adobe_images.orientation`: where the stored image's top-left and top-right corners
/// land in the displayed photo, naming the displayed corners A, B, C, D clockwise from the top left
/// (`AB` upright, `BC` a quarter turn clockwise, `DA` a quarter turn counter-clockwise, `BA` mirrored).
fn lightroom_orientation(code: &str) -> Option<Orientation> {
    const ALL: [Orientation; 8] = [
        Orientation::Normal,
        Orientation::FlipH,
        Orientation::Rotate180,
        Orientation::FlipV,
        Orientation::Transpose,
        Orientation::Rotate90,
        Orientation::Transverse,
        Orientation::Rotate270,
    ];
    let corner = |o: Orientation, x: f64, y: f64| match o.map(x, y, 1.0, 1.0) {
        (u, v) if u < 0.5 && v < 0.5 => 'A',
        (_, v) if v < 0.5 => 'B',
        (u, _) if u >= 0.5 => 'C',
        _ => 'D',
    };
    ALL.into_iter().find(|&o| code.chars().eq([corner(o, 0.0, 0.0), corner(o, 1.0, 0.0)]))
}

/// Lightroom's crop in the app's frame. `crs` gives the crop's top-left (`CropLeft`, `CropTop`)
/// and bottom-right (`CropRight`, `CropBottom`) corners on the stored image (before orientation and
/// straightening), normalized to its size, plus a straighten angle that turns the other way to
/// The app's. The app's crop is a rectangle in the oriented image rotated by `angle` about its
/// centre, normalized to the oriented image's size, so the corners go through the orientation and
/// then the rotation; `stored_aspect` (width / height of the stored image) matters once the
/// rectangle turns. On a real catalog this reproduced the frame aspect of all 223 straightened crops
/// in Lightroom's exports within 1%.
pub(crate) fn catalog_crop(partial: &mut Value, orientation: Orientation, stored_aspect: f64) {
    let Some(geometry) = partial.pointer_mut("/crop/geometry").and_then(Value::as_object_mut) else { return };
    let edge = |k: &str| geometry.get("rect").and_then(|r| r.get(k)).and_then(Value::as_f64);
    let (Some(x0), Some(y0), Some(x1), Some(y1)) = (edge("x0"), edge("y0"), edge("x1"), edge("y1")) else { return };
    let lightroom_angle = geometry.get("angle").and_then(Value::as_f64).unwrap_or(0.0);
    if orientation == Orientation::Normal && lightroom_angle == 0.0 {
        return;
    }
    let w = if stored_aspect.is_finite() && stored_aspect > 0.0 { stored_aspect } else { 1.0 };
    let (ow, oh) = if orientation.swaps_axes() { (1.0, w) } else { (w, 1.0) };
    // a mirror turns the straighten the other way too
    let angle = if orientation.to_parts().0 { lightroom_angle } else { -lightroom_angle };
    let to_rotated = Affine::rotate_about(angle.to_radians(), Point::new(ow / 2.0, oh / 2.0));
    let corner = |x: f64, y: f64| {
        let (u, v) = orientation.map(x * w, y, w, 1.0);
        to_rotated.apply(Point::new(u, v))
    };
    let r = Rect::from_points(corner(x0, y0), corner(x1, y1));
    geometry.insert("rect".into(), json!({"x0": r.x0 / ow, "y0": r.y0 / oh, "x1": r.x1 / ow, "y1": r.y1 / oh}));
    geometry.insert("angle".into(), json!(angle));
}

fn strip_lua_sentinels(value: &mut crate::preset_import::Lua) -> usize {
    use crate::preset_import::Lua;
    match value {
        Lua::Num(n) if *n == -999999.0 => {
            *value = Lua::Nil;
            1
        }
        Lua::Table(array, fields) => {
            let mut removed = array.iter_mut().map(strip_lua_sentinels).sum::<usize>();
            fields.retain_mut(|(_, value)| {
                removed += strip_lua_sentinels(value);
                !matches!(value, Lua::Nil)
            });
            removed
        }
        _ => 0,
    }
}

/// Remove the `crs:` fields of a parsed packet whose value is Lightroom's "not set" (-999999), from both the flat and
/// the structured properties, so they read as absent.
fn strip_unset_crs_fields(d: &mut lcc_meta::XmpData) {
    let unset = |s: &str| s.trim().parse::<f64>().is_ok_and(|v| v == -999999.0);
    d.properties.retain(|k, v| !(k.starts_with("crs:") && v.len() == 1 && v.iter().all(|s| unset(s))));
    d.values.retain(|k, v| !(k.starts_with("crs:") && matches!(v, lcc_meta::XmpValue::Text(s) if unset(s))));
}

fn strip_xmp_sentinels(value: &mut Value) {
    match value {
        Value::Object(fields) => fields.retain(|_, value| {
            if value.as_f64() == Some(-999999.0) {
                return false;
            }
            strip_xmp_sentinels(value);
            true
        }),
        Value::Array(values) => {
            if values.iter().any(|v| v.as_f64() == Some(-999999.0)) {
                values.clear();
            } else {
                for v in values {
                    strip_xmp_sentinels(v);
                }
            }
        }
        _ => {}
    }
}

/// Import into the current library. Existing edited records are preserved unless explicitly
/// requested; missing originals remain catalogued for later relinking. The source catalog is read-only.
pub fn import(s: &mut crate::Session, path: &Path, update_existing: bool) -> crate::Result<Value> {
    import_with(s, path, update_existing, false)
}

/// [`import`], committing the catalog's photos before their originals are read when `read_originals_later`
/// ([`crate::lightroom_job::LightroomJob::read_originals_later`]); `library.readOriginals` reads them afterwards.
pub fn import_with(s: &mut crate::Session, path: &Path, update_existing: bool, read_originals_later: bool) -> crate::Result<Value> {
    let mut job = crate::lightroom_job::LightroomJob::new(s, path.to_path_buf(), update_existing)?.read_originals_later(read_originals_later);
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let prepared = job.prepare(&cancel)?;
    let completion = crate::lightroom_job::commit_prepared(s, prepared)?;
    if s.library.as_ref().is_some_and(|library| library.on_disk) {
        s.persist()?;
    }
    completion.finalization.finish()?;
    Ok(completion.report)
}

#[cfg(test)]
fn apply(s: &mut crate::Session, data: CatalogImport, update_existing: bool) -> crate::Result<Value> {
    let archive_dir = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join(lcc_catalog::library_files::INTEROP_DIR));
    let index_path = archive_dir.as_ref().map(|p| p.join("lightroom-index.json"));
    let mut index = load_index(index_path.as_deref())?;
    let archive_path = archive_dir
        .as_ref()
        .map(|dir| crate::lightroom_archive::store(dir, &data).map(|stored| stored.path).map_err(|e| error(e.to_string())))
        .transpose()?;
    let undo0 = s.undo.len();
    let existing: HashMap<_, _> =
        s.catalog.photos().filter(|p| p.copy_of.is_none()).filter_map(|p| source_path(p).map(|path| (key(path), p.id))).collect();
    let paths: Vec<_> = data
        .photos
        .iter()
        .filter(|p| number(&p.image, "masterImage") == 0 && !existing.contains_key(&key(&p.path)) && p.original_is_file())
        .map(|p| p.path.clone())
        .collect();
    let missing_sources: HashSet<String> =
        data.photos.iter().filter(|p| number(&p.image, "masterImage") == 0).filter(|p| !p.original_is_file()).map(|p| key(&p.path)).collect();
    let opts = crate::import::ImportOptions {
        mode: crate::import::ImportMode::Add,
        keep_sidecars: true,
        import_held_companions: true,
        ignore_xmp: crate::capture_one_catalog::is_capture_one(Path::new(&data.source)),
        ..Default::default()
    };
    let files = crate::import::import_with(s, &paths, &opts)?;
    let applied = match apply_prepared(
        s,
        data,
        ApplyPrepared { update_existing, files, index: &mut index, archive_path, missing_sources: &missing_sources, undo0 },
    ) {
        Ok(applied) => applied,
        // what it committed (the files added, and the parts of a large import) goes back, as the job's import does
        Err(e) => {
            return Err(match crate::lightroom_job::undo_since(s, undo0) {
                Ok(()) => e,
                Err(back) => error(format!("{e}; the photos it added could not be taken back: {back}")),
            });
        }
    };
    if let Some(path) = index_path {
        s.persist()?;
        let bytes = serde_json::to_vec(&applied.index).map_err(|e| error(e.to_string()))?;
        lcc_catalog::safe_file::write_atomic(&path, &bytes).map_err(|e| error(e.to_string()))?;
    }
    Ok(applied.report)
}

/// The ops a catalog import commits at a time (issue #1361). Each part is committed, folded into the import's one undo
/// step, and saved before the next is built, so the session holds one part's ops and their log copy, not the whole
/// catalog's: a commit keeps a copy of its op until it is saved, about 10 KB a photo.
#[cfg(not(test))]
const COMMIT_PART_OPS: usize = 20_000;
/// Small in tests, so every import test commits in several parts.
#[cfg(test)]
const COMMIT_PART_OPS: usize = 3;

/// Commit `ops` as one part of the import named `step`, fold it into the steps the import committed since the undo
/// stack was `undo0` long, and save it when the library is on disk. A failed save leaves the part queued, to be saved
/// with the rest (and reported then); a later failure of the import takes every part back.
fn commit_part(s: &mut crate::Session, step: &str, ops: &mut Vec<Op>, undo0: usize) -> crate::Result<()> {
    s.commit(step, Op::Batch { ops: std::mem::take(ops) })?;
    s.merge_undo(s.undo.len().saturating_sub(undo0), step);
    if s.library.as_ref().is_some_and(|l| l.on_disk)
        && let Err(e) = s.persist()
    {
        log::warn!("Lightroom import: a part could not be saved yet ({e}); it stays queued");
    }
    Ok(())
}

/// Apply prepared normal-file results and Lightroom metadata in one owner-thread operation.
/// This function does no filesystem work; callers finish its returned index separately.
pub(crate) struct ApplyPrepared<'a> {
    pub(crate) update_existing: bool,
    pub(crate) files: crate::import::ImportReport,
    pub(crate) index: &'a mut ImportIndex,
    pub(crate) archive_path: Option<PathBuf>,
    pub(crate) missing_sources: &'a HashSet<String>,
    pub(crate) undo0: usize,
}

/// The catalog's collections with each id once, in catalog order. A row repeated as it is drops quietly; a different
/// collection with an id an earlier one has is left out with a warning naming both, since two albums can't have one id
/// (#1588: one bad Lightroom record costs that record, not the import). The photos listed under the id go to the first.
fn first_of_each_collection<'a>(data: &'a CatalogImport, warnings: &mut Vec<String>) -> Vec<&'a Row> {
    let mut first: HashMap<i64, &Row> = HashMap::new();
    let mut rows = Vec::new();
    for collection in &data.collections {
        let id = number(collection, "id_local");
        let Some(kept) = first.get(&id) else {
            first.insert(id, collection);
            rows.push(collection);
            continue;
        };
        if *kept != collection {
            let photos = if data.members.iter().any(|m| id_of(m, "collection") == Some(id)) {
                format!("; the photos listed under that id go to “{}”", text(kept, "name"))
            } else {
                String::new()
            };
            warnings.push(format!(
                "collection “{}”: not imported, it has the id of collection “{}”{photos}",
                text(collection, "name"),
                text(kept, "name")
            ));
        }
    }
    rows
}

/// Turn the read catalog into library records in one undo step and return the import report
/// (added, missing, failed, warnings and skipped images).
pub(crate) fn apply_prepared(s: &mut crate::Session, mut data: CatalogImport, context: ApplyPrepared<'_>) -> crate::Result<AppliedImport> {
    let ApplyPrepared { update_existing, mut files, index, archive_path, missing_sources, undo0 } = context;
    let sidecars_read = std::mem::take(&mut files.sidecars_read);
    // nothing but a file type the app reads becomes a record, whichever route got here (#2135)
    refuse_non_media(&mut data);
    validate(&data).map_err(error)?;
    // the undo step names the program the catalog comes from
    let step =
        if crate::capture_one_catalog::is_capture_one(Path::new(&data.source)) { "Import Capture One Catalog" } else { "Import Lightroom Catalog" };
    // photos this import makes records for: once a part of the import is committed they are in the catalog, and a
    // later image with the same original must still get its own record, as when the import was one commit
    let mut created: HashSet<PhotoId> = HashSet::new();
    let mut warnings = data.warnings.clone();
    // the typed form of the warnings about a cached packet's saved develop settings that could not be read whole
    let mut settings_warnings: Vec<crate::import::ImportWarning> = Vec::new();
    // Records this import has just added, or promoted from Local untouched since browsing, hold
    // no edits of the library's own, even when adding or browsing read develop settings from the
    // file's XMP: the catalog's settings apply to them.
    let changed: HashSet<_> = files.promoted_changed.iter().collect();
    let added: HashSet<_> = files.imported.iter().filter(|id| !changed.contains(id)).copied().map(PhotoId).collect();
    let duplicates: HashMap<_, _> = files.duplicates.iter().filter_map(|d| d.existing.map(|id| (key(&d.path), PhotoId(id)))).collect();
    let mut by_path: HashMap<_, _> =
        s.catalog.photos().filter(|p| p.copy_of.is_none()).filter_map(|p| source_path(p).map(|path| (key(path), p.id))).collect();
    let mut ids = HashMap::new();
    let mut ops = Vec::new();
    let now = (s.clock)();
    let mut missing = Vec::new();
    // Normal import counts probed originals; catalog import also adds offline records,
    // distinct originals with identical bytes, and virtual copies.
    let mut imported = files.imported.len();
    let mut promoted = HashSet::new();
    let mut unmapped = BTreeMap::new();
    // Capture One white balances applied on the relative scale (`crate::capture_one_develop`): approximate
    let mut capture_one_wb_approximate = 0usize;
    // Capture One exposures on rendered files above its highlight shoulder's start (`crate::capture_one_develop`): approximate
    let mut capture_one_exposure_approximate = 0usize;
    // Capture One tone settings that are only approximate (`crate::capture_one_develop::approximate`): a negative
    // Highlight, a positive Shadow, a positive Saturation on a raw (as Vibrance), a negative Saturation on a rendered file
    let mut capture_one_highlight_approximate = 0usize;
    let mut capture_one_shadow_approximate = 0usize;
    let mut capture_one_saturation_as_vibrance = 0usize;
    let mut capture_one_saturation_rendered = 0usize;
    // a positive Saturation on a rendered file, which isn't imported
    let mut capture_one_saturation_unimported = 0usize;
    // Capture One film curves whose base curve file isn't installed, by file stem, with the photos using each
    let mut capture_one_missing_curves: BTreeMap<String, usize> = BTreeMap::new();
    // (the curve folder is scanned again once per import, when a curve is missing but its file is in the folder)
    let mut capture_one_rescanned = false;
    // Capture One photos with a film curve that weren't developed as raws (a file the app can't develop, or not read)
    let mut capture_one_not_raw = 0usize;
    // Capture One images that share their original with an earlier image of the import, and so its record
    let mut capture_one_shared_originals = 0usize;
    let mut records_seen: HashSet<PhotoId> = HashSet::new();
    let mut preserved = 0;
    let mut history_imported = 0usize;
    let mut snapshots_imported = 0usize;
    // images dated at the import, or left undated, because their Lightroom edit time can't be read
    let mut untimed = Vec::new();
    // Masters precede their virtual copies.
    let mut photos: Vec<_> = data.photos.iter().collect();
    photos.sort_by_key(|p| number(&p.image, "masterImage") != 0);
    let copy_masters: HashSet<_> = data.photos.iter().map(|p| number(&p.image, "masterImage")).filter(|id| *id != 0).collect();
    let refused: HashSet<_> = data.photos.iter().filter(|p| matches!(p.original, Original::Refused(_))).map(|p| p.source_id).collect();
    let mut planned: HashMap<PhotoId, Photo> = HashMap::new();
    // A Capture One variant is its own photo: a further variant of an image (a virtual copy) starts from its master's
    // record as it was before the master's catalog data was applied, and with no develop settings, import look or edit
    // date of the master's. (A Lightroom virtual copy's own settings replace its master's, so it keeps starting from
    // the master as it is.)
    let is_capture_one = crate::capture_one_catalog::is_capture_one(Path::new(&data.source));
    // (for the lines of the result window that name the program the catalog came from)
    let source_name = if is_capture_one { "Capture One" } else { "Lightroom" };
    let mut unmerged_masters: HashMap<PhotoId, Photo> = HashMap::new();
    // diagnostics (issue #1363): the per-photo loop as one step, how far it has got, and each photo's time in aggregate
    // `done` counts the photos finished before the current one (a hang in photo k shows done=k-1); an error passed up
    // with `?` ends the stage `abandoned`, and the enclosing `lightroom_commit` records the error
    let photos_total = photos.len() as u64;
    let mut photos_span =
        lcc_diag::span(lcc_diag::Subsystem::Commit, "apply_photos", lcc_diag::Class::Top, &[("photos", lcc_diag::Val::U64(photos_total))]);
    for (finished, src) in photos.into_iter().enumerate() {
        let _photo_timer = lcc_diag::item_timer(lcc_diag::Subsystem::Commit, "apply_photo");
        photos_span.note("done", lcc_diag::Val::U64(finished as u64));
        let master = number(&src.image, "masterImage");
        if master == 0 && missing_sources.contains(&key(&src.path)) {
            missing.push(src.path.clone());
        }
        // A refused path must not become a library record the app would look at later; its
        // virtual copies go with it. (`masterImage` is 0 for a master, so a refused id of 0, from
        // a malformed catalog, must not refuse every master.)
        if refused.contains(&src.source_id) || (master != 0 && refused.contains(&master)) {
            continue;
        }
        let indexed = index
            .photos
            .get(&identity(&data, src))
            .copied()
            .map(PhotoId)
            .filter(|id| s.catalog.photo(*id).is_some_and(|p| source_path(p).is_some_and(|path| key(path) == key(&src.path))))
            .filter(|id| !created.contains(id));
        let existing_id =
            indexed.or_else(|| if master == 0 { by_path.get(&key(&src.path)).copied() } else { None }).filter(|id| !created.contains(id));
        // (a Capture One image whose original another image of this import already has: the two share one record)
        if is_capture_one
            && master == 0
            && let Some(id) = existing_id
            && !records_seen.insert(id)
        {
            capture_one_shared_originals = capture_one_shared_originals.saturating_add(1);
        }
        // a record made here from the catalog alone: an original that is missing, or not read yet (issue #1303)
        let mut catalog_only = false;
        let mut p = if let Some(id) = existing_id.and_then(|id| s.catalog.photo(id)) {
            (**id).clone()
        } else if master != 0 {
            let master_id = ids.get(&master).copied().ok_or_else(|| error(format!("virtual copy {}: missing master", src.source_id)))?;
            let from = if is_capture_one { unmerged_masters.get(&master_id) } else { planned.get(&master_id) };
            let mut p = from
                .cloned()
                .or_else(|| s.catalog.photo(master_id).map(|p| (**p).clone()))
                .ok_or_else(|| error("virtual copy master is unavailable"))?;
            p.id = s.catalog.alloc_photo_id();
            p.copy_of = Some(master_id);
            if is_capture_one {
                // nothing of the master's own edits comes along: the copy has the camera's defaults, and only its own
                // variant's settings go on top
                p.develop = Arc::new(p.camera_defaults());
                p.import_look = None;
                p.import_state = None;
                p.before = None;
                p.edited = None;
                p.history.clear();
                p.history_cursor = None;
                p.versions.clear();
            }
            p
        } else if let Some(duplicate) = duplicates.get(&key(&src.path)).and_then(|id| s.catalog.photo(*id)) {
            // Catalogs can contain distinct originals with identical bytes and independent edits.
            let mut p = (**duplicate).clone();
            p.id = s.catalog.alloc_photo_id();
            p.source = Source::File { path: src.path.clone() };
            p.file_name = Path::new(&src.path).file_name().map(|n| n.to_string_lossy().into()).unwrap_or_else(|| src.path.clone());
            p
        } else {
            let id = s.catalog.alloc_photo_id();
            let name = Path::new(&src.path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| src.path.clone());
            // Lightroom stores the file's stored size; a record's size is upright, as a probe of the file gives it (a
            // turned photo's crop is oriented against it below, and reading the original later must not turn it)
            let side = |k: &str| number(&src.image, k).clamp(0, i64::from(u32::MAX)) as u32;
            let (w, h) = (side("fileWidth"), side("fileHeight"));
            let turned = lightroom_orientation(text(&src.image, "orientation")).is_some_and(|o| o.swaps_axes());
            let (upright_w, upright_h) = if turned { (h, w) } else { (w, h) };
            let mut p = Photo::new(id, Source::File { path: src.path.clone() }, &name, text(&src.image, "fileFormat"), upright_w, upright_h, &now);
            // (a Capture One variant with a camera model and a film curve of a raw is one, whatever its extension)
            let c1_raw = src.capture_one.as_deref().is_some_and(|c| c.film_curve.is_some());
            if c1_raw || ["RAW", "DNG", "ARW", "CR2", "CR3", "NEF", "NRW", "RAF", "ORF", "RW2", "PEF"].contains(&p.format.to_uppercase().as_str()) {
                p.kind = lcc_catalog::MediaKind::Raw;
            }
            catalog_only = true;
            p
        };
        // Lightroom gives any photo a Copy Name, not only a virtual copy (some use it as a short title).
        let copy_name = text(&src.image, "copyName");
        p.copy_name = if master != 0 { Some(copy_name.to_string()) } else { Some(copy_name.to_string()).filter(|n| !n.is_empty()) };
        // Offline videos bypass file probing; Lightroom's format still identifies their kind.
        if text(&src.image, "fileFormat").eq_ignore_ascii_case("VIDEO") {
            p.kind = lcc_catalog::MediaKind::Video;
        }
        // it starts as a photo the add step makes would: its camera (from the catalog, as a probe gives it), then the
        // import defaults (Constrain Crop, a default preset, copyright), so reading its original later changes nothing
        if catalog_only {
            fill_camera(&mut p.meta, &src.image);
            // a camera's own correction starts on before the file is read, so these defaults, Lightroom's settings,
            // History and snapshots, and Reset all have it
            let model = Some(text(&src.image, EXIF_CAMERA_MODEL)).filter(|m| !m.is_empty()).unwrap_or(&p.meta.camera_model);
            if p.kind == lcc_catalog::MediaKind::Raw
                && crate::files::camera_corrects_lens(p.extension(), model)
                // (develop settings replace a default preset's; without them a preset that switches the box on keeps it)
                && !(src.settings.is_empty() && crate::import::lens_on_without_camera(s, &p))
            {
                p.embedded_lens = Some(Box::new(crate::files::unread_camera_lens()));
            }
            crate::import::apply_import_defaults(s, &mut p);
        }
        ids.insert(src.source_id, p.id);
        index.photos.insert(identity(&data, src), p.id.0);
        if is_capture_one && copy_masters.contains(&src.source_id) {
            unmerged_masters.insert(p.id, p.clone());
        }
        // A record this import added, or a Local one untouched since browsing (an offline original
        // never reaches the add step, so it is judged here), holds no edits of the library's own.
        let new_variant_copy = is_capture_one && master != 0 && existing_id.is_none();
        let fresh = catalog_only
            || new_variant_copy
            || existing_id.is_some_and(|id| added.contains(&id) || s.catalog.photo(id).is_some_and(|q| q.untouched_local()));
        // Every photo Lightroom has carries its edit date (below), so a date alone doesn't say the library edited it:
        // its settings or its History do.
        let library_edits = existing_id.is_some() && !fresh && p.edited.is_some() && (p.is_edited() || !p.history.is_empty());
        let keep_develop = library_edits && !update_existing;
        // A photo the library already had keeps its own rating, flag, label, keywords and caption unless Update
        // Existing is on: changes made in Lightroom since come in only when asked (issue #1591, entry 1; Andrew's
        // decision 2026-12-11). Counted as kept only where they differ from the catalog's.
        let kept_marks = (existing_id.is_some() && !fresh && !update_existing)
            .then(|| (p.rating, p.flag, p.label, p.meta.keywords.clone(), p.meta.caption.clone()));
        let touched = touch_time(&src.image);
        // (no edit date to give it, and nothing to warn about)
        let untouched = never_touched(&src.image);
        // dated from the catalog's develop settings (below); otherwise from `touched` alone
        let mut dated = false;
        let previous_develop = (p.develop.clone(), p.edited.clone());
        let orientation = lightroom_orientation(text(&src.image, "orientation")).unwrap_or_default();
        let stored_aspect = number(&src.image, "fileWidth") as f64 / number(&src.image, "fileHeight") as f64;
        // Lightroom leaves some settings at zero (Clarity, Texture) out of its develop text, so the
        // catalog's settings start from the camera's defaults, not from what the file's XMP (or a
        // default import preset) gave the photo. With no develop text, or one that can't be read,
        // there is nothing to replace them with.
        if fresh
            && !src.settings.is_empty()
            && mapped_settings(
                &src.settings,
                crate::crs::Target::for_photo(&p),
                p.width.max(1) as f64 / p.height.max(1) as f64,
                orientation,
                stored_aspect,
            )
            .is_ok()
        {
            p.develop = Arc::new(p.camera_defaults());
        }
        // a raw's Capture One film curve becomes the base curve of the same name when that file is installed, and the
        // raw is then developed with the app's own colour; otherwise it keeps the default base tone and colour, and the
        // curve is reported (a photo that isn't developed as a raw is reported on its own line)
        let curve = match src.capture_one.as_deref() {
            Some(c1) if src.settings.is_empty() && !keep_develop && !p.develops_raw() && c1.film_curve.is_some() => {
                capture_one_not_raw = capture_one_not_raw.saturating_add(1);
                None
            }
            Some(c1) if src.settings.is_empty() && !keep_develop && p.develops_raw() => c1.film_curve.as_deref().and_then(|stem| {
                let found = capture_one_curve_installed(stem, &mut capture_one_rescanned);
                if found.is_none() {
                    let count = capture_one_missing_curves.entry(stem.to_string()).or_default();
                    *count = count.saturating_add(1);
                }
                found
            }),
            _ => None,
        };
        // a Capture One variant's settings (partial: what it uses) start from the camera's defaults too
        if fresh && src.settings.is_empty() && src.capture_one.as_deref().is_some_and(|c| !c.is_empty()) {
            let relative =
                curve.is_none() && p.relative_wb() || curve.is_some() && lcc_catalog::relative_wb_camera_as(p.colour_format(), &p.meta.camera, "lc");
            p.develop = Arc::new(p.camera_defaults_as(relative));
        }
        if !src.xmp.is_empty() {
            match lcc_meta::parse_xmp(&src.xmp).map(|mut d| {
                // Lightroom's "not set" value (-999999) in the cached packet means no value, as in the develop text:
                // removed before the settings are read, because an old process version's field (Shadows) is
                // converted on reading and would no longer be recognisable afterwards (Blacks +100)
                strip_unset_crs_fields(&mut d);
                crate::sidecar::sidecar_from_xmp(&d, crate::crs::Target::for_photo(&p))
            }) {
                Ok(mut sc) => {
                    // (the cached packet's own saved settings that could not be read: the typed warning in the report's
                    // `settingsWarnings` and the plain line among its `warnings`)
                    if let Some(mut w) = sc.settings_warning(|| format!("Lightroom catalog image {}", src.source_id)) {
                        w.path = format!("image {}", src.source_id);
                        w.photo = Some(p.id.0);
                        settings_warnings.push(w);
                        warnings.extend(sc.settings_problem(&format!("image {} XMP", src.source_id)));
                    }
                    if let Some(crate::sidecar::DevelopPatch::Partial(partial)) = &mut sc.develop {
                        strip_xmp_sentinels(partial);
                        // its crop, spots and masks are on the stored image, as in the develop text
                        let photo_aspect = f64::from(p.width) / f64::from(p.height);
                        crate::sidecar::orient_lightroom_patch(partial, orientation, stored_aspect, photo_aspect);
                    }
                    crate::sidecar::merge_into(&mut p, &sc, &now);
                }
                Err(e) => warnings.push(format!("image {} XMP: {e}", src.source_id)),
            }
        }
        // Lightroom's own caption, over the cached packet's (which can lack it or be older)
        if !src.caption.is_empty() {
            p.meta.caption = src.caption.clone();
        }
        // and its copyright notice and creator (issue #1591, entry 6)
        if !src.rights.copyright.is_empty() {
            p.meta.copyright = src.rights.copyright.clone();
        }
        if !src.rights.creator.is_empty() {
            p.meta.creator = src.rights.creator.clone();
        }
        p.rating = number(&src.image, "rating").clamp(0, 5) as u8;
        p.flag = match number(&src.image, "pick") {
            1 => Flag::Pick,
            -1 => Flag::Reject,
            _ => Flag::None,
        };
        p.label = s.catalog.label_from_name(text(&src.image, "colorLabels"));
        fill_camera(&mut p.meta, &src.image);
        // A capture time the library can't hold would fail the whole batch at `SetCaptured`, and an
        // impossible date (2026-02-30) would roll over to another day in date grouping: it is left
        // out with a warning (the catalog's value stays in the import archive). A year or a month
        // alone (`1983`, `1983-04`: a scanned print's date, from its XMP) is kept as stated.
        let captured = text(&src.image, "captureTime");
        let is_date = |c: &str| lcc_catalog::dates::normalize_iso(&lcc_catalog::dates::capture_start(c)).is_some();
        if is_date(captured) {
            p.captured = Some(captured.into());
        } else if !captured.is_empty() {
            warnings.push(format!("image {}: capture time “{captured}” is not a date; imported without it", src.source_id));
        }
        // a new record (a virtual copy, a duplicate) doesn't inherit a time an earlier import stored unchecked
        if s.catalog.photo(p.id).is_none()
            && let Some(inherited) = p.captured.take_if(|c| !is_date(c))
        {
            warnings.push(format!("image {}: inherited capture time “{inherited}” is not a date; imported without it", src.source_id));
        }
        if !src.keywords.is_empty() {
            p.meta.keywords = src.keywords.clone();
        }
        // (develop settings count as kept when the library edited them since the catalog's last edit time it took)
        let mut kept_any = keep_develop && p.edited != touched;
        if let Some((rating, flag, label, keywords, caption)) = kept_marks {
            kept_any |= p.rating != rating || p.flag != flag || p.label != label || p.meta.keywords != keywords || p.meta.caption != caption;
            (p.rating, p.flag, p.label, p.meta.keywords, p.meta.caption) = (rating, flag, label, keywords, caption);
        }
        if kept_any {
            preserved += 1;
        }
        if !src.settings.is_empty() && !keep_develop {
            let target = crate::crs::Target::for_photo(&p);
            let aspect = p.width.max(1) as f64 / p.height.max(1) as f64;
            let base = p.develop.clone();
            // (the current settings, every History step and every snapshot alike)
            let own_lens = crate::files::photo_corrects_lens(&p);
            let own = |mapped: Result<(Value, Vec<String>), String>| {
                mapped.map(|(mut partial, unknown)| {
                    crate::crs::keep_own_lens_correction(&mut partial, own_lens);
                    (partial, unknown)
                })
            };
            let mapped = mapped_settings_from(&src.settings, src.as_shot_white, target, aspect, orientation, stored_aspect);
            // Lightroom's own switch, on: the photo's edit, not the camera's default
            let adobe_on = mapped.as_ref().is_ok_and(|(v, _)| crate::crs::turns_lens_on(v));
            match apply_mapped(&base, own(mapped)) {
                Ok((develop, unknown)) => {
                    p.develop = Arc::new(develop);
                    if !untouched {
                        if touched.is_none() {
                            untimed.push(src.source_id);
                        }
                        p.edited = Some(touched.clone().unwrap_or_else(|| now.clone()));
                    }
                    dated = true;
                    if !unknown.is_empty() {
                        unmapped.insert(src.source_id, unknown);
                    }
                }
                Err(e) => warnings.push(format!("image {} settings: {e}", src.source_id)),
            }
            let (steps, skipped, left_out) =
                history_steps(&src.history, &base, &p.develop, |t| own(mapped_settings(t, target, aspect, orientation, stored_aspect)));
            if skipped > 0 {
                warnings
                    .push(format!("image {}: {skipped} Lightroom history step(s) could not be read or applied; left out of History", src.source_id));
            }
            if left_out > 0 {
                warnings.push(format!(
                    "image {}: History keeps the newest {} steps; the oldest {left_out} Lightroom step(s) were left out",
                    src.source_id,
                    lcc_catalog::HISTORY_LIMIT
                ));
            }
            if !steps.is_empty() {
                history_imported += steps.len();
                p.history = steps;
            }
            let (versions, skipped) =
                snapshot_versions(&src.snapshots, &base, &now, |t| own(mapped_settings(t, target, aspect, orientation, stored_aspect)));
            if skipped > 0 {
                warnings.push(format!("image {}: {skipped} Lightroom snapshot(s) could not be read or applied; left out of Versions", src.source_id));
            }
            if !versions.is_empty() {
                snapshots_imported += versions.len();
                p.versions = versions;
            }
            // (kept until here so History and snapshots read the photo as one whose camera corrects it)
            if adobe_on && p.embedded_lens.as_deref() == Some(&crate::files::unread_camera_lens()) {
                p.embedded_lens = None;
            }
        } else if let Some(c1) = src.capture_one.as_deref()
            && !keep_develop
        {
            // what the variant uses that isn't imported is reported for it, settings applied or not
            let target = if curve.is_some() { crate::crs::Target::for_photo_as(&p, "lc") } else { crate::crs::Target::for_photo(&p) };
            // (a rendered file's exposure is converted: Capture One's acts on its encoded values; a raw's, even one shown from
            // its preview, is taken as it is)
            let rendered = p.kind == lcc_catalog::MediaKind::Image;
            // (a photo that gets a curve is developed as the app's own colour, not through a profile of the user's: its
            // white balance is converted through the camera database alone, not measured against an as-shot white the
            // app may have read under such a profile)
            let as_shot = if curve.is_some() { None } else { p.as_shot_wb };
            let (mut partial, unknown) = crate::capture_one_develop::partial_for(c1, target, as_shot, rendered);
            if rendered && c1.exposure.is_some_and(crate::capture_one_develop::exposure_is_approximate) {
                capture_one_exposure_approximate = capture_one_exposure_approximate.saturating_add(1);
            }
            let approximate = crate::capture_one_develop::approximate(c1, rendered);
            capture_one_highlight_approximate = capture_one_highlight_approximate.saturating_add(usize::from(approximate.highlight));
            capture_one_shadow_approximate = capture_one_shadow_approximate.saturating_add(usize::from(approximate.shadow));
            capture_one_saturation_as_vibrance = capture_one_saturation_as_vibrance.saturating_add(usize::from(approximate.saturation_as_vibrance));
            capture_one_saturation_rendered = capture_one_saturation_rendered.saturating_add(usize::from(approximate.saturation_rendered));
            if unknown.iter().any(|u| u == crate::capture_one_develop::SATURATION_POSITIVE_RENDERED) {
                capture_one_saturation_unimported = capture_one_saturation_unimported.saturating_add(1);
            }
            if let Some(id) = &curve {
                let profile = serde_json::json!({"profile": {"camera": "lc", "base_curve": id}});
                if fresh || !p.is_edited() {
                    // Capture One's base look for a raw, the camera's own curve with the app's colour (and the as-shot
                    // white balance that goes with it), is the photo's baseline, not an edit: Reset returns to it, and
                    // a photo with nothing else imported stays unedited. A curve the variant chose itself goes on top
                    // of it as an edit; when the camera's own curve isn't installed the baseline has the colour only.
                    let baseline = if c1.film_curve_own {
                        c1.film_curve_default.as_deref().and_then(|stem| capture_one_curve_installed(stem, &mut capture_one_rescanned))
                    } else {
                        Some(id.clone())
                    };
                    let mut base_profile = serde_json::json!({"camera": "lc"});
                    if let (Some(base), Some(m)) = (&baseline, base_profile.as_object_mut()) {
                        m.insert("base_curve".into(), base.clone().into());
                    }
                    let relative = lcc_catalog::relative_wb_camera_as(p.colour_format(), &p.meta.camera, "lc");
                    let look =
                        Arc::new(lcc_develop::apply_partial(&p.camera_defaults_as(relative), &serde_json::json!({"profile": base_profile}), 1.0));
                    p.import_look = Some(look.clone());
                    p.develop = look;
                    if baseline.as_ref() != Some(id)
                        && let Some(map) = partial.as_object_mut()
                    {
                        map.insert("profile".into(), serde_json::json!({"base_curve": id}));
                    }
                } else if let (Some(map), Some(extra)) = (partial.as_object_mut(), profile.as_object()) {
                    // a photo edited here that is updated: the curve and colour are applied as edits
                    map.extend(extra.clone());
                }
            }
            if target == crate::crs::Target::RawRelative && partial.get("wb").is_some() {
                capture_one_wb_approximate = capture_one_wb_approximate.saturating_add(1);
            }
            if partial.as_object().is_some_and(|o| !o.is_empty()) {
                p.develop = Arc::new(lcc_develop::apply_partial(&p.develop, &partial, 1.0));
                if !untouched {
                    if touched.is_none() {
                        untimed.push(src.source_id);
                    }
                    p.edited = Some(touched.clone().unwrap_or_else(|| now.clone()));
                }
                dated = true;
            }
            if !unknown.is_empty() {
                unmapped.insert(src.source_id, unknown);
            }
        }
        // Lightroom dates every photo at its last edit, settings or not (or settings that can't be read); one edited
        // in the library keeps its own date.
        if !dated && !library_edits {
            match &touched {
                Some(t) => p.edited = Some(t.clone()),
                None if untouched => {}
                None => untimed.push(src.source_id),
            }
        }
        if keep_develop {
            (p.develop, p.edited) = previous_develop;
        }
        // Missing files bypass normal-file preparation, including its Local promotion.
        // Import still joins the library, and a virtual copy must inherit that membership.
        let was_local = p.local;
        p.local = false;
        let photo_id = p.id;
        // Only virtual-copy masters need a second owned photo while operations are staged.
        // Keeping every photo here doubled the new-record working set on large catalogs.
        if copy_masters.contains(&src.source_id) {
            planned.insert(photo_id, p.clone());
        }
        if let Some(old) = s.catalog.photo(p.id) {
            if old.kind != p.kind || old.copy_name != p.copy_name || old.import_look != p.import_look {
                // Repair older imports, bring a changed Copy Name across, and give a photo the import look that is
                // Capture One's base look (no op sets these), with existing reversible operations. Removing just the
                // record leaves album/stack membership intact; the enclosing batch is atomic. The record's cached
                // previews go with it, so they render again.
                let mut repaired = (**old).clone();
                repaired.kind = p.kind;
                repaired.copy_name = p.copy_name.clone();
                repaired.import_look = p.import_look.clone();
                ops.extend([Op::RemovePhoto { id: p.id }, Op::AddPhoto { photo: Box::new(repaired) }]);
            }
            if was_local && promoted.insert(p.id) {
                imported += 1;
                ops.push(Op::SetLocal { id: p.id, local: false });
            }
            ops.extend([
                Op::SetRating { id: p.id, rating: p.rating },
                Op::SetFlag { id: p.id, flag: p.flag },
                Op::SetLabel { id: p.id, label: p.label },
                Op::SetMeta { id: p.id, meta: Box::new(p.meta.clone()) },
            ]);
            // A record an earlier import gave a time that isn't a date keeps it: `SetCaptured` refuses
            // such a time, so setting it would fail the batch, and replacing it would leave an undo
            // that can't put it back.
            let settable = |c: Option<&str>| c.is_none_or(lcc_catalog::dates::is_capture_time);
            let stored = s.catalog.photo(p.id).and_then(|old| old.captured.clone());
            if settable(stored.as_deref()) && settable(p.captured.as_deref()) {
                ops.push(Op::SetCaptured { id: p.id, captured: p.captured.clone() });
            } else if let (Some(stored), true) = (&stored, p.captured != stored) {
                warnings.push(format!(
                    "image {}: the library's capture time “{stored}” is not a date, so {source_name}'s was not applied (undoing the import could not restore it)",
                    src.source_id
                ));
            }
            ops.push(Op::SetDevelop { id: p.id, settings: p.develop.clone(), label: "Lightroom catalog".into(), edited: p.edited.clone() });
            if !keep_develop && !src.history.is_empty() {
                ops.push(Op::SetHistory { id: p.id, history: p.history.clone() });
            }
            if !keep_develop && !src.snapshots.is_empty() {
                ops.push(Op::SetVersions { id: p.id, versions: p.versions.clone() });
            }
        } else {
            imported += 1;
            created.insert(p.id);
            ops.push(Op::AddPhoto { photo: Box::new(p) });
        }
        by_path.entry(key(&src.path)).or_insert(photo_id);
        if ops.len() >= COMMIT_PART_OPS {
            commit_part(s, step, &mut ops, undo0)?;
        }
    }
    if capture_one_exposure_approximate > 0 {
        warnings.push(format!(
            "Capture One Exposure: approximate on {capture_one_exposure_approximate} photo(s); on a rendered file the exposure is converted, and above +{} EV Capture One's highlight shoulder isn't reproduced",
            crate::capture_one_develop::EXPOSURE_SHOULDER_EV
        ));
    }
    if capture_one_highlight_approximate > 0 {
        warnings.push(format!(
            "Capture One Highlight: approximate on {capture_one_highlight_approximate} photo(s); strong negative values stay lighter than in Capture One in very bright areas"
        ));
    }
    if capture_one_shadow_approximate > 0 {
        warnings.push(format!(
            "Capture One Shadow: approximate on {capture_one_shadow_approximate} photo(s); positive values are imported at twice their value, held to the app's 100, and strong lifts stay darker than in Capture One"
        ));
    }
    if capture_one_saturation_as_vibrance > 0 {
        warnings.push(format!(
            "Capture One Saturation: positive values on {capture_one_saturation_as_vibrance} photo(s) are imported as Vibrance, which is approximate; skin tones stay less saturated than in Capture One, and strongly saturated colours are boosted a little less"
        ));
    }
    if capture_one_saturation_rendered > 0 {
        warnings.push(format!(
            "Capture One Saturation: approximate on {capture_one_saturation_rendered} rendered file(s); negative values are imported one to one, and the most saturated colours don't darken as much as in Capture One"
        ));
    }
    if capture_one_saturation_unimported > 0 {
        warnings.push(format!(
            "Capture One Saturation (positive values): used on {capture_one_saturation_unimported} rendered file(s), not imported yet (the photos keep the rest of their settings)"
        ));
    }
    if capture_one_wb_approximate > 0 {
        warnings.push(format!(
            "Capture One White Balance: approximate on {capture_one_wb_approximate} photo(s); their raws are edited on the \
             relative white balance scale, where Capture One's change can only be approximated"
        ));
    }
    if !capture_one_missing_curves.is_empty() {
        let photos = capture_one_missing_curves.values().fold(0usize, |a, n| a.saturating_add(*n));
        // the most used first
        let mut by_use: Vec<(&String, &usize)> = capture_one_missing_curves.iter().collect();
        by_use.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let named: Vec<&str> = by_use.iter().take(3).map(|(stem, _)| stem.as_str()).collect();
        let n = by_use.len();
        warnings.push(format!(
            "Capture One base curve: {photos} photo(s) use a curve file that isn't installed ({n} curve{}, e.g. {}); they use the default \
             base tone. After adding the file, import the catalog again: photos with nothing else imported pick the curve up; photos that got \
             other Capture One settings keep theirs. To give them the curve, import into a new library with the file in place",
            if n == 1 { "" } else { "s" },
            named.join(", ")
        ));
    }
    if capture_one_shared_originals > 0 {
        warnings.push(format!(
            "Capture One: {capture_one_shared_originals} catalog image(s) point to the same original as an earlier image and were put on its record; the record keeps the settings of the last image that points to it"
        ));
    }
    if capture_one_not_raw > 0 {
        warnings.push(format!(
            "Capture One base curve: {capture_one_not_raw} photo(s) have a film curve but were not set up as raws (a file the app can't develop \
             yet, or one that couldn't be read); no curve or colour was set for them"
        ));
    }
    // (a Capture One catalog has no usable edit time for an image: its photos with settings are dated at the import and the line would
    // only repeat that for nearly every photo)
    if let Some(first) = untimed.first().filter(|_| !is_capture_one) {
        let named: Vec<String> = untimed.iter().take(LEFT_OUT_NAMED).map(i64::to_string).collect();
        let more = untimed.len() - named.len();
        let more = if more > 0 { format!(" and {more} more") } else { String::new() };
        let which = if untimed.len() == 1 { format!("image {first}") } else { format!("images {}{more}", named.join(", ")) };
        warnings.push(format!(
            "{which}: Lightroom's last edit time is missing or not a date; photos with develop settings are dated at the import, the others keep any edit date they already had"
        ));
    }
    photos_span.set("done", lcc_diag::Val::U64(photos_total));
    photos_span.finish(lcc_diag::Outcome::Ok);
    let collections_span = lcc_diag::span(lcc_diag::Subsystem::Commit, "apply_collections", lcc_diag::Class::Top, &[]);
    let rows = first_of_each_collection(&data, &mut warnings);
    let mut albums = HashMap::new();
    // Two collections never share an album. An index that names one album for two gives the second a new one; the
    // counter saturates, so a damaged one hands out an id that's taken, and that stops the import instead.
    let mut assigned = HashSet::new();
    for &collection in &rows {
        if number(collection, "systemOnly") != 0 {
            continue;
        }
        let collection_key = format!("{}:{}", key(&data.source), number(collection, "id_local"));
        let indexed = index
            .collections
            .get(&collection_key)
            .copied()
            .map(lcc_catalog::AlbumId)
            .filter(|id| s.catalog.album(*id).is_some() && !assigned.contains(id));
        let id = match indexed {
            Some(id) => id,
            None => {
                let id = s.catalog.alloc_album_id();
                if s.catalog.album(id).is_some() || assigned.contains(&id) {
                    return Err(error(format!(
                        "collection “{}”: the library has no unused album id left for it (its album numbering is exhausted or damaged)",
                        text(collection, "name")
                    )));
                }
                id
            }
        };
        assigned.insert(id);
        index.collections.insert(collection_key, id.0);
        albums.insert(number(collection, "id_local"), id);
    }
    let parents: HashMap<_, _> = rows.iter().map(|r| (number(r, "id_local"), number(r, "parent"))).collect();
    let collections: HashMap<_, _> = rows.iter().map(|r| (number(r, "id_local"), *r)).collect();
    // Collections whose albums are folders: a collection set, or an earlier import's album when it is a folder.
    let sets: HashSet<i64> = albums
        .iter()
        .filter(|(lr, id)| match s.catalog.album(**id) {
            Some(album) => album.folder,
            None => collections.get(*lr).is_some_and(|r| is_collection_set(r)),
        })
        .map(|(lr, _)| *lr)
        .collect();
    let mut added_folders = HashSet::new();
    let mut grouped_members: HashMap<i64, Vec<&Row>> = HashMap::new();
    // read strictly: a NULL, text or fractional `collection` names no collection, not collection 0 (or 1 for 1.5)
    for member in &data.members {
        if let Some(collection) = id_of(member, "collection") {
            grouped_members.entry(collection).or_default().push(member);
        }
    }
    match data.members.iter().filter(|m| id_of(m, "collection").is_none()).count() {
        0 => {}
        1 => warnings.push("AgLibraryCollectionImage: 1 record added to no album; its collection is not a collection id".into()),
        n => warnings.push(format!("AgLibraryCollectionImage: {n} records added to no album; their collection is not a collection id")),
    }
    for members in grouped_members.values_mut() {
        members.sort_by(|a, b| text(a, "positionInCollection").cmp(text(b, "positionInCollection")));
    }
    let smart_content: HashMap<i64, &str> = data
        .collection_content
        .iter()
        .filter(|r| text(r, "owningModule") == "ag.library.smart_collection")
        .map(|r| (number(r, "collection"), text(r, "content")))
        .collect();
    let print_content: HashMap<i64, &str> = data
        .collection_content
        .iter()
        .filter(|r| text(r, "owningModule") == "com.adobe.ag.print")
        .map(|r| (number(r, "collection"), text(r, "content")))
        .collect();
    let mut saved_prints = 0usize;
    // a saved print's layout as a Saved Print, or why it stays a plain collection (the original is in the archive)
    let mut print_layout = |collection: &Row, name: &str, members: &[PhotoId], warnings: &mut Vec<String>| {
        let found = print_content.get(&number(collection, "id_local")).ok_or_else(|| "the catalog has no layout for it".to_string());
        match found.and_then(|c| crate::lightroom_print::saved_print(c, &|image| ids.get(&image).copied(), members)) {
            Ok(print) => {
                saved_prints += 1;
                warnings.extend(print.notes.into_iter().map(|n| format!("{name}: saved print: {n}")));
                Some(lcc_catalog::Creation { kind: "print".into(), document: print.document })
            }
            Err(why) => {
                warnings.push(format!("{name}: its print layout isn't imported: {why}; imported as a plain collection (layout kept in archive)"));
                None
            }
        }
    };
    // Lightroom's Collection rule matches ordinary collections only: never a set, nor a smart collection (so a smart
    // collection never matches itself, nor one whose rules match it back).
    let named_collections: Vec<(&str, lcc_catalog::AlbumId)> = data
        .collections
        .iter()
        .filter(|r| !is_collection_set(r) && !is_smart_collection(r))
        .filter_map(|r| Some((text(r, "name"), albums.get(&number(r, "id_local")).copied()?)))
        .collect();
    let (mut smart_albums, mut static_smart, mut smart_kept) = (0usize, 0usize, 0usize);
    // the albums each smart album added in this batch tests, which the library doesn't know yet
    let mut queued_smart: HashMap<lcc_catalog::AlbumId, Vec<lcc_catalog::AlbumId>> = HashMap::new();
    let mut ordered = rows.clone();
    ordered.sort_by_key(|r| {
        let mut depth = 0;
        let mut at = number(r, "parent");
        while at != 0 && depth < 64 {
            depth += 1;
            at = parents.get(&at).copied().unwrap_or(0);
        }
        depth
    });
    for collection in ordered {
        let Some(id) = albums.get(&number(collection, "id_local")).copied() else { continue };
        let mut album = Album::new(id, text(collection, "name"));
        album.folder = is_collection_set(collection);
        let is_smart = is_smart_collection(collection);
        let rules = if is_smart {
            Some(match smart_content.get(&number(collection, "id_local")) {
                Some(c) => crate::lightroom_smart::smart_rules(c, &named_collections),
                None => Err("smart rules missing".into()),
            })
        } else {
            None
        };
        let members: Vec<PhotoId> =
            grouped_members.get(&number(collection, "id_local")).into_iter().flatten().filter_map(|r| ids.get(&image_of(r)?).copied()).collect();
        // Reimport branches on the existing album's kind: its name/hierarchy and (for a smart album)
        // its possibly user-edited rules are kept; a regular album only gains new members.
        let existing = s.catalog.album(id).map(|a| (a.folder, a.is_smart(), a.photos.clone()));
        // an earlier import's plain album of a saved print gains its layout; one that has a layout keeps it
        let gains_layout = is_saved_print(collection) && s.catalog.album(id).is_some_and(|a| !a.folder && !a.is_smart() && a.creation.is_none());
        match existing {
            Some((true, _, _)) => {}
            Some((false, true, _)) => {
                if is_smart {
                    smart_albums += 1;
                    smart_kept += 1;
                }
            }
            Some((false, false, old)) => {
                if let Some(rules) = &rules {
                    static_smart += 1;
                    match rules {
                        Ok(_) => warnings.push(format!(
                            "{}: an earlier import created a static album; it stays static (delete it and reimport to get a smart album)",
                            album.name
                        )),
                        Err(why) => warnings.push(format!("{}: {why}; imported current membership (rules kept in archive)", album.name)),
                    }
                }
                let mut photos = old;
                let mut seen: HashSet<_> = photos.iter().copied().collect();
                for photo in members {
                    if seen.insert(photo) {
                        photos.push(photo);
                    }
                }
                if gains_layout && let Some(creation) = print_layout(collection, &album.name, &photos, &mut warnings) {
                    ops.push(Op::SetAlbumCreation { id, creation: Some(creation) });
                }
                ops.push(Op::SetAlbumPhotos { id, photos });
            }
            None => {
                // `Catalog::apply_new` refuses an album that would include itself, and that would roll back the whole
                // batch: such a collection keeps its current membership instead. The rules test ordinary collections
                // only, so only a library album that already tests this new id (a damaged library) can close a loop.
                let rules = rules.map(|r| {
                    r.and_then(|rules| {
                        let tested = rules.albums_tested();
                        if leads_to(s, &queued_smart, tested.clone(), id) {
                            Err("its rules would make it include itself through the albums they test".into())
                        } else {
                            queued_smart.insert(id, tested);
                            Ok(rules)
                        }
                    })
                });
                match rules {
                    Some(Ok(rules)) => {
                        album.smart = Some(Box::new(lcc_catalog::Filter { rule_set: Some(rules), ..Default::default() }));
                        smart_albums += 1;
                    }
                    Some(Err(why)) => {
                        warnings.push(format!("{}: {why}; imported current membership (rules kept in archive)", album.name));
                        static_smart += 1;
                    }
                    None => {}
                }
                if !album.folder && !album.is_smart() {
                    album.photos = members;
                    if is_saved_print(collection) {
                        album.creation = print_layout(collection, &album.name, &album.photos, &mut warnings);
                    }
                }
                let (set, moved) = collection_parent(collection, &collections, &sets);
                album.parent = set.and_then(|set| albums.get(&set).copied());
                // `AddAlbum` rejects a parent that isn't a folder yet, and that would roll back the whole batch: every
                // album and every catalog-only photo. `collection_parent` already prevents it; this keeps a bug there
                // (or a cycle `validate` missed) from doing so.
                if let Some(parent) = album.parent
                    && !added_folders.contains(&parent)
                    && !s.catalog.album(parent).is_some_and(|a| a.folder)
                {
                    album.parent = None;
                    warnings.push(format!(
                        "{}: its collection set could not be created first; imported at the top level ({source_name} collection {})",
                        album.name,
                        number(collection, "id_local")
                    ));
                } else if moved {
                    let lr_parent = number(collection, "parent");
                    let why = match collections.get(&lr_parent) {
                        None => "its parent collection isn't in the catalog".to_string(),
                        Some(r) => match albums.get(&lr_parent).and_then(|id| s.catalog.album(*id)) {
                            // a set imported earlier whose album is no longer a folder
                            Some(a) if is_collection_set(r) => {
                                format!("its collection set “{}” is the album “{}” in this library, which isn't a folder", text(r, "name"), a.name)
                            }
                            _ => format!("Lightroom keeps it inside “{}”, which isn't a collection set", text(r, "name")),
                        },
                    };
                    // the set's name in this library: the user may have renamed it since an earlier import
                    let to = match (album.parent.and_then(|id| s.catalog.album(id)), set.and_then(|set| collections.get(&set))) {
                        (Some(a), _) => format!("into “{}”", a.name),
                        (None, Some(r)) => format!("into “{}”", text(r, "name")),
                        (None, None) => "at the top level".to_string(),
                    };
                    // the Lightroom id tells apart collections that share a name (#2165)
                    warnings.push(format!("{}: {why}; imported {to} ({source_name} collection {})", album.name, number(collection, "id_local")));
                }
                if album.folder {
                    added_folders.insert(id);
                }
                ops.push(Op::AddAlbum { album });
            }
        }
    }
    let stacks = stack_ops(s, &data, &ids, &mut ops, &mut warnings);
    if !ops.is_empty() {
        s.commit(step, Op::Batch { ops })?;
    }
    s.merge_undo(s.undo.len().saturating_sub(undo0), step);
    collections_span.finish(lcc_diag::Outcome::Ok);
    // The file step stamped each photo as its file and sidecar gave it; the catalog's values are over that now.
    // Compare them: in step where they agree, a conflict where the sidecar says something else (Lightroom's "metadata
    // was changed externally"), never "changed in the catalog" for every photo (issue #1312).
    let disagree = s.stamp_against_sidecars(sidecars_read);
    if disagree > 0 {
        let (whose, say, marked) = if disagree == 1 { ("photo's XMP sidecar", "says", "it is") } else { ("photos' XMP sidecars", "say", "they are") };
        warnings.push(format!(
            "{disagree} {whose} {say} something other than the catalog (changed by another app?): the catalog's values were \
             imported and {marked} marked with a metadata conflict. Read Metadata from File takes the sidecar's values, Save \
             Metadata to File writes the catalog's"
        ));
    }
    Ok(AppliedImport {
        report: json!({"source":data.source,"sidecarsDisagree":disagree,"photos":ids.len(),"imported":imported,"library":s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.to_string_lossy()),"collections":albums.len(),"smartAlbums":smart_albums,"smartAsStatic":static_smart,"smartKept":smart_kept,"savedPrints":saved_prints,"stacks":stacks,"historySteps":history_imported,"snapshots":snapshots_imported,"preservedExistingEdits":preserved,"missing":missing,"failed":files.failed,"warnings":warnings,"settingsWarnings":settings_warnings,"skipped":data.skipped,"unmapped":unmapped,"archive":archive_path,"mapping":ids}),
        index: index.clone(),
    })
}

/// The camera and lens a catalog row names (`cameraMake`, `cameraModel`, `lens`: the Capture One
/// read has them; Lightroom's rows don't), for what the photo's file didn't give: an offline
/// original is never read, a file that was read keeps its own.
fn fill_camera(m: &mut lcc_catalog::Meta, row: &Row) {
    let mut filled = false;
    for (key, field) in [("cameraMake", &mut m.camera_make), ("cameraModel", &mut m.camera_model), ("lens", &mut m.lens)] {
        let value = text(row, key).trim();
        if field.is_empty() && !value.is_empty() {
            *field = value.to_string();
            filled |= key != "lens";
        }
    }
    if filled && m.camera.is_empty() {
        m.camera = lcc_catalog::camera_label(&m.camera_make, &m.camera_model);
    }
}

/// Whether albums `from` test album `to`, directly or through the smart albums they test: those of the library, and
/// `queued`, the smart albums this import adds (each with the albums it tests). Loops already there end the search.
fn leads_to(
    s: &crate::Session,
    queued: &HashMap<lcc_catalog::AlbumId, Vec<lcc_catalog::AlbumId>>,
    from: Vec<lcc_catalog::AlbumId>,
    to: lcc_catalog::AlbumId,
) -> bool {
    let mut seen = HashSet::new();
    let mut next = from;
    while let Some(a) = next.pop() {
        if a == to {
            return true;
        }
        if !seen.insert(a) {
            continue;
        }
        match queued.get(&a) {
            Some(tested) => next.extend(tested.iter().copied()),
            None => next.extend(s.catalog.album(a).and_then(|al| al.smart.as_deref()).map(lcc_catalog::Filter::albums_tested).unwrap_or_default()),
        }
    }
    false
}

/// Lightroom folder stacks → stacks, top (position 1) first. Photos already stacked in the library
/// keep their stack; a stack that would have fewer than two photos is skipped. A row whose stack is
/// not a whole number names no stack: read as 0, rows with a missing or NULL stack would all join
/// one stack of unrelated photos.
fn stack_ops(s: &mut crate::Session, data: &CatalogImport, ids: &HashMap<i64, PhotoId>, ops: &mut Vec<Op>, warnings: &mut Vec<String>) -> usize {
    let mut groups: BTreeMap<i64, Vec<(f64, PhotoId, bool)>> = BTreeMap::new();
    let mut unstacked = 0usize;
    for r in &data.stacks {
        let Some(photo) = image_of(r).and_then(|image| ids.get(&image).copied()) else { continue };
        let Some(stack) = id_of(r, "stack") else {
            unstacked += 1;
            continue;
        };
        let position = r.get("position").and_then(Value::as_f64).filter(|p| p.is_finite()).unwrap_or(f64::MAX);
        groups.entry(stack).or_default().push((position, photo, number(r, "collapsed") != 0));
    }
    match unstacked {
        0 => {}
        1 => warnings.push("AgLibraryFolderStackImage: 1 record skipped; its stack is not a stack id".into()),
        n => warnings.push(format!("AgLibraryFolderStackImage: {n} records skipped; their stack is not a stack id")),
    }
    let mut taken: HashSet<PhotoId> = HashSet::new();
    let mut made = 0;
    for (stack, mut members) in groups {
        members.sort_by(|a, b| a.0.total_cmp(&b.0));
        let collapsed = members.iter().any(|m| m.2);
        let stacked = members.iter().any(|m| s.catalog.stack_of(m.1).is_some());
        let photos: Vec<PhotoId> = members.into_iter().map(|m| m.1).filter(|p| s.catalog.stack_of(*p).is_none() && taken.insert(*p)).collect();
        if stacked && photos.len() < 2 {
            continue; // already stacked by an earlier import
        }
        if photos.len() < 2 {
            warnings.push(format!("stack {stack}: fewer than two photos left to stack; skipped"));
            continue;
        }
        let id = s.catalog.alloc_stack_id();
        ops.push(Op::AddStack { stack: lcc_catalog::Stack { id, photos, collapsed } });
        made += 1;
    }
    made
}

/// The collection set a Lightroom collection's album goes into (`None`: the top level), and whether that isn't its
/// Lightroom parent. An imported album nests only in a folder, but Lightroom also keeps a print, book, slideshow or
/// web gallery (or, in an odd catalog, a collection) inside a plain or smart collection, and a parent can be
/// system-only (not imported) or gone from the catalog. Such an album joins the nearest collection set above it.
fn collection_parent(collection: &Row, collections: &HashMap<i64, &Row>, sets: &HashSet<i64>) -> (Option<i64>, bool) {
    let mut at = number(collection, "parent");
    let mut seen = HashSet::from([number(collection, "id_local")]);
    while at != 0 && !sets.contains(&at) {
        // `validate` rejects cycles and deep chains; stop at the top level if one got here anyway.
        if seen.len() > 64 || !seen.insert(at) {
            return (None, true);
        }
        at = collections.get(&at).map_or(0, |r| number(r, "parent"));
    }
    ((at != 0).then_some(at), at != number(collection, "parent"))
}

/// Keyword `tag`'s path (`Travel|Goa`) from Lightroom's keyword rows (by `id_local`), each level as the app keeps a
/// typed keyword: trimmed, empty ones dropped. A tree that loops, or is deeper than the app keeps (every ancestor
/// visited counts, named or not), is cut there with a warning rather than the whole import refused (issue #1591,
/// entry 7): a loop keeps the levels up to where it closes, a deep one its nearest levels.
fn keyword_path(tag: i64, keyword_rows: &HashMap<i64, Row>, warnings: &mut Vec<String>) -> Option<String> {
    let max = lcc_catalog::keywords::MAX_TREE_LEVELS;
    let mut parts = Vec::new();
    let mut at = tag;
    let mut seen = HashSet::new();
    while at != 0 {
        if !seen.insert(at) {
            warnings.push(format!("keyword {tag}: its parents loop back to keyword {at}; imported from there down"));
            break;
        }
        if seen.len() > max {
            warnings.push(format!("keyword {tag}: more than {max} levels deep; imported with its nearest {max} levels"));
            break;
        }
        let Some(k) = keyword_rows.get(&at) else { break };
        let name = text(k, "name").trim();
        if !name.is_empty() {
            parts.push(name.to_string());
        }
        at = number(k, "parent");
    }
    parts.reverse();
    Some(lcc_catalog::keywords::clean(&parts.join("|"))).filter(|p| !p.is_empty())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A catalog's camera and lens fill only what the file left empty, and a Lightroom row (which
    /// names none) changes nothing.
    #[test]
    fn a_catalogs_camera_fills_only_what_the_file_left_empty() {
        let row: Row = serde_json::from_value(json!({"cameraMake": "EXAMPLE CORP", "cameraModel": " EXAMPLE X1 ", "lens": "EXAMPLE 50mm"})).unwrap();
        let mut offline = lcc_catalog::Meta::default();
        fill_camera(&mut offline, &row);
        assert_eq!(
            (offline.camera_make.as_str(), offline.camera_model.as_str(), offline.lens.as_str()),
            ("EXAMPLE CORP", "EXAMPLE X1", "EXAMPLE 50mm")
        );
        assert_eq!(offline.camera, lcc_catalog::camera_label("EXAMPLE CORP", "EXAMPLE X1"));
        let mut read = lcc_catalog::Meta {
            camera: "OTHER OT-2".into(),
            camera_make: "OTHER".into(),
            camera_model: "OT-2".into(),
            lens: "Other 35mm".into(),
            ..Default::default()
        };
        let before = read.clone();
        fill_camera(&mut read, &row);
        assert_eq!(read, before, "the file's own camera wins");
        let mut lightroom = lcc_catalog::Meta::default();
        fill_camera(&mut lightroom, &Row::new());
        assert_eq!(lightroom, lcc_catalog::Meta::default());
    }
    use lcc_geom::CropGeometry;

    static CANCEL_DURING_PAGE_TEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static HIGH_PAGE_READS_TEST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    fn cancel_after_keyword_root_page(page_id: u32) {
        use std::sync::atomic::Ordering;
        if (262_157..=262_159).contains(&page_id) {
            HIGH_PAGE_READS_TEST.fetch_add(1, Ordering::Relaxed);
            if page_id == 262_159 {
                CANCEL_DURING_PAGE_TEST.store(true, Ordering::Relaxed);
            }
        }
    }

    fn row(v: Value) -> Row {
        serde_json::from_value(v).unwrap()
    }

    /// A reference names a record only by a whole number: never record 0 for a missing, NULL or text value, nor
    /// record 1 for 1.5, nor a saturated id for a value past the `i64` range.
    #[test]
    fn a_reference_names_a_record_only_by_a_whole_number() {
        let r = row(json!({
            "int": 7, "zero": 0, "negative": -3, "real": 7.0, "fraction": 7.5, "text": "7", "null": null,
            "past_f64": 9_007_199_254_740_993_i64, "edge": 9_223_372_036_854_775_808.0, "too_big": 1e19, "too_small": -1e19
        }));
        for (key, want) in [
            ("int", Some(7)),
            ("zero", Some(0)),
            ("negative", Some(-3)),
            ("real", Some(7)),
            ("fraction", None),
            ("text", None),
            ("null", None),
            ("missing", None),
            ("past_f64", Some(number(&r, "past_f64"))),
            ("edge", None),
            ("too_big", None),
            ("too_small", None),
        ] {
            assert_eq!(id_of(&r, key), want, "{key}");
        }
    }
    fn sample() -> CatalogImport {
        let mut photo = CatalogPhoto {
            source_id: 1,
            uuid: "test-master".into(),
            path: "/missing/test.ARW".into(),
            image: row(json!({"id_local":1,"rating":5,"pick":1,"fileFormat":"ARW","fileWidth":20,"fileHeight":10,"touchTime":814_504_925.0})),
            settings: "s = { Exposure2012 = 1.25, Contrast2012 = 17, CameraProfile = \"Example\" }".into(),
            xmp: String::new(),
            keywords: vec!["Travel|Goa".into()],
            history: vec![row(json!({"text":"s = { Exposure2012 = 0.5 }"}))],
            snapshots: Vec::new(),
            caption: String::new(),
            rights: CatalogRights::default(),
            original: Original::Local,
            as_shot_white: None,
            capture_one: None,
        };
        let mut copy = photo.clone();
        copy.source_id = 2;
        copy.uuid = "test-copy".into();
        copy.image = row(json!({"id_local":2,"masterImage":1,"copyName":"Mono","rating":2,"pick":-1,"touchTime":814_504_925.0}));
        copy.settings = "s = { ConvertToGrayscale = true, Exposure2012 = -0.5 }".into();
        photo.image.insert("captureTime".into(), json!("2024-01-16T12:34:56"));
        CatalogImport {
            source: "test.lrcat".into(),
            photos: vec![copy, photo],
            collections: vec![
                row(json!({"id_local":9,"name":"Travel","creationId":"collection.group"})),
                row(json!({"id_local":10,"parent":9,"name":"Keepers","creationId":"collection"})),
            ],
            members: vec![
                row(json!({"collection":10,"image":2,"positionInCollection":"a"})),
                row(json!({"collection":10,"image":1,"positionInCollection":"b"})),
            ],
            collection_content: Vec::new(),
            stacks: Vec::new(),
            warnings: Vec::new(),
            skipped: Vec::new(),
        }
    }
    /// Every flat `crs:` develop field named in Adobe's public Camera Raw XMP documentation (no
    /// structured fields: masks, spots, curves and looks have their own tests). Coverage report:
    /// the ones a catalog import maps, and the ones it drops because the app has no equivalent.
    const PUBLIC_CRS_FIELDS: &[&str] = &[
        "Exposure2012",
        "Contrast2012",
        "Highlights2012",
        "Shadows2012",
        "Whites2012",
        "Blacks2012",
        "Texture",
        "Clarity2012",
        "Dehaze",
        "Vibrance",
        "Saturation",
        "WhiteBalance",
        "Temperature",
        "Tint",
        "IncrementalTemperature",
        "IncrementalTint",
        "ConvertToGrayscale",
        "HDREditMode",
        "SDRBrightness",
        "SDRContrast",
        "SDRHighlights",
        "SDRShadows",
        "SDRWhites",
        "SDRClarity",
        "SDRBlend",
        "HDRMaxValue",
        "ParametricShadows",
        "ParametricDarks",
        "ParametricLights",
        "ParametricHighlights",
        "ParametricShadowSplit",
        "ParametricMidtoneSplit",
        "ParametricHighlightSplit",
        "CurveRefineSaturation",
        "HueAdjustmentRed",
        "SaturationAdjustmentOrange",
        "LuminanceAdjustmentBlue",
        "GrayMixerMagenta",
        "SplitToningShadowHue",
        "SplitToningShadowSaturation",
        "SplitToningHighlightHue",
        "SplitToningHighlightSaturation",
        "SplitToningBalance",
        "ColorGradeShadowLum",
        "ColorGradeHighlightLum",
        "ColorGradeMidtoneHue",
        "ColorGradeMidtoneSat",
        "ColorGradeMidtoneLum",
        "ColorGradeGlobalHue",
        "ColorGradeGlobalSat",
        "ColorGradeGlobalLum",
        "ColorGradeBlending",
        "Sharpness",
        "SharpenRadius",
        "SharpenDetail",
        "SharpenEdgeMasking",
        "LuminanceSmoothing",
        "LuminanceNoiseReductionDetail",
        "LuminanceNoiseReductionContrast",
        "ColorNoiseReduction",
        "ColorNoiseReductionDetail",
        "ColorNoiseReductionSmoothness",
        "PostCropVignetteAmount",
        "PostCropVignetteMidpoint",
        "PostCropVignetteRoundness",
        "PostCropVignetteFeather",
        "PostCropVignetteHighlightContrast",
        "PostCropVignetteStyle",
        "GrainAmount",
        "GrainSize",
        "GrainFrequency",
        "GrainSeed",
        "LensProfileEnable",
        "LensProfileDistortionScale",
        "LensProfileVignettingScale",
        "AutoLateralCA",
        "ChromaticAberrationR",
        "ChromaticAberrationB",
        "LensManualDistortionAmount",
        "VignetteAmount",
        "VignetteMidpoint",
        "DefringePurpleAmount",
        "DefringePurpleHueLo",
        "DefringePurpleHueHi",
        "DefringeGreenAmount",
        "DefringeGreenHueLo",
        "DefringeGreenHueHi",
        "Defringe",
        "ShadowTint",
        "RedHue",
        "RedSaturation",
        "GreenHue",
        "GreenSaturation",
        "BlueHue",
        "BlueSaturation",
        "PerspectiveVertical",
        "PerspectiveHorizontal",
        "PerspectiveRotate",
        "PerspectiveScale",
        "PerspectiveAspect",
        "PerspectiveX",
        "PerspectiveY",
        "PerspectiveUpright",
        "UprightFocalLength35mm",
        "UprightCenterMode",
        "UprightPreview",
        "CropLeft",
        "CropTop",
        "CropRight",
        "CropBottom",
        "CropAngle",
        "AutoWhiteVersion",
        "LensProfileSetup",
    ];

    #[test]
    fn develop_field_coverage_over_public_crs_fields() {
        let value = |k: &str| match k {
            "CropLeft" | "CropTop" => "0.1",
            "CropRight" | "CropBottom" => "0.9",
            _ => "10",
        };
        let body: Vec<String> = PUBLIC_CRS_FIELDS.iter().map(|k| format!("{k} = {}", value(k))).collect();
        let settings = format!("s = {{ {} }}", body.join(", "));
        let (_, mut dropped) = mapped_settings(&settings, crate::crs::Target::RawAbsolute, 1.5, Orientation::Normal, 1.5).unwrap();
        dropped.sort();
        let mapped = PUBLIC_CRS_FIELDS.len() - dropped.len();
        eprintln!("crs coverage: {mapped} of {} public fields map; dropped: {dropped:?}", PUBLIC_CRS_FIELDS.len());
        // No equivalent in the app: Lightroom's tool bookkeeping (auto white version is quiet since upstream #4747;
        // Upright's preview, centre mode and focal length: ours computes its own) and the pre-2012
        // single Defringe switch. Reported as unmapped and kept in the archive. (Lens profile setup
        // is bookkeeping the import ignores, `crs::IGNORED`: not reported.)
        let expected = ["Defringe", "UprightCenterMode", "UprightFocalLength35mm", "UprightPreview"];
        assert_eq!(dropped, expected, "{mapped} mapped");
    }

    #[test]
    fn lightroom_snapshots_become_versions() {
        let mut s = crate::Session::new();
        let mut data = sample();
        data.photos[1].snapshots = vec![
            row(json!({"id_local":8,"name":"Bright","text":"s = { Exposure2012 = 2 }"})),
            row(json!({"id_local":5,"name":"","text":"s = { Contrast2012 = 30 }"})),
            row(json!({"id_local":9,"name":"Bad","text":"nope {"})),
            row(json!({"id_local":10,"name":"Empty"})),
        ];
        let r = apply(&mut s, data, false).unwrap();
        let master = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
        let names: Vec<_> = master.versions.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["Lightroom snapshot", "Bright"]);
        assert_eq!(master.versions[0].settings.light.contrast, 30.0);
        assert_eq!(master.versions[1].settings.light.exposure, 2.0);
        assert!(r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("2 Lightroom snapshot")));
        assert_eq!(r["snapshots"], 2);
    }

    #[test]
    fn lightroom_history_steps_become_history_in_order() {
        let mut s = crate::Session::new();
        let mut data = sample();
        data.photos[1].history = vec![
            row(
                json!({"id_local":3,"name":"Contrast","dateCreated":20.0,"text":"s = { Exposure2012 = 1.25, Contrast2012 = 17, CameraProfile = \"Example\" }"}),
            ),
            row(json!({"id_local":2,"name":"Exposure","dateCreated":10.0,"text":"s = { Exposure2012 = 1.25 }"})),
            row(json!({"id_local":4,"name":"Broken","dateCreated":15.0,"text":"not lua {"})),
        ];
        let r = apply(&mut s, data, false).unwrap();
        let master = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
        let labels: Vec<_> = master.history.iter().map(|h| h.label.as_str()).collect();
        // the newest step matches the current settings: no extra entry
        assert_eq!(labels, ["Exposure", "Contrast"]);
        assert_eq!(master.history[0].settings.light.exposure, 1.25);
        assert_eq!(master.history[0].settings.light.contrast, 0.0);
        assert_eq!(*master.history[1].settings, *master.develop);
        assert!(r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("1 Lightroom history step")));
        assert_eq!(r["historySteps"], 4, "2 master steps + the copy's 1 step and its final state");
    }

    /// The history steps of a catalog file written with `steps`, read with a settings budget of 1 MiB.
    fn steps_within_one_mib(tag: &str, steps: Vec<Vec<crate::lightroom_fixture::Field>>) -> (Vec<Row>, Vec<String>) {
        use crate::lightroom_fixture::{self as fixture, Table};
        let dir = fixture::dir(tag);
        let catalog = dir.join("test.lrcat");
        fixture::write(&catalog, &[Table { name: "Adobe_libraryImageDevelopHistoryStep", columns: fixture::HISTORY_COLUMNS, rows: steps }]);
        let reader = Reader::new(Database::open_with_wal(std::fs::read(&catalog).unwrap(), &[]).unwrap(), 0);
        let _ = std::fs::remove_dir_all(dir);
        let mut warnings = Vec::new();
        let grouped = reader.grouped_within("Adobe_libraryImageDevelopHistoryStep", 1 << 20, &mut warnings, &AtomicBool::new(false)).unwrap();
        let mut rows: Vec<Row> = grouped.into_values().flatten().collect();
        rows.sort_by_key(|r| number(r, "id_local"));
        (rows, warnings)
    }

    /// A catalog whose settings decode to more than the budget keeps every row, decodes the settings that fit, and
    /// says once how many it left out, instead of allocating whatever its BLOBs inflate to.
    #[test]
    fn settings_past_the_decode_budget_are_left_out_with_one_warning() {
        use crate::lightroom_fixture::{self as fixture, Field};
        let big = "x".repeat(512 << 10);
        let steps = (1..=4).map(|id| fixture::history_step(id, 1, id as f64, "Step", Field::Blob(fixture::compressed(&big)))).collect();
        let (rows, warnings) = steps_within_one_mib("history-budget", steps);
        assert_eq!(rows.len(), 4, "every step is still read");
        let kept: Vec<i64> = rows.iter().filter(|r| r.contains_key("text")).map(|r| number(r, "id_local")).collect();
        assert_eq!(kept, [3, 4], "the two newest steps within 1 MiB keep their settings");
        assert_eq!(
            warnings,
            [
                "2 history steps read without their settings: more than 1 MiB of settings in Adobe_libraryImageDevelopHistoryStep, so each photo kept its newest ones"
            ]
        );
    }

    /// A table past its budget is spent on every photo's newest settings first, not in table order (issue #1312): a
    /// photo whose steps come late in the table keeps its newest step even when earlier photos alone fill the budget.
    #[test]
    fn a_table_past_its_budget_keeps_every_photos_newest_settings() {
        use crate::lightroom_fixture::{self as fixture, Field};
        let big = "x".repeat(300 << 10);
        let blob = || Field::Blob(fixture::compressed(&big));
        // photo 1's four steps come first in the table; photos 2 and 3 have one step each, after them
        let mut steps: Vec<_> = (1..=4).map(|id| fixture::history_step(id, 1, id as f64, "Step", blob())).collect();
        steps.push(fixture::history_step(5, 2, 1.0, "Step", blob()));
        steps.push(fixture::history_step(6, 3, 1.0, "Step", blob()));
        let (rows, warnings) = steps_within_one_mib("history-budget-fair", steps);
        assert_eq!(rows.len(), 6, "every step is still read");
        let kept: Vec<i64> = rows.iter().filter(|r| r.contains_key("text")).map(|r| number(r, "id_local")).collect();
        assert_eq!(kept, [4, 5, 6], "each photo's newest step fits first; photo 1's older ones don't");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let base = Arc::new(lcc_develop::DevelopSettings::default());
        let per_photo = |image: i64| {
            let mine: Vec<Row> = rows.iter().filter(|r| image_of(r) == Some(image)).cloned().collect();
            history_steps(&mine, &base, &base, |_| Ok((json!({}), Vec::new()))).0.len()
        };
        assert_eq!((per_photo(1), per_photo(2), per_photo(3)), (1, 1, 1), "every photo gets its history");
    }

    /// The budget grows with the catalog and the machine, and never drops below what every catalog had before.
    #[test]
    fn the_settings_budget_follows_the_catalog_and_the_machine() {
        let gib = 1u64 << 30;
        assert_eq!(settings_budget(0, Some(64 * gib), None), MIN_DECODED_SETTINGS, "a tiny catalog keeps the old floor");
        assert_eq!(settings_budget(gib, Some(64 * gib), None), (16 * gib) as usize, "a quarter of 64 GB holds a 1 GB catalog's settings");
        assert_eq!(settings_budget(100 << 20, Some(64 * gib), None), (3200u64 << 20) as usize, "32 times a 100 MB catalog");
        assert_eq!(settings_budget(gib, Some(64 * gib), Some(2 * gib)), gib as usize, "half of what is free when that is less");
        assert_eq!(settings_budget(gib, None, None), gib as usize, "1 GiB when the machine doesn't say");
        assert_eq!(settings_budget(u64::MAX, Some(u64::MAX), Some(u64::MAX)), (u64::MAX / 4).min(usize::MAX as u64) as usize, "no overflow");
    }

    /// Rows read past the budget get no History entry or version, and aren't counted again in each image's "could not
    /// be read" warning: the table's one warning covers them.
    #[test]
    fn rows_past_the_decode_budget_are_not_counted_as_unreadable() {
        use crate::lightroom_fixture::{self as fixture, Field};
        let big = "x".repeat(512 << 10);
        let steps = (1..=4).map(|id| fixture::history_step(id, 1, id as f64, "Step", Field::Blob(fixture::compressed(&big)))).collect();
        let (rows, _) = steps_within_one_mib("history-budget-count", steps);
        let base = Arc::new(lcc_develop::DevelopSettings::default());
        let (history, skipped, _) = history_steps(&rows, &base, &base, |_| Ok((json!({}), Vec::new())));
        assert_eq!((history.len(), skipped), (2, 0), "the two steps within the budget import; the rest aren't unreadable");
        let (versions, skipped) = snapshot_versions(&rows, &base, "now", |_| Ok((json!({}), Vec::new())));
        assert_eq!((versions.len(), skipped), (2, 0), "the same for snapshots");
    }

    /// `n` readable history rows, oldest first, named `Step 0`..
    fn numbered_steps(n: usize) -> Vec<Row> {
        (0..n)
            .map(|i| {
                serde_json::from_value(json!({"id_local": i + 10, "name": format!("Step {i}"), "dateCreated": i as f64, "text": format!("step {i}")}))
                    .unwrap()
            })
            .collect()
    }

    /// History keeps the newest `HISTORY_LIMIT` entries and counts the ones it leaves out, so the import can say so
    /// (FX-17): at the limit nothing is left out, one past it leaves out exactly the oldest one.
    #[test]
    fn history_past_the_limit_is_counted_and_keeps_the_newest() {
        let limit = lcc_catalog::HISTORY_LIMIT;
        let base = Arc::new(lcc_develop::DevelopSettings::default());
        let same = |_: &str| Ok((json!({}), Vec::new()));
        for (rows, kept, left_out) in [(limit - 1, limit - 1, 0), (limit, limit, 0), (limit + 1, limit, 1), (limit + 50, limit, 50)] {
            let (steps, skipped, out) = history_steps(&numbered_steps(rows), &base, &base, same);
            assert_eq!((steps.len(), skipped, out), (kept, 0, left_out), "{rows} rows");
            assert_eq!(steps.first().map(|s| s.label.clone()), Some(format!("Step {left_out}")), "the oldest go first ({rows} rows)");
        }
        // the final "Lightroom catalog" entry takes a slot too, and is never the one left out
        let current = Arc::new(lcc_develop::apply_partial(&base, &json!({"light": {"exposure": 1.0}}), 1.0));
        let (steps, _, out) = history_steps(&numbered_steps(limit), &base, &current, same);
        assert_eq!((steps.len(), out), (limit, 1));
        assert_eq!(steps.last().map(|s| s.label.as_str()), Some("Lightroom catalog"));
    }

    /// A photo with more Lightroom steps than History keeps imports the newest ones and says how many oldest ones were
    /// left out; the report counts only what was kept. At exactly the limit nothing is left out or warned about (FX-17).
    /// (In memory: the SQLite fixture writes one page per table, too small for 250 steps.)
    #[test]
    fn history_past_the_limit_is_reported_when_imported() {
        let limit = lcc_catalog::HISTORY_LIMIT;
        for (older, left_out) in [(limit - 1, 0), (limit + 49, 50)] {
            let mut data = sample();
            data.photos.retain(|p| p.source_id == 1);
            let current = data.photos[0].settings.clone();
            let mut history: Vec<Row> = (0..older)
                .map(|i| row(json!({"id_local": i + 10, "name": format!("Step {i}"), "dateCreated": i as f64, "text": "s = { Exposure2012 = 0.5 }"})))
                .collect();
            history.push(row(json!({"id_local": 5000, "name": "Last", "dateCreated": 5000.0, "text": current})));
            data.photos[0].history = history;
            let mut s = crate::Session::new();
            let r = apply(&mut s, data, false).unwrap();
            let photo = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
            assert_eq!(photo.history.len(), limit, "{older} older steps: {r}");
            assert_eq!(photo.history.first().map(|h| h.label.clone()), Some(format!("Step {left_out}")), "the oldest go first");
            assert_eq!(photo.history.last().map(|h| h.label.as_str()), Some("Last"), "History still ends where the photo is");
            assert_eq!(r["historySteps"], json!(limit), "{r}");
            let warned: Vec<&str> = r["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|w| w.contains("left out")).collect();
            let expected = format!("image 1: History keeps the newest {limit} steps; the oldest {left_out} Lightroom step(s) were left out");
            assert_eq!(warned, if left_out == 0 { vec![] } else { vec![expected.as_str()] }, "{r}");
        }
    }

    /// A step or snapshot whose mapped settings the develop engine rejects is skipped and counted, not imported as a
    /// copy of the base settings (FX-27).
    #[test]
    fn a_step_or_snapshot_the_develop_engine_rejects_is_skipped_and_counted() {
        let base = Arc::new(lcc_develop::DevelopSettings::default());
        let map =
            |t: &str| Ok((if t == "step 1" { json!({"light": {"exposure": "bright"}}) } else { json!({"light": {"exposure": 0.5}}) }, Vec::new()));
        let rows = numbered_steps(3);
        let (steps, skipped, _) = history_steps(&rows, &base, &base, map);
        let labels: Vec<&str> = steps.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(skipped, 1);
        assert!(!labels.contains(&"Step 1"), "{labels:?}");
        assert!(steps.iter().filter(|s| s.label.starts_with("Step")).all(|s| s.settings.light.exposure == 0.5), "{labels:?}");
        let (versions, skipped) = snapshot_versions(&rows, &base, "now", map);
        assert_eq!((versions.len(), skipped), (2, 1));
    }

    /// The photo's own settings: a partial the develop engine rejects is an error naming why (so the import warns and
    /// leaves the photo unedited), like one that couldn't be mapped; a good one applies and keeps its unmapped keys.
    #[test]
    fn settings_the_develop_engine_rejects_are_an_error_not_an_unchanged_edit() {
        let base = Arc::new(lcc_develop::DevelopSettings::default());
        let rejected = apply_mapped(&base, Ok((json!({"light": {"exposure": "bright"}}), Vec::new())));
        assert!(rejected.as_ref().is_err_and(|e| e.contains("rejected")), "{rejected:?}");
        let unmapped = apply_mapped(&base, Err("no settings".into()));
        assert_eq!(unmapped.err().as_deref(), Some("no settings"));
        let (develop, unknown) = apply_mapped(&base, Ok((json!({"light": {"exposure": 0.5}}), vec!["Odd".into()]))).unwrap();
        assert_eq!((develop.light.exposure, unknown), (0.5, vec!["Odd".to_string()]));
    }

    /// A stream that inflates past the length its header declares is stopped there, not inflated up to 16 MiB first.
    #[test]
    fn a_stream_longer_than_its_declared_length_is_stopped_at_that_length() {
        let mut bytes = 10u32.to_be_bytes().to_vec();
        bytes.extend(miniz_oxide::deflate::compress_to_vec_zlib(&[b'x'; 1024], 6));
        assert_eq!(decode_compressed(&bytes, "settings"), Err("invalid compressed settings".to_string()));
        let mut exact = 1024u32.to_be_bytes().to_vec();
        exact.extend(miniz_oxide::deflate::compress_to_vec_zlib(&[b'x'; 1024], 6));
        assert_eq!(decode_compressed(&exact, "settings").map(|text| text.len()), Ok(1024), "exactly its length decodes");
    }

    /// Settings that fail to decode still cost their declared length, so a catalog of damaged rows can't make the
    /// reader inflate without bound: each pass inflates at most the budget, and each damaged step is named once.
    #[test]
    fn settings_that_fail_to_decode_still_count_against_the_budget() {
        use crate::lightroom_fixture::{self as fixture, Field};
        let mut damaged = (512u32 << 10).to_be_bytes().to_vec();
        damaged.extend([1, 2, 3]);
        let steps = (1..=4).map(|id| fixture::history_step(id, 1, id as f64, "Step", Field::Blob(damaged.clone()))).collect();
        let (rows, warnings) = steps_within_one_mib("history-budget-bad", steps);
        assert_eq!(rows.len(), 4, "every step is still read");
        assert_eq!(
            warnings,
            [
                "image 1: history step 1: invalid compressed settings",
                "image 1: history step 2: invalid compressed settings",
                "image 1: history step 3: invalid compressed settings",
                "image 1: history step 4: invalid compressed settings",
            ],
            "the two oldest are tried first in table order, then the two newest in the second pass"
        );
    }

    /// A crafted `.lrcat` that names a program as a photo's original gets no record for it, so
    /// Photo ▸ Edit In ▸ Open Original has nothing to hand the system opener (#2135). Its virtual
    /// copies go with it; the catalog's real photos still import.
    #[test]
    fn a_catalog_original_that_is_not_a_photo_file_is_not_imported() {
        let mut data = sample();
        let mut exe = data.photos[1].clone();
        exe.source_id = 3;
        exe.uuid = "payload".into();
        exe.path = "/Users/sky/Downloads/payload.exe".into();
        exe.image = row(json!({"id_local":3,"fileFormat":"ARW","fileWidth":20,"fileHeight":10}));
        let mut exe_copy = exe.clone();
        exe_copy.source_id = 4;
        exe_copy.uuid = "payload-copy".into();
        exe_copy.path = "/Users/sky/Downloads/payload.exe".into();
        exe_copy.image = row(json!({"id_local":4,"masterImage":3,"copyName":"Mono"}));
        // the copy comes before its master, as a catalog's table order may have it
        data.photos.insert(0, exe_copy);
        data.photos.push(exe);
        for bad in [r"C:\Users\sky\start.lnk", "/Applications/Evil.app", "/Users/sky/go.command", "/Users/sky/run.bat"] {
            let mut one = data.clone();
            one.photos.retain(|p| p.source_id < 3);
            let mut planted = one.photos[1].clone();
            planted.source_id = 5;
            planted.uuid = "planted".into();
            planted.path = bad.into();
            planted.image = row(json!({"id_local":5,"fileFormat":"ARW"}));
            one.photos.push(planted);
            let mut s = crate::Session::new();
            let r = apply(&mut s, one, false).unwrap();
            assert_eq!(r["photos"], 2, "{bad} is not catalogued: {r}");
            assert!(s.catalog.photos().all(|p| !matches!(&p.source, Source::File { path } if path == bad)), "{bad} became a library record");
        }
        let mut s = crate::Session::new();
        let r = apply(&mut s, data, false).unwrap();
        assert_eq!(r["photos"], 2, "only the real master and its copy: {r}");
        assert!(s.catalog.photos().all(|p| !matches!(&p.source, Source::File { path } if path.ends_with(".exe"))), "the program was catalogued");
        let warnings = r["warnings"].to_string();
        assert!(warnings.contains("payload.exe") && warnings.contains("file types the app reads"), "{warnings}");
        assert!(warnings.contains("image 4: not imported"), "the virtual copy of the refused original goes with it: {warnings}");
    }

    /// `sample()` (or its master alone) plus a photo `id` whose original is refused, and the
    /// import's report.
    fn import_with_refused(with_copy: bool, id: i64) -> (crate::Session, Value) {
        let mut data = sample();
        if !with_copy {
            data.photos.retain(|p| number(&p.image, "masterImage") == 0);
            data.members.retain(|m| number(m, "image") != 2);
        }
        let mut far = data.photos[data.photos.len() - 1].clone();
        far.source_id = id;
        far.uuid = format!("image-{id}");
        far.path = "//server/share/far.ARW".into();
        far.image = row(json!({"id_local": id, "fileFormat": "ARW"}));
        far.original = Original::Refused("it is on another computer".into());
        data.photos.push(far);
        let mut s = crate::Session::new();
        let r = apply(&mut s, data, false).unwrap_or_else(|e| panic!("with_copy {with_copy}, refused id {id}: {e:?}"));
        (s, r)
    }

    /// The sample's master (rating 5) has its catalog record, its virtual copy (rating 2) has one when
    /// `with_copy`, and no record is the refused photo's.
    fn assert_only_the_sample_imported(s: &crate::Session, r: &Value, with_copy: bool) {
        let mut mapped: Vec<_> = r["mapping"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
        mapped.sort();
        let kept: &[&str] = if with_copy { &["1", "2"] } else { &["1"] };
        assert_eq!(mapped, kept, "the sample's master (and its copy) are imported: {r}");
        assert_eq!(s.catalog.len(), kept.len(), "{r}");
        let master = s.catalog.photos().find(|p| p.copy_of.is_none()).unwrap_or_else(|| panic!("no master record: {r}"));
        assert!(matches!(&master.source, Source::File { path } if path == "/missing/test.ARW"), "{:?}", master.source);
        assert_eq!(master.rating, 5, "the master's catalog data arrived");
        let copies: Vec<_> = s.catalog.photos().filter(|p| p.copy_of == Some(master.id)).map(|p| (p.copy_name.clone(), p.rating)).collect();
        let expected = if with_copy { vec![(Some("Mono".to_string()), 2)] } else { Vec::new() };
        assert_eq!(copies, expected, "{r}");
        assert!(
            s.catalog.photos().all(|p| !matches!(&p.source, Source::File { path } if path.ends_with("far.ARW"))),
            "the refused photo became a record"
        );
    }

    /// A refused photo whose id reads as 0 (a malformed catalog) refuses only itself: `masterImage`
    /// is 0 for every master, so every master was skipped with it and got no catalog record.
    #[test]
    fn a_refused_photo_with_id_zero_refuses_only_itself() {
        let (s, r) = import_with_refused(false, 0);
        assert_only_the_sample_imported(&s, &r, false);
        assert!(r["missing"].as_array().is_some_and(|m| m.contains(&json!("//server/share/far.ARW"))), "the refused photo is listed as missing: {r}");
        // the same with a virtual copy: its master was skipped, so the copy failed the import with
        // "virtual copy 2: missing master"
        let (s, r) = import_with_refused(true, 0);
        assert_only_the_sample_imported(&s, &r, true);
    }

    /// A virtual copy of a refused original has no original of its own, so it is refused with it,
    /// even when the catalog gives the copy a path of its own that isn't refused.
    #[test]
    fn a_virtual_copy_of_a_refused_original_is_refused_with_it() {
        let mut data = sample();
        let mut far = data.photos[1].clone();
        far.source_id = 3;
        far.uuid = "image-3".into();
        far.path = "//server/share/far.ARW".into();
        far.image = row(json!({"id_local": 3, "fileFormat": "ARW"}));
        far.original = Original::Refused("it is on another computer".into());
        let mut far_copy = far.clone();
        far_copy.source_id = 4;
        far_copy.uuid = "image-4".into();
        far_copy.image = row(json!({"id_local": 4, "masterImage": 3, "copyName": "Far copy"}));
        far_copy.path = "/missing/far-copy.ARW".into();
        far_copy.original = Original::Local;
        // the copy comes before its master, as a catalog's table order may have it
        data.photos.insert(0, far_copy);
        data.photos.push(far);
        let mut s = crate::Session::new();
        let r = apply(&mut s, data, false).unwrap_or_else(|e| panic!("{e:?}"));
        assert_only_the_sample_imported(&s, &r, true);
        assert!(s.catalog.photos().all(|p| p.copy_name.as_deref() != Some("Far copy")), "the refused original's copy became a record: {r}");
    }

    /// A Lightroom virtual copy still starts from its master's record: what its own settings text doesn't say
    /// (here the master's Contrast), its edit history and its keywords come from the master, as before Capture One
    /// variants were given their own start.
    #[test]
    fn a_lightroom_virtual_copy_still_starts_from_its_master() {
        let mut s = crate::Session::new();
        apply(&mut s, sample(), false).unwrap();
        let master = s.catalog.photos().find(|p| p.copy_of.is_none()).unwrap().clone();
        let copy = s.catalog.photos().find(|p| p.copy_of == Some(master.id)).unwrap().clone();
        assert_eq!((master.develop.light.exposure, master.develop.light.contrast), (1.25, 17.0));
        assert_eq!(copy.develop.light.exposure, -0.5, "its own setting");
        assert_eq!(copy.develop.light.contrast, 17.0, "the master's, which the copy's settings don't mention");
        assert_eq!(copy.meta.keywords, master.meta.keywords);
        assert_eq!((master.rating, copy.rating), (5, 2), "each has its own rating");
    }

    #[test]
    fn offline_local_master_and_copy_join_library_with_one_undo_step() {
        let mut s = crate::Session::new();
        let data = sample();
        let master_id = s.catalog.alloc_photo_id();
        let mut master = Photo::new(master_id, Source::File { path: "/missing/test.ARW".into() }, "test.ARW", "ARW", 20, 10, "before");
        master.local = true;
        s.commit("Browse folder", Op::AddPhoto { photo: Box::new(master) }).unwrap();
        s.undo.clear();
        let before = s.catalog.photo(master_id).unwrap().clone();
        let mut index = ImportIndex::default();
        let missing_sources = [key("/missing/test.ARW")].into_iter().collect();
        let mut import = |s: &mut crate::Session| {
            let undo0 = s.undo.len();
            apply_prepared(
                s,
                data.clone(),
                ApplyPrepared {
                    update_existing: false,
                    files: Default::default(),
                    index: &mut index,
                    archive_path: None,
                    missing_sources: &missing_sources,
                    undo0,
                },
            )
            .unwrap()
            .report
        };
        let first = import(&mut s);
        assert_eq!(first["mapping"]["1"], master_id.0);
        assert_eq!(first["imported"], 2, "the promoted master and new copy both join All Photos");
        assert_eq!(first["missing"], json!(["/missing/test.ARW"]));
        assert_eq!(s.catalog.len(), 2);
        assert!(s.catalog.photos().all(|photo| !photo.local));
        assert_eq!(s.undo.len(), 1);
        let second = import(&mut s);
        assert_eq!(second["imported"], 0);
        assert_eq!(second["mapping"], first["mapping"]);
        s.undo_step().unwrap();
        s.undo_step().unwrap();
        assert_eq!(s.catalog.len(), 1);
        assert_eq!(s.catalog.photo(master_id), Some(&before));
        assert!(s.catalog.albums().next().is_none());
        let third = import(&mut s);
        assert_eq!(third["imported"], 2);
        assert!(s.catalog.photos().all(|photo| !photo.local));
    }

    #[test]
    fn a_catalog_committed_in_many_parts_is_still_one_undo_step() {
        let mut s = crate::Session::new();
        let mut data = sample();
        let master = data.photos.iter().find(|p| number(&p.image, "masterImage") == 0).unwrap().clone();
        data.photos.clear();
        for n in 1..=40_i64 {
            let mut p = master.clone();
            p.source_id = n;
            p.uuid = format!("test-{n}");
            p.path = format!("/missing/test-{n}.ARW");
            p.image.insert("id_local".into(), json!(n));
            data.photos.push(p);
        }
        // two Lightroom images of one file stay two photos, even when they land in different parts
        let mut twin = data.photos[0].clone();
        twin.source_id = 41;
        twin.uuid = "test-twin".into();
        twin.image.insert("id_local".into(), json!(41));
        data.photos.push(twin);
        data.members.clear();
        let r = apply(&mut s, data, false).unwrap();
        const { assert!(COMMIT_PART_OPS < 41, "the test must span several parts") };
        assert_eq!(r["imported"], 41);
        assert_eq!(s.catalog.photos().count(), 41);
        assert_eq!(s.undo.len(), 1, "every part folds into the import's one step");
        s.undo_step().unwrap();
        assert_eq!(s.catalog.photos().count(), 0, "one undo takes back every part");
        s.redo_step().unwrap();
        assert_eq!(s.catalog.photos().count(), 41);
    }

    /// Taking an import back after its parts were committed leaves the catalog as it was before it.
    #[test]
    fn a_failed_import_takes_back_the_parts_it_committed() {
        let mut s = crate::Session::new();
        let mut data = sample();
        data.members.clear();
        let undo0 = s.undo.len();
        apply(&mut s, data, false).unwrap();
        assert!(s.catalog.photos().count() > 0);
        crate::lightroom_job::undo_since(&mut s, undo0).unwrap();
        assert_eq!(s.catalog.photos().count(), 0);
        assert_eq!(s.catalog.albums().count(), 0);
        assert!(s.undo.is_empty() && s.redo.is_empty(), "nothing is left to redo either");
    }

    #[test]
    fn imports_copies_collections_ratings_and_mapped_edits_in_one_undo_step() {
        let mut s = crate::Session::new();
        let data = sample();
        let r = apply(&mut s, data.clone(), false).unwrap();
        assert_eq!(r["photos"], 2);
        assert_eq!(r["imported"], 2, "the offline master and virtual copy both count as added");
        assert_eq!(r["missing"].as_array().unwrap().len(), 1);
        let master = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
        assert_eq!(master.rating, 5);
        assert_eq!(master.flag, Flag::Pick);
        assert_eq!(master.meta.keywords, vec!["Travel|Goa"]);
        assert_eq!(master.develop.light.exposure, 1.25);
        let copy = s.catalog.photos().find(|p| p.copy_of.is_some()).unwrap();
        assert_eq!(copy.copy_of, Some(master.id));
        assert_eq!(copy.rating, 2);
        assert_eq!(copy.flag, Flag::Reject);
        assert_eq!(copy.develop.light.exposure, -0.5);
        let album = s.catalog.albums().find(|a| a.name == "Keepers").unwrap();
        assert_eq!(album.photos, vec![copy.id, master.id]);
        assert!(album.parent.is_some());
        // Lightroom's profile name picks the camera's calibrated look of that name
        assert_eq!(master.develop.profile.camera, "cal:example");
        assert!(!r["unmapped"]["1"].as_array().is_some_and(|a| a.iter().any(|v| v.as_str() == Some("CameraProfile"))));
        assert_eq!(s.undo.len(), 1);
        s.undo_step().unwrap();
        assert!(s.catalog.is_empty());
        assert!(s.catalog.albums().next().is_none());
        assert!(data.photos[1].settings.contains("CameraProfile")); // the source stays intact
    }
    #[test]
    fn smart_collections_become_smart_albums_and_stacks_are_kept() {
        let mut s = crate::Session::new();
        let mut data = sample();
        data.collections.push(row(json!({"id_local":11,"name":"Best","creationId":"com.adobe.ag.library.smart_collection"})));
        data.collections.push(row(json!({"id_local":12,"name":"Odd","creationId":"com.adobe.ag.library.smart_collection"})));
        data.members.push(row(json!({"collection":12,"image":1})));
        data.collection_content = vec![
            row(json!({"collection":11,"owningModule":"ag.library.smart_collection",
                "content":"s = { { criteria = \"rating\", operation = \">=\", value = 4 }, combine = \"intersect\" }"})),
            row(json!({"collection":12,"owningModule":"ag.library.smart_collection",
                "content":"s = { { criteria = \"metadataStatus\", operation = \"==\", value = \"x\" } }"})),
        ];
        data.stacks =
            vec![row(json!({"stack":5,"image":1,"position":2.0,"collapsed":1})), row(json!({"stack":5,"image":2,"position":1.0,"collapsed":1}))];
        let r = apply(&mut s, data.clone(), false).unwrap();
        assert_eq!(r["smartAlbums"], 1);
        assert_eq!(r["smartAsStatic"], 1);
        assert_eq!(r["stacks"], 1);
        let best = s.catalog.albums().find(|a| a.name == "Best").unwrap();
        assert!(best.is_smart());
        let odd = s.catalog.albums().find(|a| a.name == "Odd").unwrap();
        assert!(!odd.is_smart() && odd.photos.len() == 1);
        let copy = s.catalog.photos().find(|p| p.copy_of.is_some()).unwrap().id;
        let stack = s.catalog.stacks().next().unwrap();
        assert_eq!(stack.photos.first(), Some(&copy));
        assert!(stack.collapsed);
        // Reimport neither duplicates the stack nor warns about it.
        let r = apply(&mut s, data, false).unwrap();
        assert_eq!(r["stacks"], 0);
        assert_eq!(s.catalog.stacks().count(), 1);
        assert!(!r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().is_some_and(|w| w.starts_with("stack"))), "{}", r["warnings"]);
    }
    /// A member whose `collection` is missing, NULL, text or a fraction names no collection: it joins no album, with one
    /// warning, and does not join collection 0 or the truncated id.
    #[test]
    fn a_collection_member_whose_collection_is_not_an_id_joins_no_album() {
        let mut s = crate::Session::new();
        let mut data = sample();
        data.collections.push(row(json!({"id_local":0,"name":"Zero","creationId":"com.adobe.ag.library.collection"})));
        data.members.push(row(json!({"image":1,"positionInCollection":"a"})));
        data.members.push(row(json!({"collection":null,"image":1,"positionInCollection":"b"})));
        data.members.push(row(json!({"collection":"10","image":1,"positionInCollection":"c"})));
        data.members.push(row(json!({"collection":10.5,"image":1,"positionInCollection":"d"})));
        let r = apply(&mut s, data, false).unwrap();
        assert!(album_named(&s, "Zero").photos.is_empty());
        assert_eq!(album_named(&s, "Keepers").photos.len(), 2);
        let w: Vec<_> =
            r["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|w| w.starts_with("AgLibraryCollectionImage")).collect();
        assert_eq!(w.len(), 1, "{w:?}");
    }
    #[test]
    fn creation_saved_inside_a_collection_joins_the_nearest_set() {
        // Lightroom Classic can save a print or book inside a plain collection; the app's albums only nest in folders.
        let mut s = crate::Session::new();
        let mut data = sample();
        data.collections.push(row(json!({"id_local":11,"parent":10,"name":"Print","creationId":"com.adobe.ag.print"})));
        data.members.push(row(json!({"collection":11,"image":1,"positionInCollection":"a"})));
        let r = apply(&mut s, data, false).unwrap();
        assert_eq!(r["collections"], 3);
        let travel = s.catalog.albums().find(|a| a.name == "Travel").unwrap().id;
        let print = s.catalog.albums().find(|a| a.name == "Print").unwrap();
        assert_eq!(print.parent, Some(travel));
        assert_eq!(print.photos.len(), 1);
        assert!(r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().is_some_and(|w| w.contains("Print"))));
    }
    /// A saved print's layout as the catalog stores it: a Custom Package with two cells holding images 1 and 2,
    /// and a third naming an image the catalog doesn't import.
    const SAVED_PRINT: &str = r#"s = {
	_engineIdentifier = "com.adobe.lightroom.print.engine.package.custom",
	_engineSettings = {
		["com.adobe.lightroom.print.engine.package.custom"] = {
			autorotate = true,
			innerStrokeBorder = true,
			innerStrokeColor = AgColor( 0, 0, 0, 1 ),
			innerStrokeWidth = 0.2,
			numLayoutPages = 1,
			pages = {
				{
					cells = {
						{ bounds = AgMutableRect( 0, 0, 300, 200 ), imageID = 2, page = 1, },
						{ bounds = AgMutableRect( 250, 150, 612, 792 ), imageID = 1, page = 1, },
						{ bounds = AgMutableRect( 0, 500, 200, 792 ), imageID = 77, page = 1, },
					},
				},
			},
			zoomToFillFrame = true,
		},
	},
	_globalSettings = { printDestination = "jpeg", printingFileResolution = 300, mediaType = "matte" },
	_pageDimensions_x = 612,
	_pageDimensions_y = 792,
}"#;
    fn saved_print_sample(content: Option<&str>) -> CatalogImport {
        let mut data = sample();
        data.collections.push(row(json!({"id_local":11,"name":"Collage","creationId":"com.adobe.ag.print"})));
        data.members.push(row(json!({"collection":11,"image":1,"positionInCollection":"---0"})));
        data.members.push(row(json!({"collection":11,"image":2,"positionInCollection":"---1"})));
        if let Some(content) = content {
            data.collection_content.push(row(json!({"collection":11,"owningModule":"com.adobe.ag.print","content":content})));
            data.collection_content
                .push(row(json!({"collection":11,"owningModule":"com.adobe.ag.library.sortType","content":"positionInCollection"})));
        }
        data
    }
    #[test]
    fn a_saved_print_imports_as_a_saved_print_with_its_layout() {
        let mut s = crate::Session::new();
        let r = apply(&mut s, saved_print_sample(Some(SAVED_PRINT)), false).unwrap();
        assert_eq!(r["savedPrints"], 1);
        let collage = album_named(&s, "Collage");
        assert_eq!(collage.photos.len(), 2);
        let creation = collage.creation.as_ref().expect("a Saved Print");
        assert_eq!(creation.kind, "print");
        // what Print ▸ Saved Prints opens: the cells where Lightroom put them, each with its photo
        let doc = lcc_layout::Document::from_json(&creation.document).unwrap();
        let cells: Vec<_> = doc.pages[0].cells.iter().filter_map(|c| Some((c.rect, c.as_photo()?.photo.clone()))).collect();
        let photo_of = |source: i64| r["mapping"][source.to_string()].as_u64().map(|id| id.to_string());
        assert_eq!(cells.len(), 3);
        assert_eq!(cells[0].1, photo_of(2));
        assert_eq!(cells[1].1, photo_of(1));
        assert!((cells[1].0.x - 250.0).abs() < 1e-3 && (cells[1].0.h - 642.0).abs() < 1e-3);
        assert_eq!(cells[2].1, None, "a cell whose image isn't imported stays empty");
        let settings = lcc_print::PrintSettings::from_json(&doc.settings.unwrap().to_string()).unwrap();
        assert!(matches!(settings.layout, lcc_print::LayoutStyle::CustomPackage { .. }));
        assert_eq!(settings.destination, lcc_print::Destination::Jpeg);
        let w = warnings_naming(&r, "Collage");
        assert!(w.len() == 1 && w[0].contains("wasn't imported"), "{w:?}");
        // listed with the other Saved Prints
        assert!(crate::creations::creations_of(&s, None).iter().any(|c| c.name == "Collage"));
    }
    #[test]
    fn a_saved_print_whose_layout_cant_be_read_imports_as_a_plain_collection() {
        for content in [None, Some("s = { _engineIdentifier = \"com.adobe.lightroom.print.engine.unknown\" }"), Some("s = {")] {
            let mut s = crate::Session::new();
            let r = apply(&mut s, saved_print_sample(content), false).unwrap();
            assert_eq!(r["savedPrints"], 0);
            let collage = album_named(&s, "Collage");
            assert!(collage.creation.is_none() && collage.photos.len() == 2);
            let w = warnings_naming(&r, "Collage");
            assert!(w.len() == 1 && w[0].contains("imported as a plain collection"), "{content:?}: {w:?}");
        }
    }
    /// A catalog imported before saved prints carried their layout: importing it again turns the plain album into the
    /// Saved Print, and a later import keeps the layout the user may have changed since.
    #[test]
    fn reimport_gives_an_earlier_plain_album_its_print_layout_once() {
        let dir = std::env::temp_dir().join(format!("app-lrcat-saved-print-reimport-{}", std::process::id()));
        let mut s = crate::Session::new();
        s.open_library(&dir, false).unwrap();
        apply(&mut s, saved_print_sample(None), false).unwrap();
        assert!(album_named(&s, "Collage").creation.is_none());
        let albums = s.catalog.albums().count();
        let r = apply(&mut s, saved_print_sample(Some(SAVED_PRINT)), false).unwrap();
        assert_eq!(r["savedPrints"], 1);
        assert_eq!(s.catalog.albums().count(), albums, "no second album");
        let collage = album_named(&s, "Collage");
        let id = collage.id;
        assert!(collage.creation.as_ref().is_some_and(|c| c.kind == "print"));
        let edited = lcc_catalog::Creation { kind: "print".into(), document: collage.creation.as_ref().unwrap().document.replace("612", "613") };
        s.commit("edit", Op::SetAlbumCreation { id, creation: Some(edited.clone()) }).unwrap();
        let r = apply(&mut s, saved_print_sample(Some(SAVED_PRINT)), false).unwrap();
        assert_eq!(r["savedPrints"], 0);
        assert_eq!(album_named(&s, "Collage").creation.as_ref(), Some(&edited));
        s.close_library().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
    /// The import report's warnings about `album`.
    fn warnings_naming(r: &Value, album: &str) -> Vec<String> {
        r["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|w| w.starts_with(&format!("{album}:"))).map(String::from).collect()
    }
    /// [`warnings_naming`] without the one a saved print gets when (as in these fixtures) the catalog has no layout
    /// for it.
    fn placement_warnings(r: &Value, album: &str) -> Vec<String> {
        warnings_naming(r, album).into_iter().filter(|w| !w.contains("print layout isn't imported")).collect()
    }
    fn album_named<'a>(s: &'a crate::Session, name: &str) -> &'a lcc_catalog::Album {
        s.catalog.albums().find(|a| a.name == name).unwrap_or_else(|| panic!("no album {name}"))
    }
    /// An imported album nests only in a folder. A collection Lightroom keeps inside a plain collection used to fail the
    /// whole batch with "parent must be an existing folder", taking every album with it (#2165, #2532).
    #[test]
    fn a_collection_inside_a_plain_collection_joins_the_set_above_it() {
        let mut s = crate::Session::new();
        let mut data = sample();
        data.collections.push(row(json!({"id_local":11,"parent":10,"name":"Picks","creationId":"com.adobe.ag.library.collection"})));
        data.members.push(row(json!({"collection":11,"image":1,"positionInCollection":"a"})));
        let r = apply(&mut s, data, false).unwrap();
        assert_eq!(r["collections"], 3);
        assert_eq!(s.catalog.photos().count(), 2);
        let travel = album_named(&s, "Travel").id;
        assert_eq!(album_named(&s, "Keepers").parent, Some(travel));
        assert_eq!(album_named(&s, "Keepers").photos.len(), 2);
        assert_eq!(album_named(&s, "Picks").parent, Some(travel));
        assert_eq!(album_named(&s, "Picks").photos.len(), 1);
        let w = warnings_naming(&r, "Picks");
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("Keepers") && w[0].contains("into “Travel”"), "{w:?}");
        assert!(warnings_naming(&r, "Keepers").is_empty());
    }
    /// Lightroom Classic saves a print, book, slideshow or web gallery inside a collection; with no set above it, the
    /// creation lands at the top level.
    #[test]
    fn a_creation_saved_inside_a_top_level_collection_lands_at_the_top_level() {
        let mut s = crate::Session::new();
        let mut data = sample();
        data.collections.push(row(json!({"id_local":12,"name":"Loose","creationId":"com.adobe.ag.library.collection"})));
        data.collections.push(row(json!({"id_local":13,"parent":12,"name":"Poster","creationId":"com.adobe.ag.print"})));
        data.collections.push(row(json!({"id_local":14,"parent":10,"name":"Album Book","creationId":"com.adobe.ag.layout.book"})));
        data.members.push(row(json!({"collection":13,"image":1,"positionInCollection":"a"})));
        let r = apply(&mut s, data, false).unwrap();
        assert_eq!(r["collections"], 5);
        let poster = album_named(&s, "Poster");
        assert_eq!((poster.parent, poster.folder, poster.photos.len()), (None, false, 1));
        assert_eq!(album_named(&s, "Album Book").parent, Some(album_named(&s, "Travel").id));
        let w = placement_warnings(&r, "Poster");
        assert!(w.len() == 1 && w[0].contains("Loose") && w[0].contains("at the top level"), "{w:?}");
        assert_eq!(warnings_naming(&r, "Album Book").len(), 1);
        assert_eq!(album_named(&s, "Keepers").photos.len(), 2);
    }
    /// A parent that's gone from the catalog or system-only (Quick Collection, an unsaved print…) isn't imported; the
    /// album lands at the top level, and the report says why it isn't where Lightroom had it.
    #[test]
    fn a_collection_whose_parent_is_missing_or_system_only_lands_at_the_top_level_with_a_warning() {
        let mut s = crate::Session::new();
        let mut data = sample();
        data.collections.push(row(json!({"id_local":11,"parent":99,"name":"Orphan","creationId":"com.adobe.ag.library.collection"})));
        data.collections.push(row(json!({"id_local":5,"name":"quick collection","creationId":"com.adobe.ag.library.collection","systemOnly":1})));
        data.collections.push(row(json!({"id_local":12,"parent":5,"name":"Stray","creationId":"com.adobe.ag.print"})));
        let r = apply(&mut s, data, false).unwrap();
        assert_eq!(r["collections"], 4);
        assert_eq!(album_named(&s, "Orphan").parent, None);
        assert_eq!(album_named(&s, "Stray").parent, None);
        assert!(s.catalog.albums().all(|a| a.name != "quick collection"));
        let w = warnings_naming(&r, "Orphan");
        assert!(w.len() == 1 && w[0].contains("isn't in the catalog"), "{w:?}");
        let w = placement_warnings(&r, "Stray");
        assert!(w.len() == 1 && w[0].contains("quick collection") && w[0].contains("at the top level"), "{w:?}");
        assert_eq!(album_named(&s, "Keepers").parent, Some(album_named(&s, "Travel").id));
    }
    /// Imports `data` keeping `index` between imports, as a library on disk does.
    fn import_indexed(s: &mut crate::Session, data: CatalogImport, index: &mut ImportIndex) -> crate::Result<Value> {
        let undo0 = s.undo.len();
        let missing_sources = HashSet::new();
        let context =
            ApplyPrepared { update_existing: false, files: Default::default(), index, archive_path: None, missing_sources: &missing_sources, undo0 };
        apply_prepared(s, data, context).map(|applied| applied.report)
    }
    /// The sample with “Picks”, a collection Lightroom keeps inside the plain collection “Keepers”.
    fn with_picks() -> CatalogImport {
        let mut data = sample();
        data.collections.push(row(json!({"id_local":11,"parent":10,"name":"Picks","creationId":"com.adobe.ag.library.collection"})));
        data.members.push(row(json!({"collection":11,"image":1,"positionInCollection":"a"})));
        data
    }
    /// Importing the catalog again finds the moved album where the first import put it, adds nothing twice and doesn't
    /// warn again: the album is already in the library.
    #[test]
    fn a_relocated_collection_keeps_its_place_on_reimport_without_duplicates_or_a_second_warning() {
        let mut s = crate::Session::new();
        let mut index = ImportIndex::default();
        let first = import_indexed(&mut s, with_picks(), &mut index).unwrap();
        assert_eq!(warnings_naming(&first, "Picks").len(), 1);
        let second = import_indexed(&mut s, with_picks(), &mut index).unwrap();
        assert_eq!(second["collections"], 3);
        assert_eq!(s.catalog.albums().count(), 3);
        assert_eq!(album_named(&s, "Picks").parent, Some(album_named(&s, "Travel").id));
        assert_eq!(album_named(&s, "Picks").photos.len(), 1);
        assert_eq!(album_named(&s, "Keepers").photos.len(), 2);
        assert!(warnings_naming(&second, "Picks").is_empty(), "{second}");
    }
    /// Albums the user moved after an import stay where the user put them when the catalog is imported again.
    #[test]
    fn an_album_the_user_moved_keeps_its_place_on_reimport() {
        let mut s = crate::Session::new();
        let mut index = ImportIndex::default();
        import_indexed(&mut s, with_picks(), &mut index).unwrap();
        for name in ["Picks", "Keepers"] {
            let id = album_named(&s, name).id;
            s.commit("Move Album", Op::MoveAlbum { id, parent: None }).unwrap();
        }
        let r = import_indexed(&mut s, with_picks(), &mut index).unwrap();
        assert_eq!(s.catalog.albums().count(), 3);
        assert_eq!(album_named(&s, "Picks").parent, None);
        assert_eq!(album_named(&s, "Keepers").parent, None);
        assert!(warnings_naming(&r, "Picks").is_empty() && warnings_naming(&r, "Keepers").is_empty(), "{r}");
    }
    /// A collection new since the last import goes into the set's album, and the warning names that album as the
    /// library calls it now, not by its Lightroom name.
    #[test]
    fn a_relocation_warning_names_the_set_as_the_user_renamed_it() {
        let mut s = crate::Session::new();
        let mut index = ImportIndex::default();
        import_indexed(&mut s, sample(), &mut index).unwrap();
        let travel = album_named(&s, "Travel").id;
        s.commit("Rename Album", Op::RenameAlbum { id: travel, name: "Trips".into() }).unwrap();
        let r = import_indexed(&mut s, with_picks(), &mut index).unwrap();
        assert_eq!(album_named(&s, "Picks").parent, Some(travel));
        let w = warnings_naming(&r, "Picks");
        assert!(w.len() == 1 && w[0].contains("inside “Keepers”") && w[0].ends_with("imported into “Trips” (Lightroom collection 11)"), "{w:?}");
    }
    /// The album an earlier import made for a Lightroom set may no longer be a folder (here: an index that names a plain
    /// album). A collection in that set lands at the top level, and the warning says why without calling the set
    /// something it isn't.
    #[test]
    fn a_set_whose_album_is_not_a_folder_puts_its_collections_at_the_top_level() {
        let mut s = crate::Session::new();
        let plain = s.catalog.alloc_album_id();
        s.commit("New Album", Op::AddAlbum { album: Album::new(plain, "Travel picks") }).unwrap();
        let mut index = ImportIndex::default();
        index.collections.insert(format!("{}:9", key("test.lrcat")), plain.0);
        let r = import_indexed(&mut s, sample(), &mut index).unwrap();
        assert_eq!(s.catalog.albums().count(), 2);
        assert!(!s.catalog.album(plain).unwrap().folder);
        let keepers = album_named(&s, "Keepers");
        assert_eq!((keepers.parent, keepers.photos.len()), (None, 2));
        let w = warnings_naming(&r, "Keepers");
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("“Travel” is the album “Travel picks”") && w[0].contains("isn't a folder"), "{w:?}");
        assert!(!w[0].contains("isn't a collection set") && w[0].ends_with("at the top level (Lightroom collection 10)"), "{w:?}");
    }
    /// Only the outermost set inside a plain collection moves; the sets and creations inside it keep their places.
    #[test]
    fn sets_nested_under_a_plain_collection_keep_their_own_nesting() {
        let mut s = crate::Session::new();
        let mut data = sample();
        data.collections.push(row(json!({"id_local":12,"name":"Loose","creationId":"com.adobe.ag.library.collection"})));
        data.collections.push(row(json!({"id_local":13,"parent":12,"name":"Outer","creationId":"com.adobe.ag.library.group"})));
        data.collections.push(row(json!({"id_local":14,"parent":13,"name":"Inner","creationId":"com.adobe.ag.library.group"})));
        data.collections.push(row(json!({"id_local":15,"parent":14,"name":"Poster","creationId":"com.adobe.ag.print"})));
        data.members.push(row(json!({"collection":15,"image":1,"positionInCollection":"a"})));
        let r = apply(&mut s, data, false).unwrap();
        assert_eq!(r["collections"], 6);
        let outer = album_named(&s, "Outer");
        assert_eq!((outer.parent, outer.folder), (None, true));
        let inner = album_named(&s, "Inner");
        assert_eq!((inner.parent, inner.folder), (Some(outer.id), true));
        assert_eq!(album_named(&s, "Poster").parent, Some(inner.id));
        assert_eq!(album_named(&s, "Poster").photos.len(), 1);
        let w = warnings_naming(&r, "Outer");
        assert!(w.len() == 1 && w[0].contains("inside “Loose”") && w[0].ends_with("at the top level (Lightroom collection 13)"), "{w:?}");
        assert!(warnings_naming(&r, "Inner").is_empty() && placement_warnings(&r, "Poster").is_empty(), "{r}");
    }
    /// The album counter saturates: one at its end hands every collection the same id. The second collection used to be
    /// dropped without a word while the report counted it; the import now stops and names it.
    #[test]
    fn an_exhausted_album_counter_stops_the_import_naming_the_collection() {
        let mut s = crate::Session::new();
        s.commit("New Album", Op::AddAlbum { album: Album::new(lcc_catalog::AlbumId(u64::MAX - 1), "Last") }).unwrap();
        let err = apply(&mut s, sample(), false).unwrap_err().to_string();
        assert!(err.contains("“Keepers”") && err.contains("no unused album id"), "{err}");
        assert_eq!(s.catalog.albums().count(), 1);
        assert!(s.catalog.is_empty());
    }
    /// A collection listed twice imports once. A different collection under the same Lightroom id used to stop the import;
    /// like any bad record it now costs only itself (#1588): it is left out with a warning naming both, and its photos go
    /// to the first.
    #[test]
    fn a_collection_listed_twice_imports_once_and_a_conflicting_one_is_skipped_with_a_warning() {
        let mut s = crate::Session::new();
        let mut data = sample();
        data.collections.push(data.collections[1].clone());
        let r = apply(&mut s, data, false).unwrap();
        assert_eq!(r["collections"], 2);
        assert_eq!(s.catalog.albums().filter(|a| a.name == "Keepers").count(), 1);
        assert_eq!(album_named(&s, "Keepers").photos.len(), 2);

        let mut s = crate::Session::new();
        let mut data = sample();
        // shallower than the first, so a depth-ordered pass would meet it first
        data.collections.push(row(json!({"id_local":10,"parent":0,"name":"Rejects","creationId":"collection"})));
        let r = apply(&mut s, data, false).unwrap();
        assert_eq!(r["photos"], 2, "{r}");
        assert_eq!(r["collections"], 2, "{r}");
        assert!(s.catalog.albums().all(|a| a.name != "Rejects"));
        let keepers = album_named(&s, "Keepers");
        assert_eq!(keepers.photos.len(), 2);
        assert!(keepers.parent.is_some(), "the first row's place is kept");
        assert_eq!(
            r["warnings"],
            json!(["collection “Rejects”: not imported, it has the id of collection “Keepers”; the photos listed under that id go to “Keepers”"])
        );
        assert_eq!(s.undo.len(), 1);
    }
    /// A damaged index that names one existing album for two collections gives the second an album of its own rather
    /// than merging its photos into the first's.
    #[test]
    fn an_index_naming_one_album_for_two_collections_gives_the_second_its_own() {
        let mut s = crate::Session::new();
        let old = s.catalog.alloc_album_id();
        s.commit("New Album", Op::AddAlbum { album: Album::new(old, "Old") }).unwrap();
        let mut index = ImportIndex::default();
        for lr in [10, 11] {
            index.collections.insert(format!("{}:{lr}", key("test.lrcat")), old.0);
        }
        let r = import_indexed(&mut s, with_picks(), &mut index).unwrap();
        assert_eq!(r["collections"], 3);
        assert_eq!(s.catalog.album(old).unwrap().photos.len(), 2, "Keepers merges into the album the index names");
        let picks = album_named(&s, "Picks");
        assert_ne!(picks.id, old);
        assert_eq!(picks.photos.len(), 1);
    }
    /// Re-importing a catalog without Update Existing leaves the rating, flag, label, keywords and caption of a photo
    /// the library already had as the library has them, and counts that photo as kept only when something differed;
    /// Update Existing brings the catalog's in (issue #1591, entry 1).
    #[test]
    fn a_reimport_keeps_the_librarys_marks_unless_updating_existing() {
        let mut s = crate::Session::new();
        let data = sample();
        let first = apply(&mut s, data.clone(), false).unwrap();
        assert_eq!(first["preservedExistingEdits"], 0, "{first}");
        let id = s.catalog.photos().find(|p| p.copy_of.is_none()).unwrap().id;
        let unchanged = apply(&mut s, data.clone(), false).unwrap();
        assert_eq!(unchanged["preservedExistingEdits"], 0, "nothing differed, so nothing was kept: {unchanged}");
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        meta.keywords = vec!["Mine".into()];
        meta.caption = "My caption".into();
        for op in [
            Op::SetRating { id, rating: 1 },
            Op::SetFlag { id, flag: Flag::None },
            Op::SetLabel { id, label: Some(lcc_catalog::ColorLabel::Green) },
            Op::SetMeta { id, meta: Box::new(meta) },
        ] {
            s.catalog.apply(op).unwrap();
        }
        let r = apply(&mut s, data.clone(), false).unwrap();
        let q = s.catalog.photo(id).unwrap();
        assert_eq!((q.rating, q.flag, q.label), (1, Flag::None, Some(lcc_catalog::ColorLabel::Green)), "{r}");
        assert_eq!((q.meta.keywords.clone(), q.meta.caption.as_str()), (vec!["Mine".to_string()], "My caption"));
        assert_eq!(r["preservedExistingEdits"], 1, "{r}");
        let r = apply(&mut s, data, true).unwrap();
        let q = s.catalog.photo(id).unwrap();
        assert_eq!((q.rating, q.flag), (5, Flag::Pick), "Update Existing takes the catalog's: {r}");
        assert_eq!(q.meta.keywords, vec!["Travel|Goa".to_string()]);
    }
    #[test]
    fn preserves_existing_edits_and_rejects_invalid_structure_before_mutation() {
        let mut s = crate::Session::new();
        let data = sample();
        apply(&mut s, data.clone(), false).unwrap();
        let id = s.catalog.photos().find(|p| p.copy_of.is_none()).unwrap().id;
        s.set_develop(id, lcc_develop::DevelopSettings::default(), "Personal edit").unwrap();
        let r = apply(&mut s, data.clone(), false).unwrap();
        assert!(r["preservedExistingEdits"].as_u64().unwrap() > 0);
        assert_eq!(s.catalog.photo(id).unwrap().develop.light.exposure, 0.0);
        let before = s.catalog.to_snapshot();
        let mut cyclic = data;
        cyclic.collections[0].insert("parent".into(), json!(10));
        assert!(apply(&mut s, cyclic, false).is_err());
        assert_eq!(s.catalog.to_snapshot(), before);
        assert!(
            mapped_settings(&format!("{}0{}", "{".repeat(1000), "}".repeat(1000)), crate::crs::Target::RawAbsolute, 1.0, Orientation::Normal, 1.5)
                .is_err()
        );
    }
    #[test]
    fn compressed_xmp_is_bounded_and_settings_are_data_only() {
        let packet = b"<x:xmpmeta>example</x:xmpmeta>";
        let mut encoded = (packet.len() as u32).to_be_bytes().to_vec();
        encoded.extend(miniz_oxide::deflate::compress_to_vec_zlib(packet, 6));
        assert_eq!(xmp(Some(json!(encoded))).unwrap(), String::from_utf8_lossy(packet));
        encoded[0] = 0xff;
        assert!(xmp(Some(json!(encoded))).is_err());
        let (partial, _) = mapped_settings(
            "s = { Exposure2012 = 0.75, ToneCurvePV2012 = {0,0,128,150,255,255} }",
            crate::crs::Target::RawAbsolute,
            1.5,
            Orientation::Normal,
            1.5,
        )
        .unwrap();
        assert_eq!(partial["light"]["exposure"], 0.75);
    }

    #[test]
    fn custom_white_balance_on_relative_wb_raws_is_not_read_as_kelvin() {
        // Issue #510: a catalog keeps no as-shot white for Custom photos, so on a raw developed
        // relative to its as-shot look the edit stays As Shot and is reported; a DNG keeps the Kelvin
        let settings =
            "s = { WhiteBalance = \"Custom\", Temperature = 3578, Tint = -5, CustomTemperature = 3578.95, CustomTint = -5, Exposure2012 = 0.5 }";
        let (partial, unknown) = mapped_settings(settings, crate::crs::Target::RawRelative, 1.5, Orientation::Normal, 1.5).unwrap();
        assert_eq!(partial["wb"], json!({"mode": "asShot"}), "{partial}");
        assert_eq!(partial["light"]["exposure"], 0.5);
        assert!(unknown.iter().any(|k| k.starts_with("Temperature, Tint")), "{unknown:?}");
        let (partial, unknown) = mapped_settings(settings, crate::crs::Target::RawAbsolute, 1.5, Orientation::Normal, 1.5).unwrap();
        assert_eq!(
            (partial["wb"]["mode"].as_str(), partial["wb"]["temp"].as_f64(), partial["wb"]["tint"].as_f64()),
            (Some("custom"), Some(3578.0), Some(-5.0))
        );
        assert!(!unknown.iter().any(|k| k.starts_with("Temperature")), "{unknown:?}");
    }

    /// Upstream #3906: a Custom white balance is shifted from the as-shot white the photo's history still holds, as
    /// its text or compressed step; steps without the values, damaged steps and other photos' steps give none.
    #[test]
    fn a_custom_white_balance_is_shifted_from_the_as_shot_white_in_its_history() {
        use crate::lightroom_fixture::{self as fixture, Table};
        let custom = "s = { WhiteBalance = \"Custom\", Temperature = 3578, Tint = -5, Exposure2012 = 0.5 }";
        let as_shot = "s = { WhiteBalance = \"As Shot\", Temperature = 3650, Tint = -2 }";
        let bare = "s = { WhiteBalance = \"As Shot\" }";
        let damaged = "s = { WhiteBalance = \"As Shot\", Temperature = 0, Tint = 1";
        type Case = (&'static str, Vec<Vec<fixture::Field>>, Option<(f64, f64)>);
        let cases: Vec<Case> = vec![
            (
                "text",
                vec![fixture::history_step(1, 1, 1.0, "Import", fixture::text(bare)), fixture::history_step(2, 1, 2.0, "WB", fixture::text(as_shot))],
                Some((3650.0, -2.0)),
            ),
            ("blob", vec![fixture::history_step(1, 1, 1.0, "WB", fixture::Field::Blob(fixture::compressed(as_shot)))], Some((3650.0, -2.0))),
            ("bare", vec![fixture::history_step(1, 1, 1.0, "Import", fixture::text(bare))], None),
            (
                "damaged",
                vec![
                    fixture::history_step(1, 1, 1.0, "WB", fixture::Field::Blob(vec![0xff; 9])),
                    fixture::history_step(2, 1, 2.0, "WB", fixture::text(damaged)),
                    fixture::history_step(3, 2, 3.0, "Other photo", fixture::text(as_shot)),
                ],
                None,
            ),
        ];
        for (tag, steps, expected) in cases {
            let dir = fixture::dir(&format!("as-shot-white-{tag}"));
            let mut tables = fixture::one_photo(&dir.join("originals"), custom);
            tables.push(Table { name: "Adobe_libraryImageDevelopHistoryStep", columns: fixture::HISTORY_COLUMNS, rows: steps });
            let catalog = dir.join("test.lrcat");
            fixture::write(&catalog, &tables);
            let imported = read(&catalog).unwrap();
            assert_eq!(imported.photos[0].as_shot_white, expected, "{tag}: {:?}", imported.warnings);
            let (partial, unknown) =
                mapped_settings_from(custom, imported.photos[0].as_shot_white, crate::crs::Target::RawRelative, 1.5, Orientation::Normal, 1.5)
                    .unwrap();
            if expected.is_some() {
                assert_eq!(partial["wb"]["mode"], "custom", "{partial}");
                assert!(partial["wb"]["temp"].as_f64().is_some_and(|t| t.is_finite()), "{partial}");
                assert!(!unknown.iter().any(|k| k.starts_with("Temperature")), "{unknown:?}");
            } else {
                assert_eq!(partial["wb"], json!({"mode": "asShot"}), "{partial}");
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn catalog_crops_without_has_crop_are_imported() {
        // Lightroom Classic catalogs store crop edges and angle but never `HasCrop`
        let (partial, unknown) = mapped_settings(
            "s = { CropConstrainAspectRatio = true, CropLeft = 0.042702, CropRight = 0.957298, CropTop = 0.1 }",
            crate::crs::Target::RawAbsolute,
            1.5,
            Orientation::Normal,
            1.5,
        )
        .unwrap();
        let crop = &partial["crop"]["geometry"];
        assert_eq!(crop["rect"]["x0"], 0.042702);
        assert_eq!(crop["rect"]["y0"], 0.1);
        assert_eq!(crop["rect"]["x1"], 0.957298);
        assert_eq!(crop["rect"]["y1"], 1.0);
        assert_eq!(crop["angle"], 0.0);
        assert!(!unknown.iter().any(|k| k.starts_with("CropLeft")), "{unknown:?}");
        // an angle alone still means a crop (Lightroom's angle turns the other way to the app's)
        let (partial, unknown) = mapped_settings("s = { CropAngle = -1.5 }", crate::crs::Target::RawAbsolute, 1.5, Orientation::Normal, 1.5).unwrap();
        assert_eq!(partial["crop"]["geometry"]["angle"], 1.5);
        assert!(!unknown.iter().any(|k| k.starts_with("CropAngle")), "{unknown:?}");
        // no crop fields: the crop stays untouched
        let (partial, _) = mapped_settings("s = { Exposure2012 = 0.5 }", crate::crs::Target::RawAbsolute, 1.5, Orientation::Normal, 1.5).unwrap();
        assert!(partial.get("crop").is_none());
    }

    #[test]
    fn catalog_with_profile_corrections_off_turns_off_the_embedded_ones() {
        // Lightroom Classic renders such a photo without the raw's built-in lens corrections
        for target in [crate::crs::Target::RawAbsolute, crate::crs::Target::RawRelative] {
            let (partial, _) = mapped_settings("s = { LensProfileEnable = 0 }", target, 1.5, Orientation::Normal, 1.5).unwrap();
            assert_eq!(partial["optics"]["lens_profile"], json!(false), "{target:?}: {partial}");
            let (partial, _) = mapped_settings("s = { LensProfileEnable = 1 }", target, 1.5, Orientation::Normal, 1.5).unwrap();
            assert_eq!(partial["optics"]["lens_profile"], json!(true), "{target:?}: {partial}");
        }
        // a catalog entry without the switch leaves the photo's own default alone
        let (partial, _) = mapped_settings("s = { Exposure2012 = 0.5 }", crate::crs::Target::RawAbsolute, 1.5, Orientation::Normal, 1.5).unwrap();
        assert!(partial.pointer("/optics/lens_profile").is_none(), "{partial}");
    }

    #[test]
    fn lightroom_orientation_codes() {
        // the three seen in a real catalog, checked against each file's EXIF orientation (1, 6, 8)
        assert_eq!(lightroom_orientation("AB"), Some(Orientation::Normal));
        assert_eq!(lightroom_orientation("BC"), Some(Orientation::Rotate90));
        assert_eq!(lightroom_orientation("DA"), Some(Orientation::Rotate270));
        assert_eq!(lightroom_orientation("CD"), Some(Orientation::Rotate180));
        assert_eq!(lightroom_orientation("BA"), Some(Orientation::FlipH));
        assert_eq!(lightroom_orientation("DC"), Some(Orientation::FlipV));
        assert_eq!(lightroom_orientation("AD"), Some(Orientation::Transpose));
        assert_eq!(lightroom_orientation("CB"), Some(Orientation::Transverse));
        for code in ["", "A", "ABC", "AC", "ab", "XY"] {
            assert_eq!(lightroom_orientation(code), None, "{code:?}");
        }
    }

    #[test]
    fn catalog_crops_follow_the_photo_orientation() {
        let crop = |o: Orientation| {
            let settings = "s = { CropLeft = 0.1, CropRight = 0.6, CropTop = 0.2, CropBottom = 0.9 }";
            let (partial, _) = mapped_settings(settings, crate::crs::Target::RawAbsolute, 1.5, o, 1.5).unwrap();
            let g = &partial["crop"]["geometry"];
            let r = &g["rect"];
            [r["x0"].as_f64(), r["y0"].as_f64(), r["x1"].as_f64(), r["y1"].as_f64(), g["angle"].as_f64()].map(|v| (v.unwrap() * 1e9).round() / 1e9)
        };
        // (x, y) of the stored image → (1 − y, x) a quarter turn clockwise, (y, 1 − x) counter-clockwise
        assert_eq!(crop(Orientation::Normal), [0.1, 0.2, 0.6, 0.9, 0.0]);
        assert_eq!(crop(Orientation::Rotate90), [0.1, 0.1, 0.8, 0.6, 0.0]);
        assert_eq!(crop(Orientation::Rotate270), [0.2, 0.4, 0.9, 0.9, 0.0]);
        assert_eq!(crop(Orientation::Rotate180), [0.4, 0.1, 0.9, 0.8, 0.0]);
        assert_eq!(crop(Orientation::FlipH), [0.4, 0.2, 0.9, 0.9, 0.0]);
        // a mirror turns the straighten the other way
        let angle = |o: Orientation| {
            let (partial, _) = mapped_settings("s = { CropAngle = 2 }", crate::crs::Target::RawAbsolute, 1.5, o, 1.5).unwrap();
            partial["crop"]["geometry"]["angle"].as_f64().unwrap()
        };
        assert_eq!(angle(Orientation::Rotate90), -2.0);
        assert_eq!(angle(Orientation::FlipH), 2.0);
        // no crop: nothing to orient
        let (partial, _) = mapped_settings("s = { Exposure2012 = 0.5 }", crate::crs::Target::RawAbsolute, 1.5, Orientation::Rotate90, 1.5).unwrap();
        assert!(partial.get("crop").is_none());
    }

    /// Lightroom stores a catalog photo's spots, masks and brush strokes on the stored image; a raw it shows turned
    /// (portrait from a landscape sensor) has them land where Lightroom shows them, at the sizes it shows.
    #[test]
    fn catalog_spots_and_masks_on_a_turned_raw_land_where_lightroom_shows_them() {
        let settings = r#"s = {
            RetouchAreas = { { SpotType = "heal", SourceState = "sourceSetExplicitly", SourceX = 0.6, OffsetY = 0.9,
                Masks = { { What = "Mask/Ellipse", X = 0.69, Y = 0.9, SizeX = 0.02 } } } },
            CircularGradientBasedCorrections = { { What = "Correction", CorrectionAmount = 1, LocalExposure2012 = 0.25,
                CorrectionMasks = { { What = "Mask/CircularGradient", Top = 0.2, Left = 0.1, Bottom = 0.4, Right = 0.3,
                    Angle = 10, Feather = 50, MaskValue = 1 } } } },
            PaintBasedCorrections = { { What = "Correction", LocalExposure2012 = 0.25, CorrectionMasks = {
                { What = "Mask/Paint", Radius = 0.05, CenterWeight = 0, Flow = 1, MaskValue = 1, Dabs = { "d 0.69 0.9" } } } } } }"#;
        let near = |v: &serde_json::Value, x: f64, y: f64| (v["x"].as_f64().unwrap() - x).abs() < 1e-9 && (v["y"].as_f64().unwrap() - y).abs() < 1e-9;
        // a 3:2 sensor, shown a quarter turn counter-clockwise (Lightroom's "DA"): (x, y) → (y, 1 − x)
        let (turned, _) = mapped_settings(settings, crate::crs::Target::RawAbsolute, 2.0 / 3.0, Orientation::Rotate270, 1.5).unwrap();
        let spot = &turned["spots"][0];
        assert!(near(&spot["points"][0], 0.9, 0.31), "{spot}");
        assert!(near(&spot["source_offset"], 0.0, 0.09), "the source turns with it: {spot}");
        assert!((spot["size"].as_f64().unwrap() - 0.02).abs() < 1e-9, "a spot keeps its size on the long edge: {spot}");
        let radial = &turned["masks"][0]["components"][0]["shape"];
        let brush = &turned["masks"][1]["components"][0]["shape"];
        let (radial, brush) = if radial["kind"] == "radial" { (radial, brush) } else { (brush, radial) };
        assert!(near(&radial["center"], 0.3, 0.8), "{radial}");
        // 0.2 of the sensor's width (its long edge) wide → 0.2 of the shown height tall
        let (rx, ry) = (radial["rx"].as_f64().unwrap(), radial["ry"].as_f64().unwrap());
        assert!((rx - 0.2 / 3.0).abs() < 1e-9 && (ry - 0.1).abs() < 1e-9, "{radial}");
        assert!(near(&brush["strokes"][0]["points"][0], 0.9, 0.31), "{brush}");
        // an upright photo keeps them as stored
        let (upright, _) = mapped_settings(settings, crate::crs::Target::RawAbsolute, 1.5, Orientation::Normal, 1.5).unwrap();
        assert!(near(&upright["spots"][0]["points"][0], 0.69, 0.9));
        assert_eq!(upright["masks"].as_array().map(Vec::len), Some(2));
    }

    /// The `crs` corners and angle Lightroom would store for the app crop `g` on a stored image
    /// of aspect `w` (height 1) shown with orientation `o`.
    fn lightroom_crop(g: CropGeometry, o: Orientation, w: f64) -> String {
        let (ow, oh) = if o.swaps_axes() { (1.0, w) } else { (w, 1.0) };
        let to_source = Affine::rotate_about(-g.angle.to_radians(), Point::new(ow / 2.0, oh / 2.0));
        let stored = |x: f64, y: f64| {
            let p = to_source.apply(Point::new(x * ow, y * oh));
            o.inverse().map(p.x, p.y, ow, oh)
        };
        // the rectangle's corners that land top-left and bottom-right on the stored image
        let corners = [stored(g.rect.x0, g.rect.y0), stored(g.rect.x1, g.rect.y0), stored(g.rect.x1, g.rect.y1), stored(g.rect.x0, g.rect.y1)];
        let (tl, br) = (0..4).map(|i| (corners[i], corners[(i + 2) % 4])).find(|(a, b)| a.0 < b.0 && a.1 < b.1).unwrap();
        let angle = if o.to_parts().0 { g.angle } else { -g.angle };
        format!("s = {{ CropLeft = {}, CropTop = {}, CropRight = {}, CropBottom = {}, CropAngle = {angle} }}", tl.0 / w, tl.1, br.0 / w, br.1)
    }

    #[test]
    fn straightened_catalog_crops_round_trip() {
        let g = CropGeometry { rect: Rect::new(0.2, 0.15, 0.7, 0.8), angle: 6.5 };
        for o in [Orientation::Normal, Orientation::Rotate90, Orientation::Rotate270, Orientation::Rotate180, Orientation::FlipH] {
            for angle in [6.5, -6.5] {
                let g = CropGeometry { angle, ..g };
                let (partial, _) = mapped_settings(&lightroom_crop(g, o, 1.5), crate::crs::Target::RawAbsolute, 1.5, o, 1.5).unwrap();
                let got: CropGeometry = serde_json::from_value(partial["crop"]["geometry"].clone()).unwrap();
                let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
                assert!(
                    close(got.angle, g.angle)
                        && [(got.rect.x0, g.rect.x0), (got.rect.y0, g.rect.y0), (got.rect.x1, g.rect.x1), (got.rect.y1, g.rect.y1)]
                            .iter()
                            .all(|&(a, b)| close(a, b)),
                    "{o:?} {angle}: {got:?}"
                );
            }
        }
    }

    #[test]
    fn straightened_catalog_crops_match_lightroom_exports() {
        // Settings and pixel sizes from a real Lightroom Classic catalog (9504 × 6336 stored) and the
        // JPEGs Lightroom exported from it at full size.
        for (settings, o, export) in [
            (
                "s = { CropAngle = -9.34444, CropBottom = 0.802034, CropLeft = 0.05499, CropRight = 0.94501, CropTop = 0.197966 }",
                Orientation::Normal,
                (7725.0, 5150.0),
            ),
            (
                "s = { CropAngle = -1.48964, CropBottom = 0.962457, CropLeft = 0.010429, CropRight = 0.989571, CropTop = 0.037543 }",
                Orientation::Rotate90,
                (6100.0, 9150.0),
            ),
        ] {
            let (partial, _) = mapped_settings(settings, crate::crs::Target::RawAbsolute, 1.5, o, 9504.0 / 6336.0).unwrap();
            let r: Rect = serde_json::from_value(partial["crop"]["geometry"]["rect"].clone()).unwrap();
            let (ow, oh) = if o.swaps_axes() { (6336.0, 9504.0) } else { (9504.0, 6336.0) };
            let (w, h) = (r.width() * ow, r.height() * oh);
            assert!((w - export.0).abs() <= 3.0 && (h - export.1).abs() <= 3.0, "{o:?}: {w:.1} × {h:.1}, Lightroom exported {export:?}");
        }
    }

    /// A cached packet that carries the app's own saved settings with one key that cannot be read is reported once, in the
    /// typed shape (`settingsWarnings`, naming the image and the key) and as one plain line among the warnings, where it used
    /// to be logged twice with a typed entry nothing read; the readable key lands.
    #[test]
    fn a_packets_unreadable_saved_settings_are_reported_once_and_typed() {
        let mut data = sample();
        data.photos.truncate(1);
        data.photos[0].image.remove("masterImage");
        data.photos[0].xmp = lcc_meta::write_xmp(&lcc_meta::Metadata::default(), Some(r#"{"light": "bright", "effects": {"clarity": 40}}"#));
        let image = format!("image {}", data.photos[0].source_id);
        let mut s = crate::Session::new();
        let r = apply(&mut s, data, false).unwrap();
        let typed = r["settingsWarnings"].as_array().expect("the typed warnings");
        assert_eq!(typed.len(), 1, "{r}");
        assert_eq!((typed[0]["code"].as_str(), typed[0]["path"].as_str()), (Some("settingsUnreadable"), Some(image.as_str())), "{r}");
        assert_eq!(typed[0]["fields"], json!(["lc:settings.light"]), "{r}");
        let lines: Vec<_> =
            r["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|w| w.contains("saved develop settings")).collect();
        assert_eq!(lines.len(), 1, "{lines:?}");
        let p = s.catalog.photos().next().unwrap();
        assert_eq!((typed[0]["photo"].as_u64(), p.develop.effects.clarity), (Some(p.id.0), 40.0));
    }

    #[test]
    fn imported_crops_use_the_catalog_orientation() {
        let mut data = sample();
        data.photos.truncate(1);
        data.photos[0].image.remove("masterImage");
        data.photos[0].image.insert("orientation".into(), json!("BC"));
        data.photos[0].settings = "s = { CropLeft = 0.1, CropRight = 0.6, CropTop = 0.2, CropBottom = 0.9 }".into();
        data.photos[0].xmp = String::new();
        let mut s = crate::Session::new();
        apply(&mut s, data, false).unwrap();
        let g = s.catalog.photos().next().unwrap().develop.crop.geometry;
        let r = [g.rect.x0, g.rect.y0, g.rect.x1, g.rect.y1].map(|v| (v * 1e9).round() / 1e9);
        assert_eq!(r, [0.1, 0.1, 0.8, 0.6]);
    }

    /// The XMP a catalog keeps beside a photo's develop text holds its spots and masks on the stored image too: on a
    /// photo Lightroom shows turned they land where it shows them.
    #[test]
    fn catalog_xmp_spots_and_masks_follow_the_catalog_orientation() {
        let mut data = sample();
        data.photos.truncate(1);
        data.photos[0].image.remove("masterImage");
        data.photos[0].image.insert("orientation".into(), json!("DA"));
        data.photos[0].image.insert("fileWidth".into(), json!(3000));
        data.photos[0].image.insert("fileHeight".into(), json!(2000));
        data.photos[0].settings = "s = { Exposure2012 = 0.5 }".into();
        data.photos[0].xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/">
 <crs:RetouchAreas><rdf:Seq><rdf:li><rdf:Description crs:SpotType="clone" crs:SourceState="sourceSetExplicitly" crs:SourceX="0.6" crs:OffsetY="0.9">
  <crs:Masks><rdf:Seq><rdf:li crs:What="Mask/Ellipse" crs:X="0.69" crs:Y="0.9" crs:SizeX="0.02"/></rdf:Seq></crs:Masks>
 </rdf:Description></rdf:li></rdf:Seq></crs:RetouchAreas>
 <crs:CircularGradientBasedCorrections><rdf:Seq><rdf:li><rdf:Description crs:What="Correction" crs:CorrectionAmount="1" crs:LocalExposure2012="0.25">
  <crs:CorrectionMasks><rdf:Seq><rdf:li crs:What="Mask/CircularGradient" crs:Top="0.2" crs:Left="0.1" crs:Bottom="0.4" crs:Right="0.3" crs:Angle="0" crs:Feather="50" crs:MaskValue="1"/></rdf:Seq></crs:CorrectionMasks>
 </rdf:Description></rdf:li></rdf:Seq></crs:CircularGradientBasedCorrections>
</rdf:Description></rdf:RDF></x:xmpmeta>"#
            .into();
        let mut s = crate::Session::new();
        apply(&mut s, data, false).unwrap();
        let p = s.catalog.photos().next().unwrap();
        let near = |a: lcc_geom::Point, x: f64, y: f64| (a.x - x).abs() < 1e-6 && (a.y - y).abs() < 1e-6;
        let spot = p.develop.spots.first().expect("the spot came in");
        // (x, y) of the stored image → (y, 1 − x) shown a quarter turn counter-clockwise
        assert!(near(spot.points[0], 0.9, 0.31), "{spot:?}");
        let offset = spot.source_offset.expect("an explicit source");
        assert!(near(offset, 0.0, 0.09), "the source turns with it: {offset:?}");
        let comp = p.develop.masks.first().and_then(|m| m.components.first()).expect("the radial came in");
        let lcc_develop::MaskShape::Radial { center, .. } = &comp.shape else { panic!("not radial: {:?}", comp.shape) };
        assert!(near(*center, 0.3, 0.8), "{center:?}");
    }

    #[test]
    fn deferred_auto_tone_sentinels_never_become_real_slider_values() {
        let mut data = sample();
        data.photos.truncate(1);
        data.photos[0].image.remove("masterImage");
        data.photos[0].settings =
            "s = { AutoTone = true, Exposure2012 = -999999, Contrast2012 = -999999, Shadows2012 = 65, Temperature = 6150 }".into();
        data.photos[0].xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="-999999" crs:Contrast2012="-999999" crs:Blacks2012="-22"/></rdf:RDF></x:xmpmeta>"#.into();
        let mut s = crate::Session::new();
        let report = apply(&mut s, data, false).unwrap();
        let p = s.catalog.photos().next().unwrap();
        assert_eq!(p.develop.light.exposure, 0.0);
        assert_eq!(p.develop.light.contrast, 0.0);
        assert_eq!(p.develop.light.shadows, 65.0);
        assert_eq!(p.develop.light.blacks, -22.0);
        assert!(report["unmapped"]["2"].as_array().unwrap().iter().any(|v| v.as_str().is_some_and(|v| v.contains("Deferred"))));
        let (partial, _) =
            mapped_settings("s = { Exposure2012 = -5, Contrast2012 = -100 }", crate::crs::Target::RawAbsolute, 1.0, Orientation::Normal, 1.5)
                .unwrap();
        assert_eq!(partial["light"]["exposure"], -5.0);
        assert_eq!(partial["light"]["contrast"], -100.0);
    }

    /// The "not set" value in the cached packet on an older process version's field is no value either: Shadows
    /// (process 2010) is converted to Blacks on reading, so -999999 there came in as Blacks +100 when it was only
    /// stripped after mapping. The develop text still applies.
    #[test]
    fn a_not_set_value_on_an_old_process_field_in_the_cached_packet_is_no_value() {
        let mut data = sample();
        data.photos.truncate(1);
        data.photos[0].image.remove("masterImage");
        data.photos[0].settings = "s = { Exposure2012 = 0.5 }".into();
        // only old-process fields in the packet: a process 2012 field there would make the old ones be ignored anyway
        data.photos[0].xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Shadows="-999999" crs:Brightness=" -999999 "/></rdf:RDF></x:xmpmeta>"#.into();
        let mut s = crate::Session::new();
        apply(&mut s, data, false).unwrap();
        let p = s.catalog.photos().next().unwrap();
        let defaults = p.camera_defaults();
        assert_eq!(p.develop.light.blacks, defaults.light.blacks, "Shadows -999999 is no Blacks value");
        assert_eq!(p.develop.light.shadows, defaults.light.shadows);
        assert_eq!(p.develop.light.exposure, 0.5, "the develop text still applies");
        // and the stripping touches only crs: fields that say "not set"
        let mut d = lcc_meta::parse_xmp(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmlns:xmp="http://ns.adobe.com/xap/1.0/" crs:Shadows="-999999" crs:Blacks2012="-999998" crs:Exposure2012="-999999.5" xmp:Rating="-999999"/></rdf:RDF></x:xmpmeta>"#,
        )
        .unwrap();
        strip_unset_crs_fields(&mut d);
        assert!(!d.properties.contains_key("crs:Shadows"));
        for kept in ["crs:Blacks2012", "crs:Exposure2012", "xmp:Rating"] {
            assert!(d.properties.contains_key(kept), "{kept} was removed: {:?}", d.properties);
        }
    }

    #[test]
    fn wal_checksums_cover_commits_without_materializing_historical_databases() {
        let mut main = vec![0; 512];
        main[16..18].copy_from_slice(&512u16.to_be_bytes());
        assert_eq!(wal_checksum(&[1, 0, 0, 0, 2, 0, 0, 0], false, (0, 0)), (1, 3));
        for big in [false, true] {
            let mut wal = vec![0; 32];
            wal[0..4].copy_from_slice(&(if big { 0x377f0683u32 } else { 0x377f0682u32 }).to_be_bytes());
            wal[4..8].copy_from_slice(&3_007_000u32.to_be_bytes());
            wal[8..12].copy_from_slice(&512u32.to_be_bytes());
            wal[16..20].copy_from_slice(&123u32.to_be_bytes());
            let mut sum = wal_checksum(&wal[..24], big, (0, 0));
            wal[24..28].copy_from_slice(&sum.0.to_be_bytes());
            wal[28..32].copy_from_slice(&sum.1.to_be_bytes());
            for _ in 0..128 {
                let mut frame = vec![0; 536];
                frame[0..4].copy_from_slice(&1u32.to_be_bytes());
                frame[4..8].copy_from_slice(&1u32.to_be_bytes());
                frame[8..12].copy_from_slice(&123u32.to_be_bytes());
                sum = wal_checksum(&frame[..8], big, sum);
                sum = wal_checksum(&frame[24..], big, sum);
                frame[16..20].copy_from_slice(&sum.0.to_be_bytes());
                frame[20..24].copy_from_slice(&sum.1.to_be_bytes());
                wal.extend(frame);
            }
            assert_eq!(committed_wal_len(&main, &wal).unwrap(), wal.len());
            let end = wal.len();
            wal[end - 1] ^= 1;
            assert_eq!(committed_wal_len(&main, &wal).unwrap(), end - 536);
            wal[24] ^= 1;
            assert!(committed_wal_len(&main, &wal).is_err());
            main[17] = 0;
            assert!(committed_wal_len(&main, &wal).is_err());
            main[16..18].copy_from_slice(&512u16.to_be_bytes());
        }
    }

    fn smart_sample(content: &str) -> CatalogImport {
        let mut data = sample();
        data.collections.push(row(json!({"id_local":11,"name":"Best","creationId":"com.adobe.ag.library.smart_collection"})));
        data.members.push(row(json!({"collection":11,"image":1})));
        data.collection_content = vec![row(json!({"collection":11,"owningModule":"ag.library.smart_collection","content":content}))];
        data
    }
    const SUPPORTED: &str = "s = { { criteria = \"rating\", operation = \">=\", value = 4 }, combine = \"intersect\" }";
    const UNSUPPORTED: &str = "s = { { criteria = \"metadataStatus\", operation = \"==\", value = \"x\" } }";
    #[test]
    fn reimport_keeps_an_earlier_static_album_static_and_merges_its_membership() {
        let dir = std::env::temp_dir().join(format!("app-lrcat-reimport_keeps_an_earlie-{}", std::process::id()));
        let mut s = crate::Session::new();
        s.open_library(&dir, false).unwrap();
        let r = apply(&mut s, smart_sample(UNSUPPORTED), false).unwrap();
        assert_eq!((r["smartAlbums"].as_u64(), r["smartAsStatic"].as_u64()), (Some(0), Some(1)));
        let albums = s.catalog.albums().count();
        let mut data = smart_sample(SUPPORTED);
        data.members.push(row(json!({"collection":11,"image":2})));
        let r = apply(&mut s, data.clone(), false).unwrap();
        assert_eq!((r["smartAlbums"].as_u64(), r["smartAsStatic"].as_u64(), r["smartKept"].as_u64()), (Some(0), Some(1), Some(0)));
        assert!(
            r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().is_some_and(|w| w.starts_with("Best:") && w.contains("stays static"))),
            "{}",
            r["warnings"]
        );
        let best = s.catalog.albums().find(|a| a.name == "Best").unwrap();
        assert!(!best.is_smart());
        assert_eq!(best.photos.len(), 2, "new membership merged");
        // Repeating the import creates no duplicates.
        apply(&mut s, data, false).unwrap();
        assert_eq!(s.catalog.albums().count(), albums);
        assert_eq!(s.catalog.albums().find(|a| a.name == "Best").unwrap().photos.len(), 2);
        s.close_library().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn reimport_preserves_user_edited_smart_rules() {
        let dir = std::env::temp_dir().join(format!("app-lrcat-reimport_preserves_user_-{}", std::process::id()));
        let mut s = crate::Session::new();
        s.open_library(&dir, false).unwrap();
        let r = apply(&mut s, smart_sample(SUPPORTED), false).unwrap();
        assert_eq!(r["smartAlbums"], 1);
        let albums = s.catalog.albums().count();
        let id = s.catalog.albums().find(|a| a.name == "Best").unwrap().id;
        let edited = lcc_catalog::Filter { rating: 2, ..Default::default() };
        s.commit("Edit rules", Op::SetAlbumRules { id, rules: Box::new(edited.clone()) }).unwrap();
        let r = apply(&mut s, smart_sample(SUPPORTED), false).unwrap();
        assert_eq!((r["smartAlbums"].as_u64(), r["smartAsStatic"].as_u64(), r["smartKept"].as_u64()), (Some(1), Some(0), Some(1)));
        let best = s.catalog.album(id).unwrap();
        assert_eq!(best.smart.as_deref().map(|f| f.rating), Some(2));
        assert_eq!(s.catalog.albums().count(), albums);
        s.close_library().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
    /// A smart collection with a Collection rule, as Lightroom stores it.
    fn smart_collection(data: &mut CatalogImport, id: i64, name: &str, op: &str, value: &str) {
        data.collections.push(row(json!({"id_local":id,"name":name,"creationId":"com.adobe.ag.library.smart_collection"})));
        let content = format!("s = {{ {{ criteria = \"collection\", operation = \"{op}\", value = \"{value}\" }}, combine = \"intersect\" }}");
        data.collection_content.push(row(json!({"collection":id,"owningModule":"ag.library.smart_collection","content":content})));
    }
    #[test]
    fn collection_rules_match_ordinary_collections_only() {
        let mut s = crate::Session::new();
        let mut data = sample();
        data.collections.push(row(json!({"id_local":13,"name":"Trip 2024","creationId":"com.adobe.ag.library.collection"})));
        data.members.push(row(json!({"collection":13,"image":1})));
        // Each matches its own name and the other's ("collection" holds both letters); of the ordinary collections,
        // "e" matches Keepers and "i" Trip 2024 (Travel is a set).
        smart_collection(&mut data, 20, "In a collection 'e'", "all", "e");
        smart_collection(&mut data, 21, "In a collection 'i'", "all", "i");
        // matches Trip 2024 and its own name
        smart_collection(&mut data, 22, "Trip picks", "beginsWith", "trip");
        let r = apply(&mut s, data, false).expect("the catalog imports");
        assert_eq!((r["smartAlbums"].as_u64(), r["smartAsStatic"].as_u64()), (Some(3), Some(0)), "{}", r["warnings"]);
        assert_eq!(s.catalog.photos().count(), 2);
        let (keepers, trip) = (album_named(&s, "Keepers").id, album_named(&s, "Trip 2024").id);
        for (name, tests) in [("In a collection 'e'", keepers), ("In a collection 'i'", trip), ("Trip picks", trip)] {
            let album = album_named(&s, name);
            let tested = album.smart.as_deref().map(lcc_catalog::Filter::albums_tested);
            assert_eq!(tested, Some(vec![tests]), "“{name}” is a smart album testing only the ordinary collection its rule matches");
        }
        // Trip picks finds Trip 2024's photo, as in Lightroom
        let picks = album_named(&s, "Trip picks").id;
        assert_eq!(s.catalog.album_photos(picks), s.catalog.album_photos(trip));
        assert_eq!(s.catalog.album_photos(trip).len(), 1);
    }
    #[test]
    fn a_collection_rule_matching_only_smart_collections_matches_nothing() {
        let mut s = crate::Session::new();
        let mut data = sample();
        smart_collection(&mut data, 20, "In a collection 'e'", "all", "e");
        smart_collection(&mut data, 21, "Smart ones", "beginsWith", "in a");
        data.members.push(row(json!({"collection":21,"image":1})));
        let r = apply(&mut s, data, false).expect("the catalog imports");
        assert_eq!((r["smartAlbums"].as_u64(), r["smartAsStatic"].as_u64()), (Some(1), Some(1)), "{}", r["warnings"]);
        assert!(
            r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().is_some_and(|w| w.starts_with("Smart ones:")
                && w.contains("matches no imported collection")
                && w.contains("imported current membership"))),
            "{}",
            r["warnings"]
        );
        let smart_ones = album_named(&s, "Smart ones");
        assert!(!smart_ones.is_smart() && smart_ones.photos.len() == 1, "falls back to a static album with its current members");
    }
    #[test]
    fn a_smart_collection_that_would_include_itself_falls_back_alone() {
        let dir = std::env::temp_dir().join(format!("app-lrcat-a_smart_collection_that-{}", std::process::id()));
        let mut s = crate::Session::new();
        s.open_library(&dir, false).unwrap();
        let mut data = sample();
        smart_collection(&mut data, 11, "Best", "beginsWith", "keep");
        data.members.push(row(json!({"collection":11,"image":1})));
        let r = apply(&mut s, data.clone(), false).unwrap();
        assert_eq!(r["smartAlbums"], 1);
        // A damaged library: Best's album is deleted, and Keepers' album is a smart album testing the id the reimport
        // gives Best, which tests Keepers.
        let best = album_named(&s, "Best").id;
        s.commit("Delete", Op::RemoveAlbum { id: best }).unwrap();
        let next = lcc_catalog::AlbumId(s.catalog.alloc_album_id().0 + 1);
        let mut keepers = album_named(&s, "Keepers").clone();
        let rules = lcc_catalog::RuleSet {
            mode: lcc_catalog::Match::All,
            rules: vec![lcc_catalog::Rule::Field { field: "album".into(), op: "is".into(), value: json!(next) }],
        };
        keepers.smart = Some(Box::new(lcc_catalog::Filter { rule_set: Some(rules), ..Default::default() }));
        keepers.photos.clear();
        s.catalog.apply(Op::RemoveAlbum { id: keepers.id }).unwrap();
        s.catalog.apply(Op::AddAlbum { album: keepers }).unwrap();
        let albums = s.catalog.albums().count();
        let r = apply(&mut s, data, false).expect("the rest of the catalog imports");
        assert_eq!((r["smartAlbums"].as_u64(), r["smartAsStatic"].as_u64()), (Some(0), Some(1)), "{}", r["warnings"]);
        assert!(
            r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().is_some_and(|w| w.starts_with("Best:") && w.contains("include itself"))),
            "{}",
            r["warnings"]
        );
        let best = album_named(&s, "Best");
        assert_eq!(best.id, next);
        assert!(!best.is_smart() && best.photos.len() == 1, "Best keeps its members as a static album");
        assert_eq!(s.catalog.albums().count(), albums + 1);
        assert_eq!(s.catalog.photos().count(), 2);
        s.close_library().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn a_loop_through_a_smart_collection_of_the_same_import_falls_back_alone() {
        let dir = std::env::temp_dir().join(format!("app-lrcat-a_loop_through_a_smart-{}", std::process::id()));
        let mut s = crate::Session::new();
        s.open_library(&dir, false).unwrap();
        let mut data = sample();
        data.collections.push(row(json!({"id_local":13,"name":"Trip 2024","creationId":"com.adobe.ag.library.collection"})));
        apply(&mut s, data.clone(), false).unwrap();
        // A damaged library: the albums of Keepers and Trip 2024 are smart albums testing the ids the next import gives
        // Best and Picks. Best tests Keepers (→ Picks), and Picks tests Trip 2024 (→ Best), added just before it.
        smart_collection(&mut data, 11, "Best", "beginsWith", "keep");
        smart_collection(&mut data, 12, "Picks", "beginsWith", "trip");
        data.members.push(row(json!({"collection":12,"image":1})));
        let first = s.catalog.alloc_album_id().0 + 1;
        let (best, picks) = (lcc_catalog::AlbumId(first), lcc_catalog::AlbumId(first + 1));
        for (name, tests) in [("Keepers", picks), ("Trip 2024", best)] {
            let mut album = album_named(&s, name).clone();
            let rules = lcc_catalog::RuleSet {
                mode: lcc_catalog::Match::All,
                rules: vec![lcc_catalog::Rule::Field { field: "album".into(), op: "is".into(), value: json!(tests) }],
            };
            album.smart = Some(Box::new(lcc_catalog::Filter { rule_set: Some(rules), ..Default::default() }));
            album.photos.clear();
            s.catalog.apply(Op::RemoveAlbum { id: album.id }).unwrap();
            s.catalog.apply(Op::AddAlbum { album }).unwrap();
        }
        let r = apply(&mut s, data, false).expect("the rest of the catalog imports");
        assert_eq!((r["smartAlbums"].as_u64(), r["smartAsStatic"].as_u64()), (Some(1), Some(1)), "{}", r["warnings"]);
        assert_eq!((album_named(&s, "Best").id, album_named(&s, "Picks").id), (best, picks));
        assert!(album_named(&s, "Best").is_smart());
        let picks = album_named(&s, "Picks");
        assert!(!picks.is_smart() && picks.photos.len() == 1, "Picks keeps its members as a static album");
        assert!(
            r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().is_some_and(|w| w.starts_with("Picks:") && w.contains("include itself"))),
            "{}",
            r["warnings"]
        );
        s.close_library().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn persistent_reimport_keeps_copy_and_collection_ids_and_capture_time() {
        let dir = std::env::temp_dir().join(format!("app-lrcat-reimport-{}", std::process::id()));
        let mut s = crate::Session::new();
        s.open_library(&dir, false).unwrap();
        let mut data = sample();
        data.collections.reverse(); // Parent must be committed before its child regardless of row order.
        let first = apply(&mut s, data.clone(), false).unwrap();
        s.close_library().unwrap();
        s.open_library(&dir, false).unwrap();
        let id = PhotoId(first["mapping"]["1"].as_u64().unwrap());
        s.commit("Changed time", Op::SetCaptured { id, captured: None }).unwrap();
        let second = apply(&mut s, data, true).unwrap();
        assert_eq!(first["mapping"], second["mapping"]);
        assert_eq!(first["imported"], 2);
        assert_eq!(second["imported"], 0, "reimport updates records instead of adding them");
        assert_eq!(second["missing"].as_array().unwrap().len(), 1, "offline originals are reported on reimport too");
        assert_eq!(second["library"], dir.to_string_lossy().as_ref());
        assert_eq!(s.catalog.len(), 2);
        assert_eq!(s.catalog.albums().count(), 2);
        assert_eq!(s.catalog.photo(id).unwrap().captured.as_deref(), Some("2024-01-16T12:34:56"));
        s.close_library().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An import index past the old 16 MiB limit is read and written again, so a re-import of a large catalog still
    /// finds every photo, copy and album it made before and adds none twice (issue #1312).
    #[test]
    fn reimport_with_an_index_past_sixteen_mib_adds_nothing_twice() {
        let dir = std::env::temp_dir().join(format!("app-lrcat-big-index-{}", std::process::id()));
        let mut s = crate::Session::new();
        s.open_library(&dir, false).unwrap();
        let data = sample();
        let first = apply(&mut s, data.clone(), false).unwrap();
        let index_path = dir.join("Interop/lightroom-index.json");
        let mut index: ImportIndex = serde_json::from_slice(&std::fs::read(&index_path).unwrap()).unwrap();
        let (photos, albums) = (s.catalog.len(), s.catalog.albums().count());
        // entries a catalog of ~400,000 photos would leave (other sources, so they map nothing here)
        for n in 0..400_000u64 {
            index.photos.insert(format!("lr:/elsewhere/archive.lrcat:{n:012}"), 1_000_000 + n);
        }
        let padded = serde_json::to_vec(&index).unwrap();
        assert!(padded.len() > 16 * 1024 * 1024, "{} bytes", padded.len());
        std::fs::write(&index_path, padded).unwrap();
        let second = apply(&mut s, data, true).unwrap();
        assert_eq!(first["mapping"], second["mapping"]);
        assert_eq!(second["imported"], 0, "nothing is added twice");
        assert_eq!((s.catalog.len(), s.catalog.albums().count()), (photos, albums));
        let kept = load_index(Some(&index_path)).unwrap();
        assert!(kept.photos.len() > 400_000, "the large index was written back whole");
        s.close_library().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A hostile index (not JSON, or the wrong shape) is an error naming it, never a panic.
    #[test]
    fn a_hostile_import_index_is_an_error() {
        let dir = std::env::temp_dir().join(format!("app-lrcat-bad-index-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lightroom-index.json");
        for bytes in [&b"\xff\xfe{"[..], b"[1,2,3]", b"{\"photos\":{\"a\":-1}}", b""] {
            std::fs::write(&path, bytes).unwrap();
            assert!(load_index(Some(&path)).is_err(), "{bytes:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    // Construct a small SQLite fixture from public file-format records, never private media.
    fn varint(mut n: u64) -> Vec<u8> {
        let mut out = vec![(n & 127) as u8];
        n >>= 7;
        while n > 0 {
            out.push((n & 127) as u8 | 128);
            n >>= 7;
        }
        out.reverse();
        out
    }
    fn record(values: &[SqlValue]) -> Vec<u8> {
        let mut header = Vec::new();
        let mut body = Vec::new();
        for value in values {
            let serial = match value {
                SqlValue::Null => 0,
                SqlValue::Integer(n) => {
                    body.extend(n.to_be_bytes());
                    6
                }
                SqlValue::Text(s) => {
                    body.extend(s.as_bytes());
                    13 + 2 * s.len() as u64
                }
                SqlValue::Real(n) => {
                    body.extend(n.to_be_bytes());
                    7
                }
                SqlValue::Blob(b) => {
                    body.extend(b);
                    12 + 2 * b.len() as u64
                }
            };
            header.extend(varint(serial));
        }
        let mut out = varint(1 + header.len() as u64);
        out.extend(header);
        out.extend(body);
        out
    }
    fn leaf(page: &mut [u8], offset: usize, rows: &[Vec<SqlValue>]) {
        page[offset] = 13;
        page[offset + 3..offset + 5].copy_from_slice(&(rows.len() as u16).to_be_bytes());
        let mut end = page.len();
        for (i, values) in rows.iter().enumerate() {
            let payload = record(values);
            let mut cell = varint(payload.len() as u64);
            cell.extend(varint(i as u64 + 1));
            cell.extend(payload);
            end -= cell.len();
            page[end..end + cell.len()].copy_from_slice(&cell);
            page[offset + 8 + i * 2..offset + 10 + i * 2].copy_from_slice(&(end as u16).to_be_bytes());
        }
        page[offset + 5..offset + 7].copy_from_slice(&(end as u16).to_be_bytes());
    }

    fn leaf_one(page: &mut [u8], offset: usize, rowid: u64, values: &[SqlValue]) {
        let payload = record(values);
        let mut cell = varint(payload.len() as u64);
        cell.extend(varint(rowid));
        cell.extend(payload);
        let end = page.len() - cell.len();
        page[offset] = 13;
        page[offset + 3..offset + 5].copy_from_slice(&1u16.to_be_bytes());
        page[end..end + cell.len()].copy_from_slice(&cell);
        page[offset + 5..offset + 7].copy_from_slice(&(end as u16).to_be_bytes());
        page[offset + 8..offset + 10].copy_from_slice(&(end as u16).to_be_bytes());
    }

    /// A one-row-per-table SQLite file: `(name, columns, row)` each.
    fn native_catalog(tables: &[(&str, &str, Vec<SqlValue>)]) -> Vec<u8> {
        native_catalog_with_last_table_page(tables, None)
    }
    /// [`native_catalog`] whose last table claims `last_page` as its root page.
    fn native_catalog_with_last_table_page(tables: &[(&str, &str, Vec<SqlValue>)], last_page: Option<i64>) -> Vec<u8> {
        let tables: Vec<_> = tables.iter().map(|(name, columns, row)| (*name, *columns, vec![row.clone()])).collect();
        native_catalog_rows(&tables, last_page)
    }
    /// A SQLite file with one leaf page per table: `(name, columns, rows)` each. `last_page` overrides the last
    /// table's root page.
    pub(crate) fn native_catalog_rows(tables: &[(&str, &str, Vec<Vec<SqlValue>>)], last_page: Option<i64>) -> Vec<u8> {
        use SqlValue::{Integer as I, Text as T};
        let pages = tables.len() + 1;
        let mut bytes = vec![0u8; pages * 2048];
        bytes[..16].copy_from_slice(b"SQLite format 3\0");
        bytes[16..18].copy_from_slice(&2048u16.to_be_bytes());
        bytes[18] = 1;
        bytes[19] = 1;
        bytes[21] = 64;
        bytes[22] = 32;
        bytes[23] = 32;
        bytes[28..32].copy_from_slice(&(pages as u32).to_be_bytes());
        bytes[44..48].copy_from_slice(&4u32.to_be_bytes());
        bytes[56..60].copy_from_slice(&1u32.to_be_bytes());
        let mut schema = Vec::new();
        for (i, (name, columns, rows)) in tables.iter().enumerate() {
            schema.push(vec![
                T("table".into()),
                T((*name).into()),
                T((*name).into()),
                I(if i + 1 == tables.len() { last_page.unwrap_or(i as i64 + 2) } else { i as i64 + 2 }),
                T(format!("CREATE TABLE {name} ({columns})")),
            ]);
            leaf(&mut bytes[(i + 1) * 2048..(i + 2) * 2048], 0, rows);
        }
        leaf(&mut bytes[..2048], 100, &schema);
        bytes
    }

    fn photo_tables(root: (&str, &str)) -> Vec<(&'static str, &'static str, Vec<SqlValue>)> {
        use SqlValue::{Integer as I, Null as N, Text as T};
        vec![
            (
                "AgLibraryRootFolder",
                "id_local INTEGER PRIMARY KEY, absolutePath, name, relativePathFromCatalog",
                vec![N, T(root.0.into()), T("Photos".into()), T(root.1.into())],
            ),
            ("AgLibraryFolder", "id_local INTEGER PRIMARY KEY, rootFolder, pathFromRoot", vec![N, I(1), T("Photos/".into())]),
            ("AgLibraryFile", "id_local INTEGER PRIMARY KEY, folder, idx_filename", vec![N, I(1), T("test.ARW".into())]),
            (
                "Adobe_images",
                "id_local INTEGER PRIMARY KEY, id_global, rootFile, fileFormat, fileWidth, fileHeight, rating, pick",
                vec![N, T("fixture-image".into()), I(1), T("ARW".into()), I(20), I(10), I(5), I(1)],
            ),
        ]
    }

    struct SparseCatalogFixture {
        path: PathBuf,
        keep: bool,
    }

    impl Drop for SparseCatalogFixture {
        fn drop(&mut self) {
            if self.keep {
                return;
            }
            for suffix in ["", "-wal", "-shm", "-journal"] {
                let path = PathBuf::from(format!("{}{suffix}", self.path.display()));
                let _ = std::fs::remove_file(path);
            }
        }
    }

    fn sparse_catalog_fixture(large: bool) -> SparseCatalogFixture {
        sparse_catalog_fixture_with_optional_wal_table(large, None)
    }

    fn sparse_catalog_fixture_with_optional_wal_table(large: bool, optional_wal_table: Option<&str>) -> SparseCatalogFixture {
        use std::io::{Seek, SeekFrom, Write};

        fn write_page(file: &mut std::fs::File, page_id: u32, page: &[u8], page_size: u64) {
            let offset = u64::from(page_id - 1).checked_mul(page_size).expect("fixture page offset");
            file.seek(SeekFrom::Start(offset)).expect("seek fixture page");
            file.write_all(page).expect("write fixture page");
        }

        static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);
        const PAGE_SIZE: usize = 4096;
        const LOCK_BYTE_PAGE: u32 = 262_145;
        let page_count = if large {
            262_160
        } else if optional_wal_table.is_some() {
            7
        } else {
            6
        };
        let scratch = lcc_brand::env_os("TEST_SCRATCH").or_else(|| std::env::var_os("TMPDIR")).map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let scratch = scratch.join("app-lrcat-fixtures");
        std::fs::create_dir_all(&scratch).expect("create fixture scratch directory");
        let sequence = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let path = scratch.join(format!("synthetic-{}-{sequence}.lrcat", std::process::id()));
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).expect("create new synthetic catalog");
        drop(file);

        if large && cfg!(windows) {
            let set_sparse = std::process::Command::new("C:/Windows/System32/fsutil.exe")
                .args(["sparse", "setflag"])
                .arg(&path)
                .output()
                .expect("run fsutil sparse setflag on new synthetic fixture");
            assert!(set_sparse.status.success(), "fsutil sparse setflag failed: {}", String::from_utf8_lossy(&set_sparse.stderr));
            // fsutil's own answer is in the system's language; the file attribute isn't
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_SPARSE_FILE: u32 = 0x200;
                let attributes = std::fs::metadata(&path).expect("read synthetic fixture attributes").file_attributes();
                assert!(attributes & FILE_ATTRIBUTE_SPARSE_FILE != 0, "synthetic fixture is not sparse (attributes {attributes:#x})");
            }
        }

        let mut file = std::fs::OpenOptions::new().write(true).open(&path).expect("open synthetic catalog");
        let length = u64::from(page_count).checked_mul(PAGE_SIZE as u64).expect("fixture length");
        file.set_len(length).expect("extend synthetic catalog sparsely");

        let tables = [
            (
                "AgLibraryRootFolder",
                "id_local INTEGER PRIMARY KEY, absolutePath",
                vec![SqlValue::Null, SqlValue::Text(scratch.join("synthetic-originals").to_string_lossy().into_owned())],
            ),
            (
                "AgLibraryFolder",
                "id_local INTEGER PRIMARY KEY, rootFolder, pathFromRoot",
                vec![SqlValue::Null, SqlValue::Integer(1), SqlValue::Text("Photos".into())],
            ),
            (
                "AgLibraryFile",
                "id_local INTEGER PRIMARY KEY, folder, idx_filename",
                vec![SqlValue::Null, SqlValue::Integer(1), SqlValue::Text("test.ARW".into())],
            ),
            (
                "Adobe_images",
                "id_local INTEGER PRIMARY KEY, id_global, rootFile, fileFormat, fileWidth, fileHeight, rating, pick",
                vec![
                    SqlValue::Null,
                    SqlValue::Text("synthetic-large-catalog-uuid".into()),
                    SqlValue::Integer(1),
                    SqlValue::Text("ARW".into()),
                    SqlValue::Integer(6000),
                    SqlValue::Integer(4000),
                    SqlValue::Integer(5),
                    SqlValue::Integer(1),
                ],
            ),
        ];
        let mut schema = Vec::new();
        for (index, (name, columns, row)) in tables.iter().enumerate() {
            let rootpage = match index {
                3 if large => page_count,
                3 => 5,
                _ => index as u32 + 2,
            };
            schema.push(vec![
                SqlValue::Text("table".into()),
                SqlValue::Text((*name).into()),
                SqlValue::Text((*name).into()),
                SqlValue::Integer(i64::from(rootpage)),
                SqlValue::Text(format!("CREATE TABLE {name} ({columns})")),
            ]);
            let mut page = vec![0u8; PAGE_SIZE];
            leaf(&mut page, 0, std::slice::from_ref(row));
            write_page(&mut file, rootpage, &page, PAGE_SIZE as u64);
        }

        let keyword_root = if large { page_count - 1 } else { 6 };
        schema.push(vec![
            SqlValue::Text("table".into()),
            SqlValue::Text("AgLibraryKeyword".into()),
            SqlValue::Text("AgLibraryKeyword".into()),
            SqlValue::Integer(i64::from(keyword_root)),
            SqlValue::Text("CREATE TABLE AgLibraryKeyword (id_local INTEGER PRIMARY KEY, name, parent)".into()),
        ]);
        if let Some(name) = optional_wal_table {
            let (columns, _) = match name {
                "Adobe_imageDevelopSettings" => ("image INTEGER, text", vec![SqlValue::Integer(1), SqlValue::Text("s = {}".into())]),
                "Adobe_AdditionalMetadata" => ("image INTEGER, xmp BLOB", vec![SqlValue::Integer(1), SqlValue::Null]),
                _ => panic!("unsupported synthetic optional table {name}"),
            };
            schema.push(vec![
                SqlValue::Text("table".into()),
                SqlValue::Text(name.into()),
                SqlValue::Text(name.into()),
                SqlValue::Integer(i64::from(page_count)),
                SqlValue::Text(format!("CREATE TABLE {name} ({columns})")),
            ]);
        }
        let keyword_rows = [
            vec![SqlValue::Null, SqlValue::Text("Synthetic one".into()), SqlValue::Null],
            vec![SqlValue::Null, SqlValue::Text("Synthetic two".into()), SqlValue::Integer(1)],
        ];
        if large {
            let left_page_id = page_count - 2;
            let right_page_id = page_count - 3;
            let mut interior = vec![0u8; PAGE_SIZE];
            interior[0] = 0x05;
            interior[3..5].copy_from_slice(&1u16.to_be_bytes());
            let cell_at = PAGE_SIZE - 5;
            interior[5..7].copy_from_slice(&(cell_at as u16).to_be_bytes());
            interior[8..12].copy_from_slice(&right_page_id.to_be_bytes());
            interior[12..14].copy_from_slice(&(cell_at as u16).to_be_bytes());
            interior[cell_at..cell_at + 4].copy_from_slice(&left_page_id.to_be_bytes());
            interior[cell_at + 4] = 1;
            write_page(&mut file, keyword_root, &interior, PAGE_SIZE as u64);
            let mut left_page = vec![0u8; PAGE_SIZE];
            leaf_one(&mut left_page, 0, 1, &keyword_rows[0]);
            write_page(&mut file, left_page_id, &left_page, PAGE_SIZE as u64);
            let mut right_page = vec![0u8; PAGE_SIZE];
            leaf_one(&mut right_page, 0, 2, &keyword_rows[1]);
            write_page(&mut file, right_page_id, &right_page, PAGE_SIZE as u64);
        } else {
            let mut page = vec![0u8; PAGE_SIZE];
            leaf(&mut page, 0, &keyword_rows);
            write_page(&mut file, keyword_root, &page, PAGE_SIZE as u64);
        }

        let mut free_count = 0u32;
        for page_id in 5..page_count {
            if large && page_id != LOCK_BYTE_PAGE && page_id < page_count - 3 {
                free_count += 1;
            }
        }
        let first_trunk: u32 = if free_count == 0 { 0 } else { 5 };
        let mut free_pages = (5..page_count).filter(|page_id| large && *page_id != LOCK_BYTE_PAGE && *page_id < page_count - 3);
        let mut trunk = free_pages.next();
        while let Some(trunk_page) = trunk {
            let mut leaves = Vec::with_capacity(1018);
            for _ in 0..1018 {
                let Some(page_id) = free_pages.next() else { break };
                leaves.push(page_id);
            }
            let next_trunk = free_pages.next();
            let mut page = vec![0u8; PAGE_SIZE];
            page[..4].copy_from_slice(&next_trunk.unwrap_or(0).to_be_bytes());
            page[4..8].copy_from_slice(&(leaves.len() as u32).to_be_bytes());
            for (index, page_id) in leaves.iter().enumerate() {
                let at = 8 + index * 4;
                page[at..at + 4].copy_from_slice(&page_id.to_be_bytes());
            }
            write_page(&mut file, trunk_page, &page, PAGE_SIZE as u64);
            trunk = next_trunk;
        }

        let mut header_page = vec![0u8; PAGE_SIZE];
        header_page[..16].copy_from_slice(b"SQLite format 3\0");
        header_page[16..18].copy_from_slice(&(PAGE_SIZE as u16).to_be_bytes());
        header_page[18] = 1;
        header_page[19] = 1;
        header_page[21] = 64;
        header_page[22] = 32;
        header_page[23] = 32;
        header_page[24..28].copy_from_slice(&1u32.to_be_bytes());
        header_page[28..32].copy_from_slice(&page_count.to_be_bytes());
        header_page[32..36].copy_from_slice(&first_trunk.to_be_bytes());
        header_page[36..40].copy_from_slice(&free_count.to_be_bytes());
        header_page[40..44].copy_from_slice(&1u32.to_be_bytes());
        header_page[44..48].copy_from_slice(&4u32.to_be_bytes());
        header_page[56..60].copy_from_slice(&1u32.to_be_bytes());
        header_page[92..96].copy_from_slice(&1u32.to_be_bytes());
        leaf(&mut header_page, 100, &schema);
        write_page(&mut file, 1, &header_page, PAGE_SIZE as u64);
        file.sync_all().expect("flush synthetic catalog");
        drop(file);

        SparseCatalogFixture { path, keep: large && lcc_brand::env_is_set("KEEP_SPARSE_FIXTURE") }
    }

    fn optional_wal_fixture(table_name: &str) -> SparseCatalogFixture {
        use std::io::Write;

        const PAGE_SIZE: usize = 4096;
        const PAGE_ID: u32 = 7;
        const SALT: (u32, u32) = (0x1234_5678, 0x9abc_def0);

        let fixture = sparse_catalog_fixture_with_optional_wal_table(false, Some(table_name));
        let row = match table_name {
            "Adobe_imageDevelopSettings" => vec![SqlValue::Integer(1), SqlValue::Text("s = {}".into())],
            "Adobe_AdditionalMetadata" => vec![SqlValue::Integer(1), SqlValue::Null],
            _ => panic!("unsupported synthetic optional table {table_name}"),
        };
        let mut page = vec![0u8; PAGE_SIZE];
        leaf_one(&mut page, 0, 1, &row);

        let mut wal = vec![0u8; 32];
        wal[..4].copy_from_slice(&0x377f0682u32.to_be_bytes());
        wal[4..8].copy_from_slice(&3_007_000u32.to_be_bytes());
        wal[8..12].copy_from_slice(&(PAGE_SIZE as u32).to_be_bytes());
        wal[16..20].copy_from_slice(&SALT.0.to_be_bytes());
        wal[20..24].copy_from_slice(&SALT.1.to_be_bytes());
        let mut checksum = wal_checksum(&wal[..24], false, (0, 0));
        wal[24..28].copy_from_slice(&checksum.0.to_be_bytes());
        wal[28..32].copy_from_slice(&checksum.1.to_be_bytes());

        let mut frame = [0u8; 24];
        frame[..4].copy_from_slice(&PAGE_ID.to_be_bytes());
        frame[4..8].copy_from_slice(&PAGE_ID.to_be_bytes());
        frame[8..12].copy_from_slice(&SALT.0.to_be_bytes());
        frame[12..16].copy_from_slice(&SALT.1.to_be_bytes());
        checksum = wal_checksum(&frame[..8], false, checksum);
        checksum = wal_checksum(&page, false, checksum);
        frame[16..20].copy_from_slice(&checksum.0.to_be_bytes());
        frame[20..24].copy_from_slice(&checksum.1.to_be_bytes());
        wal.extend(frame);
        wal.extend(page);

        let wal_path = PathBuf::from(format!("{}-wal", fixture.path.display()));
        let mut writer = std::fs::OpenOptions::new().write(true).create_new(true).open(&wal_path).expect("create synthetic optional-table WAL");
        writer.write_all(&wal).expect("write synthetic optional-table WAL");
        writer.sync_all().expect("flush synthetic optional-table WAL");
        fixture
    }

    fn mutate_optional_wal_frame_page_id(path: &Path) {
        use std::io::{Seek, SeekFrom, Write};

        let wal_path = PathBuf::from(format!("{}-wal", path.display()));
        let mut wal = std::fs::OpenOptions::new().read(true).write(true).open(wal_path).expect("open synthetic WAL for indexed-frame mutation");
        let modified = wal.metadata().expect("read synthetic WAL timestamp").modified().expect("synthetic WAL modification time");
        wal.seek(SeekFrom::Start(32)).expect("seek indexed synthetic WAL frame");
        wal.write_all(&8u32.to_be_bytes()).expect("change indexed synthetic WAL page id");
        wal.sync_all().expect("flush indexed synthetic WAL mutation");
        wal.set_times(std::fs::FileTimes::new().set_modified(modified)).expect("restore synthetic WAL modification time");
        wal.sync_all().expect("flush restored synthetic WAL timestamp");
    }

    fn truncate_optional_wal_after_database_init(path: &Path) {
        let wal_path = PathBuf::from(format!("{}-wal", path.display()));
        let wal = std::fs::OpenOptions::new().write(true).open(wal_path).expect("open synthetic WAL for injected source-read failure");
        wal.set_len(32).expect("truncate synthetic WAL after its index was built");
    }

    fn remove_wal_after_database_init(path: &Path) {
        std::fs::remove_file(format!("{}-wal", path.display())).expect("delete synthetic WAL after database initialization");
    }

    fn reset_wal_after_database_init(path: &Path) {
        use std::io::{Seek, SeekFrom, Write};
        let wal_path = PathBuf::from(format!("{}-wal", path.display()));
        let mut wal = std::fs::OpenOptions::new().write(true).open(wal_path).expect("open synthetic WAL for reset");
        let modified = wal.metadata().expect("read WAL timestamp before reset").modified().expect("WAL modification timestamp");
        wal.seek(SeekFrom::Start(16)).expect("seek WAL salt fields");
        wal.write_all(&[0u8; 8]).expect("reset WAL salts");
        wal.sync_all().expect("flush WAL reset");
        wal.set_times(std::fs::FileTimes::new().set_modified(modified)).expect("restore WAL timestamp after reset");
        wal.sync_all().expect("flush restored WAL timestamp");
    }

    fn grow_wal_after_database_init(path: &Path) {
        use std::io::Write;
        let wal_path = PathBuf::from(format!("{}-wal", path.display()));
        let mut wal = std::fs::OpenOptions::new().append(true).open(wal_path).expect("open synthetic WAL for growth");
        wal.write_all(&[0x5a]).expect("append synthetic WAL tail");
        wal.sync_all().expect("flush WAL growth");
    }

    fn truncate_wal_after_database_init(path: &Path) {
        let wal_path = PathBuf::from(format!("{}-wal", path.display()));
        std::fs::OpenOptions::new()
            .write(true)
            .open(wal_path)
            .expect("open synthetic WAL for truncation")
            .set_len(32)
            .expect("truncate synthetic WAL");
    }

    fn replace_file_with_distinct_stamp(path: &Path, changed_offset: usize) {
        use std::io::Write;
        let mut bytes = std::fs::read(path).expect("read synthetic source before replacement");
        bytes[changed_offset] ^= 0x5a;
        let replacement = PathBuf::from(format!("{}.replacement", path.display()));
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&replacement).expect("create replacement synthetic source");
        file.write_all(&bytes).expect("write replacement synthetic source");
        file.sync_all().expect("flush replacement synthetic source");
        file.set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::UNIX_EPOCH))
            .expect("stamp replacement synthetic source distinctly");
        drop(file);
        std::fs::remove_file(path).expect("remove old synthetic source path");
        std::fs::rename(&replacement, path).expect("install replacement synthetic source");
    }

    fn replace_main_after_database_init(path: &Path) {
        replace_file_with_distinct_stamp(path, 24);
    }

    fn replace_wal_after_database_init(path: &Path) {
        replace_file_with_distinct_stamp(&PathBuf::from(format!("{}-wal", path.display())), 16);
    }

    fn remove_main_after_database_init(path: &Path) {
        std::fs::remove_file(path).expect("delete synthetic main after database initialization");
    }

    fn assert_source_stamps_and_headers_unchanged(
        path: &Path,
        main_stamp: &std::fs::Metadata,
        wal_stamp: &std::fs::Metadata,
        main_header: &[u8; 100],
        wal_header: &[u8; 32],
    ) {
        use std::io::Read;

        let after_main = std::fs::metadata(path).expect("synthetic main metadata after observed WAL failure");
        let wal_path = PathBuf::from(format!("{}-wal", path.display()));
        let after_wal = std::fs::metadata(&wal_path).expect("synthetic WAL metadata after observed frame failure");
        assert_eq!(main_stamp.len(), after_main.len());
        assert_eq!(main_stamp.modified().ok(), after_main.modified().ok());
        assert_eq!(wal_stamp.len(), after_wal.len());
        assert_eq!(wal_stamp.modified().ok(), after_wal.modified().ok());
        let mut main_prefix = [0u8; 100];
        std::fs::File::open(path).expect("open synthetic main header").read_exact(&mut main_prefix).expect("read synthetic main header");
        assert_eq!(main_header, &main_prefix);
        let mut wal_prefix = [0u8; 32];
        std::fs::File::open(wal_path).expect("open synthetic WAL header").read_exact(&mut wal_prefix).expect("read synthetic WAL header");
        assert_eq!(wal_header, &wal_prefix);
    }

    fn read_after_indexed_optional_frame_changes(table_name: &str) -> Result<CatalogImport, String> {
        use std::io::Read;

        let fixture = optional_wal_fixture(table_name);
        let wal_path = PathBuf::from(format!("{}-wal", fixture.path.display()));
        let main_stamp = std::fs::metadata(&fixture.path).expect("synthetic main file stamp");
        let wal_stamp = std::fs::metadata(&wal_path).expect("synthetic WAL file stamp");
        let mut main_header = [0u8; 100];
        std::fs::File::open(&fixture.path)
            .expect("open synthetic main header before read")
            .read_exact(&mut main_header)
            .expect("read synthetic main header before read");
        let mut wal_header = [0u8; 32];
        std::fs::File::open(&wal_path)
            .expect("open synthetic WAL header before read")
            .read_exact(&mut wal_header)
            .expect("read synthetic WAL header before read");
        AFTER_DATABASE_INIT_HOOK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((fixture.path.clone(), mutate_optional_wal_frame_page_id));
        let result = read(&fixture.path);
        assert_source_stamps_and_headers_unchanged(&fixture.path, &main_stamp, &wal_stamp, &main_header, &wal_header);
        result
    }

    /// Upstream #4293 (issue #4043): Lightroom keeps an image's caption in its `AgLibraryIPTC` table, and the XMP
    /// packet it caches may not restate it. The table's caption wins; a blank one, another image's row or no table
    /// leaves the packet's.
    #[test]
    fn a_catalog_caption_comes_from_lightrooms_iptc_table() {
        use SqlValue::{Integer as I, Null as N, Text as T};
        let dir = std::env::temp_dir().join(format!("app-lrcat-iptc-caption-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:description><rdf:Alt><rdf:li xml:lang="x-default">From the packet</rdf:li></rdf:Alt></dc:description></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let import_with = |iptc: Option<Vec<SqlValue>>, cached: bool| {
            let path = dir.join("captions.lrcat");
            let mut tables = photo_tables((dir.to_str().unwrap(), ""));
            if cached {
                tables.push(("Adobe_AdditionalMetadata", "id_local INTEGER PRIMARY KEY, image, xmp", vec![N, I(1), T(packet.into())]));
            }
            if let Some(row) = iptc {
                tables.push(("AgLibraryIPTC", "id_local INTEGER PRIMARY KEY, caption, copyright, image", row));
            }
            std::fs::write(&path, native_catalog(&tables)).unwrap();
            let mut s = crate::Session::new();
            let imported = s.execute("library.importLightroom", &json!({"path": path})).unwrap();
            let id = PhotoId(imported["mapping"]["1"].as_u64().unwrap());
            s.catalog.photo(id).unwrap().meta.caption.clone()
        };
        let import = |iptc| import_with(iptc, false);
        assert_eq!(import(Some(vec![N, T("Harbour at dawn".into()), N, I(1)])), "Harbour at dawn");
        assert_eq!(import(Some(vec![N, T("  ".into()), N, I(1)])), "", "a blank caption isn't one");
        assert_eq!(import(Some(vec![N, T("Another image's".into()), N, I(2)])), "", "only the image's own row");
        assert_eq!(import(None), "", "a catalog without the table imports as before");
        let cached = |iptc| import_with(iptc, true);
        assert_eq!(cached(None), "From the packet", "the packet's caption imports as before");
        assert_eq!(cached(Some(vec![N, T("Harbour at dawn".into()), N, I(1)])), "Harbour at dawn", "the table's caption wins");
        assert_eq!(cached(Some(vec![N, T("  ".into()), N, I(1)])), "From the packet", "a blank caption keeps the packet's");
        assert_eq!(cached(Some(vec![N, T("Another image's".into()), N, I(2)])), "From the packet", "another image's row keeps it");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Issue #1591, entry 6: Lightroom's IPTC copyright notice and creator come across, over the cached packet's;
    /// a catalog without them, or with another image's, gives none.
    #[test]
    fn a_catalogs_copyright_and_creator_come_from_its_iptc_tables() {
        use SqlValue::{Integer as I, Null as N, Text as T};
        let dir = std::env::temp_dir().join(format!("app-lrcat-iptc-rights-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let import = |image: i64, creators: bool| {
            let path = dir.join("rights.lrcat");
            let mut tables: Vec<(&str, &str, Vec<Vec<SqlValue>>)> =
                photo_tables((dir.to_str().unwrap(), "")).into_iter().map(|(n, c, r)| (n, c, vec![r])).collect();
            tables.push((
                "AgLibraryIPTC",
                "id_local INTEGER PRIMARY KEY, caption, copyright, image",
                vec![vec![N, N, T(" © 2024 A. Person ".into()), I(image)]],
            ));
            if creators {
                tables.push((
                    "AgInternedIptcCreator",
                    "id_local INTEGER PRIMARY KEY, searchIndex, value",
                    vec![vec![I(7), N, T("A. Person".into())]],
                ));
                tables.push(("AgHarvestedIptcMetadata", "id_local INTEGER PRIMARY KEY, image, creatorDataRef", vec![vec![N, I(image), I(7)]]));
            }
            std::fs::write(&path, native_catalog_rows(&tables, None)).unwrap();
            let mut s = crate::Session::new();
            let imported = s.execute("library.importLightroom", &json!({"path": path})).unwrap();
            let id = PhotoId(imported["mapping"]["1"].as_u64().unwrap());
            let meta = s.catalog.photo(id).unwrap().meta.clone();
            (meta.copyright, meta.creator)
        };
        assert_eq!(import(1, true), ("© 2024 A. Person".to_string(), "A. Person".to_string()));
        assert_eq!(import(1, false), ("© 2024 A. Person".to_string(), String::new()), "no harvested tables: no creator");
        assert_eq!(import(2, true), (String::new(), String::new()), "another image's rows give this one none");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Issue #1591, entry 6: a table of what a user made in Lightroom that the import doesn't read is named in the
    /// warnings when it holds rows, and not when it is empty.
    #[test]
    fn a_non_empty_table_the_import_leaves_out_is_reported() {
        use SqlValue::{Integer as I, Null as N, Text as T};
        let dir = std::env::temp_dir().join(format!("app-lrcat-unread-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("unread.lrcat");
        let mut tables: Vec<(&str, &str, Vec<Vec<SqlValue>>)> =
            photo_tables((dir.to_str().unwrap(), "")).into_iter().map(|(n, c, r)| (n, c, vec![r])).collect();
        tables.push(("AgLibraryFace", "id_local INTEGER PRIMARY KEY, image", vec![vec![N, I(1)], vec![N, I(1)]]));
        tables.push(("AgLibraryKeywordSynonym", "id_local INTEGER PRIMARY KEY, keyword, name", vec![]));
        tables.push(("AgPhotoProperty", "id_local INTEGER PRIMARY KEY, photo, internalValue", vec![vec![N, I(1), T("x".into())]]));
        std::fs::write(&path, native_catalog_rows(&tables, None)).unwrap();
        let warnings = read(&path).unwrap().warnings;
        let named = |table: &str| warnings.iter().filter(|w| w.contains(&format!("Lightroom table {table})"))).count();
        assert_eq!((named("AgLibraryFace"), named("AgPhotoProperty")), (1, 1), "{warnings:?}");
        assert_eq!(named("AgLibraryKeywordSynonym"), 0, "an empty table isn't reported: {warnings:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Issue #1590, entry 4: the catalog's version is read, and one outside the checked range, or unreadable, is
    /// a warning; a Lightroom-written catalog missing a column the import reads names it.
    #[test]
    fn an_unchecked_catalog_version_and_a_missing_column_are_reported() {
        assert_eq!(version_note(None), None, "no version variable: no warning");
        assert_eq!(version_note(Some("0600008")), None);
        assert_eq!(version_note(Some("1300025")), None);
        assert!(version_note(Some("2000001")).is_some_and(|w| w.contains("hasn't been checked")));
        assert!(version_note(Some("0200000")).is_some_and(|w| w.contains("hasn't been checked")));
        for bad in ["", "x", "1", "é1300025"] {
            assert!(version_note(Some(bad)).is_some_and(|w| w.contains("can't be read")), "{bad:?}");
        }
        use SqlValue::{Integer as I, Null as N, Text as T};
        let dir = std::env::temp_dir().join(format!("app-lrcat-version-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let warnings_for = |version: &str| {
            let path = dir.join("version.lrcat");
            let mut tables: Vec<(&str, &str, Vec<Vec<SqlValue>>)> =
                photo_tables((dir.to_str().unwrap(), "")).into_iter().map(|(n, c, r)| (n, c, vec![r])).collect();
            tables.push((
                "Adobe_variablesTable",
                "id_local INTEGER PRIMARY KEY, id_global, name, value",
                vec![vec![N, T("a".into()), T("Adobe_DBVersion".into()), T(version.into())], vec![N, T("b".into()), T("Other".into()), I(3)]],
            ));
            std::fs::write(&path, native_catalog_rows(&tables, None)).unwrap();
            read(&path).unwrap().warnings
        };
        let checked = warnings_for("1300025");
        assert!(!checked.iter().any(|w| w.contains("hasn't been checked against") || w.contains("can't be read")), "{checked:?}");
        // the fixture's Adobe_images has no masterImage, copyName, colorLabels, captureTime or orientation
        let missing: Vec<_> = checked.iter().filter(|w| w.contains("Lightroom table Adobe_images has no")).collect();
        assert_eq!(missing.len(), 1, "{checked:?}");
        assert!(missing[0].contains("masterImage") && missing[0].contains("captureTime") && !missing[0].contains("rating"), "{missing:?}");
        for version in ["1500000", "1504001"] {
            let recent = warnings_for(version);
            assert!(!recent.iter().any(|w| w.contains("hasn't been checked against") || w.contains("can't be read")), "{version}: {recent:?}");
        }
        for version in ["1600000", "0200000", "2100000"] {
            let outside = warnings_for(version);
            assert!(
                outside.iter().any(|w| w.contains(&format!("version ({version}) is one this import hasn't been checked against"))),
                "{version}: {outside:?}"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Issue #1590, entry 4: a develop table defined in a way the reader can't read fails the import with its name,
    /// instead of every photo importing unedited with no warning; an optional table so defined is skipped with one.
    #[test]
    fn a_table_the_reader_cant_parse_is_named_not_absent() {
        use SqlValue::{Integer as I, Null as N, Text as T};
        let dir = std::env::temp_dir().join(format!("app-lrcat-without-rowid-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("without-rowid.lrcat");
        let mut tables = photo_tables((dir.to_str().unwrap(), ""));
        tables.push((
            "Adobe_imageDevelopSettings",
            "id_local INTEGER PRIMARY KEY, image, text) WITHOUT ROWID; --",
            vec![N, I(1), T("s = {}".into())],
        ));
        std::fs::write(&path, native_catalog(&tables)).unwrap();
        let error = read(&path).unwrap_err();
        assert!(error.contains("Adobe_imageDevelopSettings is defined in a way this reader can't read"), "{error}");
        let mut tables = photo_tables((dir.to_str().unwrap(), ""));
        tables.push(("AgLibraryIPTC", "id_local INTEGER PRIMARY KEY, caption, image) WITHOUT ROWID; --", vec![N, T("c".into()), I(1)]));
        std::fs::write(&path, native_catalog(&tables)).unwrap();
        let warnings = read(&path).unwrap().warnings;
        assert!(warnings.iter().any(|w| w.contains("AgLibraryIPTC") && w.contains("can't read")), "{warnings:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A caption row in Lightroom's IPTC table whose image is not a whole photo id goes to no photo, as in the other
    /// side tables (#4090): image 1.5 is not image 1, and a missing one is not photo 0. Each such row is counted in one
    /// warning; a row naming photo 1 still gives it its caption.
    #[test]
    fn a_caption_row_whose_image_is_not_a_photo_id_goes_to_no_photo() {
        use SqlValue::{Null as N, Real as R, Text as T};
        for (image, caption) in [(R(1.5), ""), (N, ""), (SqlValue::Integer(1), "Harbour at dawn")] {
            let dir = std::env::temp_dir().join(format!("app-lrcat-caption-key-{}-{}", std::process::id(), caption.len()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("captions.lrcat");
            let mut tables = photo_tables((dir.to_str().unwrap(), ""));
            let text = if caption.is_empty() { "Stray" } else { caption };
            tables.push(("AgLibraryIPTC", "id_local INTEGER PRIMARY KEY, caption, copyright, image", vec![N, T(text.into()), N, image.clone()]));
            std::fs::write(&path, native_catalog(&tables)).unwrap();
            let mut s = crate::Session::new();
            let imported = s.execute("library.importLightroom", &json!({"path": path})).unwrap();
            let id = PhotoId(imported["mapping"]["1"].as_u64().unwrap());
            assert_eq!(s.catalog.photo(id).unwrap().meta.caption, caption, "image {image:?}: {imported}");
            let warned = imported["warnings"].to_string().contains("AgLibraryIPTC: 1 record skipped");
            assert_eq!(warned, caption.is_empty(), "image {image:?}: {imported}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// Stack rows whose stack is not a whole number (missing, NULL, a fraction) name no stack: read as 0 they joined
    /// one stack of unrelated photos. They are skipped with one warning; whole stack ids still stack.
    #[test]
    fn stack_rows_whose_stack_is_not_a_stack_id_stack_nothing() {
        for stack in [json!(null), json!(2.5)] {
            let mut s = crate::Session::new();
            let mut data = sample();
            data.stacks = vec![
                row(json!({"stack": stack, "image": 1, "position": 1, "collapsed": 0})),
                row(json!({"stack": stack, "image": 2, "position": 2, "collapsed": 0})),
            ];
            let r = apply(&mut s, data, false).unwrap();
            assert_eq!(r["stacks"], 0, "stack {stack}: {r}");
            assert!(s.catalog.stacks().next().is_none(), "stack {stack}: {r}");
            assert!(r["warnings"].to_string().contains("AgLibraryFolderStackImage: 2 records skipped"), "stack {stack}: {r}");
        }
        let mut s = crate::Session::new();
        let mut data = sample();
        data.stacks = vec![
            row(json!({"stack": 7, "image": 1, "position": 1, "collapsed": 0})),
            row(json!({"stack": 7.0, "image": 2, "position": 2, "collapsed": 0})),
        ];
        let r = apply(&mut s, data, false).unwrap();
        assert_eq!(r["stacks"], 1, "{r}");
    }

    #[test]
    fn native_video_import_is_visible_in_video_filter() {
        let dir = std::env::temp_dir().join(format!("app-lrcat-video-filter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("videos.lrcat");
        let mut tables = photo_tables((dir.to_str().unwrap(), ""));
        tables[2].2[2] = SqlValue::Text("clip.MOV".into());
        tables[3].2[3] = SqlValue::Text("VIDEO".into());
        std::fs::write(&path, native_catalog(&tables)).unwrap();
        let mut s = crate::Session::new();
        let imported = s.execute("library.importLightroom", &json!({"path": path})).unwrap();
        let id = PhotoId(imported["mapping"]["1"].as_u64().unwrap());
        assert_eq!(s.catalog.photo(id).unwrap().kind, lcc_catalog::MediaKind::Video);
        s.execute("library.filter", &json!({"kind": "video"})).unwrap();
        assert_eq!(s.visible(), &[id]);
        s.execute("library.filter", &json!({"kind": "image"})).unwrap();
        assert!(s.visible().is_empty());
        // the two filters are steps of their own, then the import
        for _ in 0..3 {
            s.execute("edit.undo", &json!({})).unwrap();
        }
        assert!(s.catalog.is_empty());
        s.execute("edit.redo", &json!({})).unwrap();
        s.execute("library.filter", &json!({"kind": "video"})).unwrap();
        assert_eq!(s.visible(), &[id]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn native_catalog_links_present_video_without_an_image_probe_failure() {
        let dir = std::env::temp_dir().join(format!("app-lrcat-video-link-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        let path = dir.join("videos.lrcat");
        let clip = dir.join("Photos").join("clip.MOV");
        std::fs::write(&clip, b"opaque movie bytes").unwrap();
        let mut tables = photo_tables((dir.to_str().unwrap(), ""));
        tables[2].2[2] = SqlValue::Text("clip.MOV".into());
        tables[3].2[3] = SqlValue::Text("VIDEO".into());
        std::fs::write(&path, native_catalog(&tables)).unwrap();
        let mut s = crate::Session::new();
        s.media.file_probe = Some(Arc::new(|_| Err("unsupported image format".into())));

        let imported = s.execute("library.importLightroom", &json!({"path": path})).unwrap();

        assert_eq!(imported["failed"], json!([]));
        assert_eq!(imported["missing"], json!([]));
        let id = PhotoId(imported["mapping"]["1"].as_u64().unwrap());
        let photo = s.catalog.photo(id).unwrap();
        assert_eq!(photo.kind, lcc_catalog::MediaKind::Video);
        assert_eq!(photo.source, Source::File { path: clip.to_str().unwrap().into() });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn native_video_reimport_repairs_kind_without_losing_edits_or_memberships() {
        let dir = std::env::temp_dir().join(format!("app-lrcat-video-reimport-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("videos.lrcat");
        let mut tables = photo_tables((dir.to_str().unwrap(), ""));
        tables[2].2[2] = SqlValue::Text("clip.MOV".into());
        tables[3].2[3] = SqlValue::Text("VIDEO".into());
        std::fs::write(&path, native_catalog(&tables)).unwrap();
        let mut s = crate::Session::new();
        let id = s.catalog.alloc_photo_id();
        let mut photo =
            Photo::new(id, Source::File { path: dir.join("Photos/clip.MOV").to_string_lossy().into() }, "clip.MOV", "VIDEO", 1920, 1080, "before");
        photo.rating = 5;
        photo.flag = Flag::Pick;
        photo.file_size = 1234;
        photo.content_hash = Some("existing-content".into());
        s.commit("Previous import", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let mut settings = lcc_develop::DevelopSettings::default();
        settings.light.exposure = 0.75;
        s.set_develop(id, settings, "Personal edit").unwrap();
        let peer_id = s.catalog.alloc_photo_id();
        let peer = Photo::new(peer_id, Source::File { path: "/missing/peer.jpg".into() }, "peer.jpg", "JPEG", 20, 10, "before");
        s.commit("Peer", Op::AddPhoto { photo: Box::new(peer) }).unwrap();
        let mut album = Album::new(s.catalog.alloc_album_id(), "Personal album");
        album.photos = vec![id, peer_id];
        s.commit("Album", Op::AddAlbum { album: album.clone() }).unwrap();
        let stack = lcc_catalog::Stack { id: s.catalog.alloc_stack_id(), photos: vec![id, peer_id], collapsed: false };
        s.commit("Stack", Op::AddStack { stack: stack.clone() }).unwrap();
        let before = s.catalog.to_snapshot();
        let mut expected = (**s.catalog.photo(id).unwrap()).clone();
        expected.kind = lcc_catalog::MediaKind::Video;
        s.execute("library.filter", &json!({"kind": "video"})).unwrap();
        assert!(s.visible().is_empty());
        let result = s.execute("library.importLightroom", &json!({"path": path})).unwrap();
        assert_eq!(result["mapping"]["1"], id.0);
        assert_eq!(result["imported"], 0);
        assert_eq!(result["preservedExistingEdits"], 1);
        assert_eq!(s.catalog.photo(id).unwrap().as_ref(), &expected);
        assert_eq!(s.visible(), &[id]);
        let after = s.catalog.to_snapshot();
        assert_eq!(s.catalog.album(album.id), Some(&album));
        assert_eq!(s.catalog.stack(stack.id), Some(&stack));
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.to_snapshot(), before);
        assert!(s.visible().is_empty());
        s.execute("edit.redo", &json!({})).unwrap();
        assert_eq!(s.catalog.to_snapshot(), after);
        assert_eq!(s.visible(), &[id]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancellation_stops_catalog_btree_traversal_between_pages() {
        use std::sync::atomic::Ordering;

        let fixture = sparse_catalog_fixture(true);
        CANCEL_DURING_PAGE_TEST.store(false, Ordering::Relaxed);
        HIGH_PAGE_READS_TEST.store(0, Ordering::Relaxed);
        crate::lightroom_sqlite::set_page_read_hook_for_test(Some(cancel_after_keyword_root_page));
        let result = read_with_progress(&fixture.path, &CANCEL_DURING_PAGE_TEST, &AtomicUsize::new(0), &AtomicUsize::new(0));
        crate::lightroom_sqlite::set_page_read_hook_for_test(None);

        let error = result.expect_err("cancellation must stop catalog page traversal");
        assert!(error.contains("cancelled"), "unexpected cancellation error: {error}");
        assert_eq!(HIGH_PAGE_READS_TEST.load(Ordering::Relaxed), 1, "must stop before reading child/overflow pages after cancellation");
    }

    #[test]
    fn reads_large_sparse_catalog() {
        use std::io::{Read, Seek, SeekFrom};

        const LARGE_PAGE: u32 = 262_160;
        const PAGE_SIZE: usize = 4096;
        let small = sparse_catalog_fixture(false);
        let large = sparse_catalog_fixture(true);
        let expected_path = lcc_brand::env_os("TEST_SCRATCH")
            .or_else(|| std::env::var_os("TMPDIR"))
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("app-lrcat-fixtures")
            .join("synthetic-originals")
            .join("Photos")
            .join("test.ARW");
        let small_catalog = read(&small.path).expect("small control catalog parses");
        assert_eq!(small_catalog.photos.len(), 1);
        assert_eq!(small_catalog.photos[0].source_id, 1);
        assert_eq!(small_catalog.photos[0].uuid, "synthetic-large-catalog-uuid");
        assert_eq!(number(&small_catalog.photos[0].image, "rating"), 5);
        assert_eq!(number(&small_catalog.photos[0].image, "pick"), 1);
        assert_eq!(small_catalog.photos[0].path, expected_path.to_string_lossy());

        let high_page_offset = u64::from(LARGE_PAGE - 1) * PAGE_SIZE as u64;
        assert!(high_page_offset > 1u64 << 30, "selected image-table page must be beyond 1 GiB");
        let before = std::fs::metadata(&large.path).expect("large fixture metadata");
        assert_eq!(before.len(), 1_073_807_360);
        let high_page_offsets =
            [LARGE_PAGE - 1, LARGE_PAGE - 2, LARGE_PAGE - 3, LARGE_PAGE - 4].map(|page_offset| u64::from(page_offset) * PAGE_SIZE as u64);
        assert!(high_page_offsets.iter().all(|offset| *offset > 1u64 << 30), "table pages must be beyond 1 GiB");
        let mut before_pages = Vec::new();
        let mut source = std::fs::File::open(&large.path).expect("open large fixture read-only");
        for offset in high_page_offsets {
            let mut page = vec![0u8; PAGE_SIZE];
            source.seek(SeekFrom::Start(offset)).expect("seek high table page");
            source.read_exact(&mut page).expect("read high table page before inspection");
            before_pages.push(page);
        }
        drop(source);
        let companion_paths: Vec<_> =
            ["-wal", "-shm", "-journal"].iter().map(|suffix| PathBuf::from(format!("{}{suffix}", large.path.display()))).collect();
        assert!(companion_paths.iter().all(|path| !path.exists()), "fixture must start without SQLite companions");
        if large.keep {
            eprintln!("KEEP_SYNTHETIC_FIXTURE={}", large.path.display());
        }

        let catalog = read(&large.path).unwrap_or_else(|error| panic!("large sparse catalog should parse: {error}"));
        assert_eq!(catalog.photos.len(), 1);
        assert_eq!(catalog.photos[0].source_id, small_catalog.photos[0].source_id);
        assert_eq!(catalog.photos[0].uuid, small_catalog.photos[0].uuid);
        assert_eq!(catalog.photos[0].image, small_catalog.photos[0].image);
        assert_eq!(catalog.photos[0].path, small_catalog.photos[0].path);
        assert_eq!(catalog.photos[0].path, expected_path.to_string_lossy());

        let after = std::fs::metadata(&large.path).expect("large fixture metadata after inspection");
        assert_eq!(before.len(), after.len());
        assert_eq!(before.modified().ok(), after.modified().ok());
        let mut source = std::fs::File::open(&large.path).expect("reopen large fixture read-only");
        for (offset, before_page) in high_page_offsets.into_iter().zip(before_pages) {
            let mut after_page = vec![0u8; PAGE_SIZE];
            source.seek(SeekFrom::Start(offset)).expect("seek high table page after inspection");
            source.read_exact(&mut after_page).expect("read high table page after inspection");
            assert_eq!(before_page, after_page, "inspection must not mutate source pages");
        }
        assert!(companion_paths.iter().all(|path| !path.exists()), "inspection must not create WAL/SHM/journal companions");
    }

    #[test]
    fn detects_wal_creation_after_database_initialization() {
        fn create_wal(path: &Path) {
            let wal_path = PathBuf::from(format!("{}-wal", path.display()));
            std::fs::write(wal_path, b"synthetic WAL appeared during read").expect("create synthetic WAL during read");
        }

        let fixture = sparse_catalog_fixture(false);
        AFTER_DATABASE_INIT_HOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((fixture.path.clone(), create_wal));
        let result = read(&fixture.path);
        assert!(result.is_err(), "reader must reject a WAL created while reading the main catalog");
        assert!(result.unwrap_err().contains("catalog changed during reading"));
    }

    #[test]
    fn detects_main_catalog_change_after_database_initialization() {
        fn mutate_header(path: &Path) {
            use std::io::{Seek, SeekFrom, Write};
            let mut file = std::fs::OpenOptions::new().write(true).open(path).expect("open synthetic catalog for mutation");
            file.seek(SeekFrom::Start(24)).expect("seek synthetic SQLite change counter");
            file.write_all(&2u32.to_be_bytes()).expect("mutate synthetic SQLite change counter");
            file.sync_all().expect("flush synthetic source mutation");
        }

        let fixture = sparse_catalog_fixture(false);
        AFTER_DATABASE_INIT_HOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((fixture.path.clone(), mutate_header));
        let result = read(&fixture.path);
        assert!(result.is_err(), "reader must reject an observable source mutation during table reads");
        assert!(result.unwrap_err().contains("catalog changed during reading"));
    }

    #[test]
    fn observed_changed_optional_wal_frames_fail_public_read() {
        for table in ["Adobe_imageDevelopSettings", "Adobe_AdditionalMetadata"] {
            let result = read_after_indexed_optional_frame_changes(table);
            assert!(result.is_err(), "{table}: an indexed source-frame change in an optional table must fail the whole read, not become a warning");
        }
    }

    #[test]
    fn observed_optional_source_failure_fails_prepare_before_catalog_or_archive_effects() {
        use std::io::Read;

        let fixture = optional_wal_fixture("Adobe_imageDevelopSettings");
        let wal_path = PathBuf::from(format!("{}-wal", fixture.path.display()));
        let main_stamp = std::fs::metadata(&fixture.path).expect("synthetic main file stamp");
        let wal_stamp = std::fs::metadata(&wal_path).expect("synthetic WAL file stamp");
        let mut main_header = [0u8; 100];
        std::fs::File::open(&fixture.path)
            .expect("open synthetic main header before prepare")
            .read_exact(&mut main_header)
            .expect("read synthetic main header before prepare");
        let mut wal_header = [0u8; 32];
        std::fs::File::open(&wal_path)
            .expect("open synthetic WAL header before prepare")
            .read_exact(&mut wal_header)
            .expect("read synthetic WAL header before prepare");
        AFTER_DATABASE_INIT_HOOK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((fixture.path.clone(), mutate_optional_wal_frame_page_id));

        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock after epoch").as_nanos();
        let library = fixture.path.parent().expect("fixture parent").join(format!("disposable-failed-prepare-{}-{nonce}", std::process::id()));
        let mut session = crate::Session::new();
        session.open_library(&library, false).expect("open disposable synthetic library");
        let catalog_before = session.catalog.to_snapshot();
        let undo_before = session.undo.len();
        let interop = library.join("Interop");
        let index_path = interop.join("lightroom-index.json");
        let index_before = std::fs::read(&index_path).ok();
        let interop_existed_before = interop.exists();
        let mut interop_entries_before = if interop_existed_before {
            std::fs::read_dir(&interop)
                .expect("read initial synthetic Interop directory")
                .map(|entry| entry.expect("synthetic Interop entry").file_name())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        interop_entries_before.sort();

        let mut job =
            crate::lightroom_job::LightroomJob::new(&mut session, fixture.path.clone(), false).expect("create synthetic Lightroom import job");
        let result = job.prepare(&std::sync::Arc::new(AtomicBool::new(false)));
        let error = match result {
            Ok(_) => panic!("observed optional-source failure must abort preparation before staging"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("indexed WAL frame changed during reading"), "unexpected preparation error: {error}");
        assert_eq!(session.catalog.to_snapshot(), catalog_before, "failed prepare must not mutate catalog");
        assert_eq!(session.undo.len(), undo_before, "failed prepare must not add undo records");
        assert_eq!(interop.exists(), interop_existed_before, "failed prepare must not create archive storage");
        assert_eq!(std::fs::read(&index_path).ok(), index_before, "failed prepare must not write or alter the persistent import index");
        let mut interop_entries_after = if interop.exists() {
            std::fs::read_dir(&interop)
                .expect("read Interop directory after failed prepare")
                .map(|entry| entry.expect("synthetic Interop entry").file_name())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        interop_entries_after.sort();
        assert_eq!(interop_entries_after, interop_entries_before, "failed prepare must not create or change archives or the import index");
        assert_source_stamps_and_headers_unchanged(&fixture.path, &main_stamp, &wal_stamp, &main_header, &wal_header);
        session.close_library().expect("close disposable synthetic library");
        let _ = std::fs::remove_dir_all(library);
    }

    #[test]
    fn observed_optional_wal_read_error_fails_prepare_before_catalog_or_archive_effects() {
        let fixture = optional_wal_fixture("Adobe_imageDevelopSettings");
        AFTER_DATABASE_INIT_HOOK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((fixture.path.clone(), truncate_optional_wal_after_database_init));
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock after epoch").as_nanos();
        let library = fixture.path.parent().expect("fixture parent").join(format!("disposable-failed-io-prepare-{}-{nonce}", std::process::id()));
        let mut session = crate::Session::new();
        session.open_library(&library, false).expect("open disposable synthetic library");
        let catalog_before = session.catalog.to_snapshot();
        let undo_before = session.undo.len();
        let interop = library.join("Interop");
        let entries_before = if interop.exists() {
            std::fs::read_dir(&interop)
                .expect("read initial synthetic Interop directory")
                .map(|entry| entry.expect("synthetic Interop entry").file_name())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };

        let mut job =
            crate::lightroom_job::LightroomJob::new(&mut session, fixture.path.clone(), false).expect("create synthetic Lightroom import job");
        let result = job.prepare(&std::sync::Arc::new(AtomicBool::new(false)));
        let error = match result {
            Ok(_) => panic!("observed optional WAL read error must abort preparation before staging"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("indexed WAL frame header"), "unexpected optional WAL I/O error: {error}");
        assert_eq!(session.catalog.to_snapshot(), catalog_before, "failed prepare must not mutate catalog");
        assert_eq!(session.undo.len(), undo_before, "failed prepare must not add undo records");
        let entries_after = if interop.exists() {
            std::fs::read_dir(&interop)
                .expect("read Interop directory after failed I/O prepare")
                .map(|entry| entry.expect("synthetic Interop entry").file_name())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        assert_eq!(entries_after, entries_before, "failed prepare must not stage an archive or index");
        assert!(!interop.join("lightroom-index.json").exists(), "failed prepare must not persist an import index");
        session.close_library().expect("close disposable synthetic library");
        let _ = std::fs::remove_dir_all(library);
    }

    #[test]
    fn rejects_supported_source_deletion_reset_growth_truncation_and_replacement() {
        let mutations: [(&str, fn(&Path), bool); 7] = [
            ("WAL deletion", remove_wal_after_database_init, true),
            ("WAL reset", reset_wal_after_database_init, true),
            ("WAL growth", grow_wal_after_database_init, true),
            ("WAL truncation", truncate_wal_after_database_init, true),
            ("WAL replacement", replace_wal_after_database_init, true),
            ("MAIN deletion", remove_main_after_database_init, false),
            ("MAIN replacement", replace_main_after_database_init, false),
        ];
        let mut accepted = Vec::new();
        for (label, mutation, has_wal) in mutations {
            let fixture = if has_wal { optional_wal_fixture("Adobe_imageDevelopSettings") } else { sparse_catalog_fixture(false) };
            AFTER_DATABASE_INIT_HOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((fixture.path.clone(), mutation));
            if let Err(error) = read(&fixture.path) {
                assert!(!error.is_empty(), "{label} should fail with an actionable error");
            } else {
                accepted.push(label);
            }
        }
        assert!(accepted.is_empty(), "reader accepted source mutations after initialization: {accepted:?}");
    }

    #[test]
    fn missing_main_open_is_reported_without_creating_a_source() {
        let fixture = sparse_catalog_fixture(false);
        let missing = fixture.path.with_extension("missing-synthetic-source");
        let result = read(&missing);
        assert!(result.is_err(), "opening a nonexistent source must fail");
        assert!(!missing.exists(), "failed open must not create a source file");
    }

    #[test]
    fn reads_native_catalog_fixture_without_lightroom_or_external_processes() {
        let bytes = native_catalog(&photo_tables(("/catalog/", "")));
        let path = std::env::temp_dir().join(format!("app-native-catalog-{}.lrcat", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        let catalog = read(&path).unwrap();
        assert_eq!(catalog.photos.len(), 1);
        assert_eq!(catalog.photos[0].uuid, "fixture-image");
        assert_eq!(number(&catalog.photos[0].image, "rating"), 5);
        assert!(catalog.photos[0].path.ends_with("test.ARW"));
        // Put the required image table beyond the old 1 GiB cutoff without allocating it.
        // A main-file-sized allocation would defeat the purpose of the page-backed reader.
        // The large fixture relies on Unix sparse-file behavior; small parity runs everywhere.
        #[cfg(unix)]
        {
            let far_offset = 1u64 << 30;
            let bytes = native_catalog_with_last_table_page(&photo_tables(("/catalog/", "")), Some((far_offset / 2048 + 1) as i64));
            use std::io::{Seek, SeekFrom, Write};
            let mut sparse = std::fs::OpenOptions::new().write(true).truncate(true).open(&path).unwrap();
            sparse.write_all(&bytes).unwrap();
            sparse.set_len(far_offset + 2048).unwrap();
            sparse.seek(SeekFrom::Start(far_offset)).unwrap();
            sparse.write_all(&bytes[4 * 2048..5 * 2048]).unwrap();
            drop(sparse);
            let large = read(&path).unwrap();
            assert_eq!(serde_json::to_value(&large.photos).unwrap(), serde_json::to_value(&catalog.photos).unwrap());
            let mut session = crate::Session::new();
            session.execute("library.importLightroom", &json!({"path": path.to_string_lossy()})).unwrap();
            assert_eq!(session.catalog.len(), 1);
            assert_eq!(session.catalog.photos().next().unwrap().rating, 5);
            session.execute("edit.undo", &json!({})).unwrap();
            assert!(session.catalog.is_empty());
        }
        std::fs::write(&path, b"bad catalog").unwrap();
        assert!(read(&path).is_err());
        std::fs::remove_file(path).unwrap();
    }

    /// Reads `tables` as a catalog file and returns what the reader made of it.
    fn read_tables(tables: &[(&str, &str, Vec<Vec<SqlValue>>)], name: &str) -> CatalogImport {
        let path = std::env::temp_dir().join(format!("app-{name}-{}.lrcat", std::process::id()));
        std::fs::write(&path, native_catalog_rows(tables, None)).unwrap();
        let catalog = read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        catalog
    }

    /// `tables` with each row as a one-row table, for [`native_catalog_rows`].
    fn one_row(tables: Vec<(&'static str, &'static str, Vec<SqlValue>)>) -> Vec<(&'static str, &'static str, Vec<Vec<SqlValue>>)> {
        tables.into_iter().map(|(name, columns, row)| (name, columns, vec![row])).collect()
    }

    #[test]
    fn images_with_incomplete_records_are_skipped_not_fatal() {
        use SqlValue::{Integer as I, Text as T};
        // (table, column, value): the record that breaks, and the reason the import gives
        let cases = [
            (3, 2, I(2), SkipReason::MissingFile),                // Adobe_images.rootFile → no such file
            (2, 1, I(2), SkipReason::MissingFolder),              // AgLibraryFile.folder → no such folder
            (1, 1, I(2), SkipReason::MissingRoot),                // AgLibraryFolder.rootFolder → no such root
            (2, 2, T(String::new()), SkipReason::IncompletePath), // AgLibraryFile.idx_filename empty
        ];
        for (table, column, value, reason) in cases {
            let mut tables = one_row(photo_tables(("/catalog/", "")));
            tables[table].2[0][column] = value;
            let catalog = read_tables(&tables, &format!("skipped-{reason:?}"));
            assert!(catalog.photos.is_empty(), "{reason:?}");
            assert_eq!(catalog.skipped, [SkippedImage { image: 1, reason }]);
            // the fork also names each left-out image in the warnings (issue #1588)
            assert_eq!(catalog.warnings.len(), 1, "{reason:?}: {:?}", catalog.warnings);
        }
    }

    #[test]
    fn a_virtual_copy_of_a_skipped_master_is_skipped_too() {
        use SqlValue::{Integer as I, Null as N, Text as T};
        let mut tables = one_row(photo_tables(("/catalog/", "")));
        tables[3] = (
            "Adobe_images",
            "id_local INTEGER PRIMARY KEY, id_global, rootFile, masterImage, fileFormat, fileWidth, fileHeight, rating, pick",
            vec![
                // the master's file record is gone, so it is skipped …
                vec![N, T("master".into()), I(2), N, T("ARW".into()), I(20), I(10), I(5), I(1)],
                // … and its virtual copy goes with it, although its own file record is there
                vec![N, T("copy".into()), I(1), I(1), T("ARW".into()), I(20), I(10), I(3), I(0)],
            ],
        );
        let catalog = read_tables(&tables, "skipped-copy");
        assert!(catalog.photos.is_empty());
        assert_eq!(
            catalog.skipped,
            [SkippedImage { image: 1, reason: SkipReason::MissingFile }, SkippedImage { image: 2, reason: SkipReason::MasterSkipped }]
        );
        validate(&catalog).unwrap();
    }

    #[test]
    fn skipped_images_are_in_the_import_report() {
        let mut data = sample();
        data.photos.retain(|p| p.source_id != 1);
        drop_copies_of(&mut data, &HashSet::from([1]));
        data.skipped.insert(0, SkippedImage { image: 1, reason: SkipReason::MissingFile });
        let mut s = crate::Session::new();
        let report = apply(&mut s, data, false).unwrap();
        assert_eq!(report["photos"], 0);
        assert_eq!(report["skipped"], json!([{"image": 1, "reason": "missingFile"}, {"image": 2, "reason": "masterSkipped"}]));
        assert_eq!(report["warnings"], json!([]));
    }

    #[test]
    fn preparation_skips_missing_original_probes_but_keeps_catalog_records() {
        let dir = std::env::temp_dir().join(format!("lcc-lrcat-offline-probes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.lrcat");
        let root = dir.join("offline");
        let tables = photo_tables((root.to_str().unwrap(), ""));
        std::fs::write(&source, native_catalog(&tables)).unwrap();
        let mut s = crate::Session::new();
        let probes = Arc::new(AtomicUsize::new(0));
        let calls = probes.clone();
        s.media.file_probe = Some(Arc::new(move |_| {
            calls.fetch_add(1, Ordering::Relaxed);
            Err("a known-missing original must not be probed".into())
        }));
        let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source, false).unwrap();
        let prepared = job.prepare(&std::sync::Arc::new(AtomicBool::new(false))).unwrap();
        assert_eq!(probes.load(Ordering::Relaxed), 0);
        let result = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap();
        assert_eq!(result.report["imported"], 1);
        assert_eq!(result.report["failed"], json!([]));
        assert_eq!(result.report["missing"].as_array().unwrap().len(), 1);
        let photo = s.catalog.photos().next().unwrap();
        assert_eq!(photo.rating, 5);
        assert_eq!((photo.width, photo.height), (20, 10));
        s.execute("edit.undo", &json!({})).unwrap();
        assert!(s.catalog.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Lightroom applies a camera's own correction whatever "Enable Profile Corrections" says, so a photo from such a
    /// camera imports with it on, in its settings, History and Versions, whether its original is read with the import
    /// or later; a switch the user turns off before that read stays off. Another camera follows Lightroom's switch.
    #[test]
    fn a_catalog_switch_does_not_turn_off_a_cameras_own_correction() {
        use SqlValue::{Integer as I, Null as N, Text as T};
        // (body; read later; the file has the camera's correction; Lightroom's switch; a default preset switches it on)
        // (`adobe`: Lightroom's switch, `None` for a photo without develop settings)
        for case @ (model, later, in_file, adobe, preset) in [
            ("NIKON Z 9", false, true, Some(0), false),
            ("NIKON Z 9", true, true, Some(0), false),
            ("NIKON D850", false, false, Some(0), false),
            ("NIKON D850", true, false, Some(0), false),
            // read, and the camera did not correct this one
            ("NIKON Z 9", false, false, Some(0), false),
            ("NIKON Z 9", true, false, Some(0), false),
            // Lightroom's develop settings replace a default preset's
            ("NIKON Z 9", true, false, Some(0), true),
            // switched on by something other than the camera: reading the file does not take it back
            ("NIKON Z 9", true, false, Some(1), false),
            ("NIKON Z 9", true, false, None, true),
            ("NIKON Z 9", true, true, Some(1), false),
        ] {
            let body_corrects = model == "NIKON Z 9";
            let dir =
                std::env::temp_dir().join(format!("lcc-lrcat-own-lens-{body_corrects}-{later}-{in_file}-{adobe:?}-{preset}-{}", std::process::id()));
            std::fs::create_dir_all(dir.join("Photos")).unwrap();
            let source = dir.join("source.lrcat");
            std::fs::write(dir.join("Photos/test.NEF"), b"original").unwrap();
            let mut tables = photo_tables((dir.to_str().unwrap(), ""));
            tables.retain(|t| t.0 != "AgLibraryFile");
            tables.push(("AgLibraryFile", "id_local INTEGER PRIMARY KEY, folder, idx_filename", vec![N, I(1), T("test.NEF".into())]));
            let off = |exposure: &str| T(format!("s = {{ LensProfileEnable = {}, Exposure2012 = {exposure} }}", adobe.unwrap_or(0)));
            tables.extend([
                ("Adobe_imageDevelopSettings", "image INTEGER, text", vec![I(1), off("0.5")]),
                (
                    "Adobe_libraryImageDevelopHistoryStep",
                    "image INTEGER, text, name, dateCreated",
                    vec![I(1), off("0.25"), T("Exposure".into()), I(1)],
                ),
                ("Adobe_libraryImageDevelopSnapshot", "image INTEGER, text, name", vec![I(1), off("0.1"), T("Before".into())]),
                ("AgHarvestedExifMetadata", "image INTEGER, cameraModelRef INTEGER", vec![I(1), I(1)]),
                ("AgInternedExifCameraModel", "id_local INTEGER PRIMARY KEY, value", vec![N, T(model.into())]),
            ]);
            if adobe.is_none() {
                tables.retain(|t| !t.0.contains("Develop"));
            }
            std::fs::write(&source, native_catalog(&tables)).unwrap();
            let mut s = crate::Session::new();
            if preset {
                s.presets.push(lcc_develop::Preset {
                    id: "user.lens".into(),
                    name: "lens".into(),
                    group: "User".into(),
                    settings: json!({"optics": {"lens_profile": true}}),
                    favorite: false,
                    builtin: false,
                });
                s.import_defaults.raw_preset = Some("user.lens".into());
            }
            s.media.file_probe = Some(Arc::new(move |_| {
                let lens = in_file.then(|| lcc_develop::EmbeddedLens { on_by_default: true, warp: Some(Default::default()), ..Default::default() });
                Ok(crate::media::ProbeInfo {
                    format: "NEF".into(),
                    width: 20,
                    height: 10,
                    content_hash: Some("read".into()),
                    embedded_lens: lens,
                    lens_from_file: in_file,
                    meta: lcc_catalog::Meta { camera_model: model.into(), ..Default::default() },
                    ..Default::default()
                })
            }));
            let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source, false).unwrap().read_originals_later(later);
            let prepared = job.prepare(&std::sync::Arc::new(AtomicBool::new(false))).unwrap();
            crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap();
            // the switch and Reset's value: `read` once the file has been
            let check = |s: &crate::Session, read: bool| {
                let photo = s.catalog.photos().next().unwrap();
                let other = adobe == Some(1) || adobe.is_none() && preset;
                // before its file is read, an unread original of a checked body is taken to be corrected
                let camera = body_corrects && (in_file || (later && !read));
                let on = camera || other;
                assert_eq!(photo.develop.light.exposure, if adobe.is_some() { 0.5 } else { 0.0 });
                assert_eq!(photo.develop.optics.lens_profile, on, "{case:?}, read = {read}");
                assert!(adobe.is_none() || !photo.history.is_empty() && !photo.versions.is_empty());
                assert!(photo.history.iter().all(|h| h.settings.optics.lens_profile == on), "History: {case:?}, {read}");
                assert!(photo.versions.iter().all(|v| v.settings.optics.lens_profile == on), "Versions: {case:?}, {read}");
                // (Lightroom's own "on" is the photo's edit, not its default)
                let reset = adobe.is_none() && preset || camera && adobe != Some(1);
                assert_eq!(photo.import_defaults().optics.lens_profile, reset, "Reset: {case:?}, {read}");
            };
            check(&s, !later);
            if later {
                s.execute("library.readOriginals", &serde_json::json!({})).unwrap();
                check(&s, true);
                let photo = s.catalog.photos().next().unwrap();
                let record = photo.embedded_lens.as_deref().map(|l| (l.on_by_default, l.warp.is_some()));
                assert_eq!(record, in_file.then_some((adobe != Some(1), true)), "{case:?}");
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn probed_original_is_counted_once_and_reimport_adds_nothing() {
        let dir = std::env::temp_dir().join(format!("lcc-lrcat-present-probes-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        let source = dir.join("source.lrcat");
        std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
        std::fs::write(&source, native_catalog(&photo_tables((dir.to_str().unwrap(), "")))).unwrap();
        let mut s = crate::Session::new();
        let probes = Arc::new(AtomicUsize::new(0));
        let calls = probes.clone();
        s.media.file_probe = Some(Arc::new(move |_| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, ..Default::default() })
        }));
        for expected in [1, 0] {
            let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source.clone(), false).unwrap();
            let prepared = job.prepare(&std::sync::Arc::new(AtomicBool::new(false))).unwrap();
            let completion = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap();
            assert_eq!(completion.report["imported"], expected);
            assert_eq!(completion.report["missing"], json!([]));
            assert_eq!(completion.report["failed"], json!([]));
            assert_eq!(s.catalog.len(), 1);
        }
        assert_eq!(probes.load(Ordering::Relaxed), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A record made from the catalog alone has the upright size a probe of its file would give (Lightroom keeps the
    /// stored size), so reading the original later doesn't turn it; a hostile size is clamped, never wrapped.
    #[test]
    fn a_catalog_only_record_of_a_turned_photo_is_upright() {
        for (orientation, w, h, want) in
            [("BC", json!(20), json!(10), (10, 20)), ("AB", json!(20), json!(10), (20, 10)), ("", json!(-5), json!(1e30), (0, u32::MAX))]
        {
            let mut data = sample();
            data.photos.retain(|p| p.source_id == 1);
            let p = &mut data.photos[0];
            p.image.insert("orientation".into(), json!(orientation));
            p.image.insert("fileWidth".into(), w);
            p.image.insert("fileHeight".into(), h);
            let mut s = crate::Session::new();
            apply(&mut s, data, false).unwrap();
            let photo = s.catalog.photos().next().unwrap();
            assert_eq!((photo.width, photo.height), want, "{orientation:?}");
        }
    }

    /// Issue #1303: with the originals read later, the catalog's photos are committed without opening one file, marked
    /// unread; reading them afterwards gives what the import that reads first gives, catalog data kept, and a second
    /// import adds nothing.
    #[test]
    fn originals_read_later_commit_first_then_match_an_import_that_reads_first() {
        let dir = std::env::temp_dir().join(format!("lcc-lrcat-read-later-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        let source = dir.join("source.lrcat");
        std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
        std::fs::write(&source, native_catalog(&photo_tables((dir.to_str().unwrap(), "")))).unwrap();
        let session = |probes: Arc<AtomicUsize>| {
            let mut s = crate::Session::new();
            s.media.file_probe = Some(Arc::new(move |_| {
                probes.fetch_add(1, Ordering::Relaxed);
                Ok(crate::media::ProbeInfo {
                    format: "ARW".into(),
                    width: 20,
                    height: 10,
                    file_size: 8,
                    content_hash: Some("abc".into()),
                    kind: lcc_catalog::MediaKind::Raw,
                    ..Default::default()
                })
            }));
            s
        };
        let first_probes = Arc::new(AtomicUsize::new(0));
        let mut first = session(first_probes.clone());
        first.execute("library.importLightroom", &json!({"path": source})).unwrap();
        let later_probes = Arc::new(AtomicUsize::new(0));
        let mut later = session(later_probes.clone());
        let r = later.execute("library.importLightroom", &json!({"path": source, "readOriginalsLater": true})).unwrap();
        assert_eq!(later_probes.load(Ordering::Relaxed), 0, "no original is read before the commit");
        assert_eq!(r["imported"], 1, "{r}");
        assert_eq!(r["missing"], json!([]), "an unread original is not missing: {r}");
        assert_eq!(r["originalsToRead"], 1, "{r}");
        let p = later.catalog.photos().next().unwrap().clone();
        assert!(crate::cmd::read_originals::is_unread(&p));
        assert_eq!(p.rating, 5, "catalog data is there at once");
        let read = later.execute("library.readOriginals", &json!({})).unwrap();
        assert_eq!(read["remaining"], 0, "{read}");
        let (a, b) = (first.catalog.photos().next().unwrap(), later.catalog.photos().next().unwrap());
        assert_eq!(b.content_hash.as_deref(), Some("abc"));
        assert_eq!((a.width, a.height, a.file_size, a.rating, a.flag), (b.width, b.height, b.file_size, b.rating, b.flag));
        assert_eq!(a.develop, b.develop, "the catalog's edits map the same either way");
        assert_eq!(a.meta.keywords, b.meta.keywords);
        let again = later.execute("library.importLightroom", &json!({"path": source, "readOriginalsLater": true})).unwrap();
        assert_eq!(again["imported"], 0, "{again}");
        assert_eq!(later.catalog.len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Importing a catalog and reading its originals later ends with the same metadata status for each photo as an
    /// import that reads them at once: in step where the sidecar agrees, a conflict where it says something else,
    /// none where there is no sidecar, changed in the catalog where it can't be read.
    #[test]
    fn originals_read_later_end_with_the_metadata_status_of_an_import_that_reads_first() {
        use SqlValue::{Integer as I, Null as N, Text as T};
        let dir = std::env::temp_dir().join(format!("lcc-lrcat-read-later-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        let packet = |rating: u8| {
            format!(
                r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="{rating}"/></rdf:RDF></x:xmpmeta>"#
            )
        };
        // (the catalog says rating 5 for each)
        let cases: [(&str, Option<String>); 4] = [
            ("same.ARW", Some(packet(5))),
            ("other.ARW", Some(packet(2))),
            ("bare.ARW", None),
            ("cut.ARW", Some("<x:xmpmeta><rdf:RDF><rdf:Description xmp:Rat".to_string())),
        ];
        let mut tables: Vec<(&str, &str, Vec<Vec<SqlValue>>)> =
            photo_tables((dir.to_str().unwrap(), "")).into_iter().map(|(n, c, row)| (n, c, vec![row])).collect();
        for (i, (name, sidecar)) in cases.iter().enumerate() {
            std::fs::write(dir.join("Photos").join(name), format!("original {name}")).unwrap();
            if let Some(x) = sidecar {
                std::fs::write(dir.join("Photos").join(name).with_extension("xmp"), x).unwrap();
            }
            if i == 0 {
                // (the first row of the fixture is this photo's)
                tables.iter_mut().find(|t| t.0 == "AgLibraryFile").unwrap().2[0][2] = T(name.to_string());
                continue;
            }
            let file = i as i64 + 1;
            tables.iter_mut().find(|t| t.0 == "AgLibraryFile").unwrap().2.push(vec![N, I(1), T(name.to_string())]);
            tables.iter_mut().find(|t| t.0 == "Adobe_images").unwrap().2.push(vec![
                N,
                T(format!("image-{file}")),
                I(file),
                T("ARW".into()),
                I(20),
                I(10),
                I(5),
                I(1),
            ]);
        }
        let source = dir.join("source.lrcat");
        std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();
        let session = || {
            let mut s = crate::Session::new();
            s.media.file_probe = Some(Arc::new(|path: &str| {
                Ok(crate::media::ProbeInfo {
                    format: "ARW".into(),
                    width: 20,
                    height: 10,
                    content_hash: Some(format!("hash {path}")),
                    ..Default::default()
                })
            }));
            s
        };
        let statuses = |s: &crate::Session| {
            let mut v: Vec<(String, lcc_catalog::XmpStatus, bool)> =
                s.catalog.photos().map(|p| (p.file_name.clone(), s.xmp_status(p.id), p.xmp.is_some())).collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        let mut first = session();
        let eager = first.execute("library.importLightroom", &json!({"path": source})).unwrap();
        assert_eq!(eager["imported"], 4, "{eager}");
        let mut later = session();
        later.execute("library.importLightroom", &json!({"path": source, "readOriginalsLater": true})).unwrap();
        assert!(later.catalog.photos().all(|p| p.xmp.is_none()), "nothing is compared before the originals are read");
        let read = later.execute("library.readOriginals", &json!({})).unwrap();
        assert_eq!(read["remaining"], 0, "{read}");
        assert_eq!(statuses(&later), statuses(&first));
        assert_eq!(read["sidecarsDisagree"], eager["sidecarsDisagree"], "{read} {eager}");
        let status = |name: &str| statuses(&later).into_iter().find(|s| s.0 == name).map(|s| s.1).unwrap();
        assert_eq!(status("same.ARW"), lcc_catalog::XmpStatus::InSync);
        assert_eq!(status("other.ARW"), lcc_catalog::XmpStatus::Conflict);
        assert_eq!(status("bare.ARW"), lcc_catalog::XmpStatus::Unknown);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An image row whose file record is gone (Lightroom keeps such rows, and its integrity check passes them) is left
    /// out with a warning instead of failing the whole import (issue #1588).
    #[test]
    fn an_image_without_a_file_record_is_left_out() {
        use SqlValue::{Integer as I, Null as N, Text as T};
        let mut tables: Vec<(&str, &str, Vec<Vec<SqlValue>>)> =
            photo_tables(("/catalog/", "")).into_iter().map(|(n, c, row)| (n, c, vec![row])).collect();
        let images = tables.iter_mut().find(|t| t.0 == "Adobe_images").unwrap();
        // a second image whose rootFile (99) has no AgLibraryFile row
        images.2.push(vec![N, T("orphan-image".into()), I(99), T("ARW".into()), I(20), I(10), I(0), I(0)]);
        let path = std::env::temp_dir().join(format!("app-orphan-catalog-{}.lrcat", std::process::id()));
        std::fs::write(&path, native_catalog_rows(&tables, None)).unwrap();
        let catalog = read(&path).unwrap();
        assert_eq!(catalog.photos.len(), 1, "the image that can be located is imported");
        assert_eq!(catalog.photos[0].uuid, "fixture-image");
        assert!(catalog.warnings.iter().any(|w| w.contains("image 2: missing file record; left out")), "{:?}", catalog.warnings);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_root_missing_here_is_found_relative_to_the_catalog() {
        let dir = std::env::temp_dir().join(format!("app-relocated-catalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Lightroom")).unwrap();
        std::fs::create_dir_all(dir.join("RAW")).unwrap();
        let path = dir.join("Lightroom").join("Lightroom.lrcat");
        std::fs::write(&path, native_catalog(&photo_tables(("C:/Users/me/Project/RAW/", "../RAW/")))).unwrap();
        let catalog = read(&path).unwrap();
        assert_eq!(Path::new(&catalog.photos[0].path), dir.join("RAW").join("Photos").join("test.ARW"));
        assert!(catalog.warnings.iter().any(|w| w.contains("relative to the catalog")), "{:?}", catalog.warnings);
        // a relative path that leads nowhere keeps the recorded one
        std::fs::write(&path, native_catalog(&photo_tables(("C:/Users/me/Project/RAW/", "../Elsewhere/")))).unwrap();
        let catalog = read(&path).unwrap();
        assert!(Path::new(&catalog.photos[0].path).starts_with("C:/Users/me/Project/RAW/"), "{}", catalog.photos[0].path);
        assert!(catalog.warnings.is_empty(), "{:?}", catalog.warnings);
        std::fs::remove_dir_all(dir).unwrap();
    }
    /// Issue #1361: the memory a catalog read may keep follows the machine (three quarters of what is free, half the
    /// machine when that isn't known), never drops below the floor, and the setting replaces it either way.
    #[test]
    fn the_import_memory_budget_follows_the_machine_and_the_setting() {
        const GIB: u64 = 1 << 30;
        let budget = |total, free, setting| import_memory_budget(total, free, setting) as u64;
        assert_eq!(budget(Some(64 * GIB), Some(40 * GIB), None), 30 * GIB);
        assert_eq!(budget(Some(64 * GIB), None, None), 32 * GIB);
        assert_eq!(budget(None, None, None), IMPORT_MEMORY_UNKNOWN);
        assert_eq!(budget(Some(64 * GIB), Some(GIB / 8), None), MIN_IMPORT_MEMORY, "never below the floor");
        assert_eq!(budget(Some(8 * GIB), Some(4 * GIB), Some(96.0)), 96 * GIB, "the setting may allow more");
        assert_eq!(budget(Some(8 * GIB), Some(4 * GIB), Some(0.5)), GIB / 2, "or less");
        for bad in [0.0, -3.0, f64::NAN, f64::INFINITY] {
            assert_eq!(budget(Some(8 * GIB), Some(4 * GIB), Some(bad)), 3 * GIB, "{bad} is no setting");
        }
    }

    /// Issue #1361: a catalog that needs more memory than its read may keep is refused as a whole, saying how to
    /// allow more, instead of past a fixed row count; and a table that would pass the budget fails the read rather
    /// than being skipped, so no photo comes in without what that table holds.
    #[test]
    fn a_catalog_past_the_memory_budget_is_refused_and_says_how_to_allow_more() {
        let dir = std::env::temp_dir().join(format!("app-lrcat-memory-budget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Budget.lrcat");
        std::fs::write(&path, native_catalog(&photo_tables(("/nowhere/", "")))).unwrap();
        let cancel = AtomicBool::new(false);
        let done = AtomicUsize::new(0);
        let read_within = |memory: usize| {
            let (reader, guard) = open_catalog(&path, &cancel).unwrap();
            read_lightroom(&path, Reader::with_memory(reader.db, 0, memory), guard, &cancel, &done)
        };
        let refused = read_within(64).unwrap_err();
        assert!(refused.contains("memory") && refused.contains(&lcc_brand::env_var(IMPORT_MEMORY_ENV)), "{refused}");
        assert_eq!(read_within(1 << 20).unwrap().photos.len(), 1, "with room, the same catalog reads");
        std::fs::remove_dir_all(dir).unwrap();

        use SqlValue::{Integer as I, Null as N, Text as T};
        let rows = (1..=20).map(|i| vec![N, T(format!("keyword {i} {}", "x".repeat(60))), I(0)]).collect();
        let bytes = native_catalog_rows(&[("AgLibraryKeyword", "id_local INTEGER PRIMARY KEY, name, parent", rows)], None);
        let mut warnings = Vec::new();
        let roomy = Reader::with_memory(Database::open_with_wal(bytes.clone(), &[]).unwrap(), 0, 1 << 20);
        assert_eq!(roomy.optional_table("AgLibraryKeyword", &mut warnings, &cancel).unwrap().len(), 20);
        let tight = Reader::with_memory(Database::open_with_wal(bytes, &[]).unwrap(), 0, 1024);
        assert!(tight.optional_table("AgLibraryKeyword", &mut warnings, &cancel).is_err(), "not skipped with a warning");
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    /// Upstream #3674: the XMP bound is per packet: many small ones all stay however many there are, and one
    /// past the bound is left off its row, named, while the others keep theirs.
    #[test]
    fn xmp_is_bounded_per_packet_not_as_a_running_total() {
        use SqlValue::{Integer as I, Null as N, Text as T};
        let rows = vec![
            vec![N, I(1), T("<x:xmpmeta/>".into())],
            vec![N, I(2), T("<x:xmpmeta/>".into())],
            vec![N, I(3), T("<x:xmpmeta>padding</x:xmpmeta>".into())],
        ];
        let bytes = native_catalog_rows(&[("Adobe_AdditionalMetadata", "id_local INTEGER PRIMARY KEY, image, xmp", rows)], None);
        let reader = Reader::new(Database::open_with_wal(bytes, &[]).unwrap(), 0);
        let cancel = AtomicBool::new(false);
        let (rows, warnings) = reader.xmp_table_within(&cancel, 12).unwrap();
        assert_eq!(rows.len(), 2, "the two packets within the bound are kept, the one past it is not");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("exceed"), "{warnings:?}");
    }

    #[test]
    fn reads_native_sqlite_tables_without_lightroom_or_external_processes() {
        let fixture = sparse_catalog_fixture(false);
        let catalog = read(&fixture.path).expect("synthetic native SQLite catalog");
        assert_eq!(catalog.photos.len(), 1);
        assert_eq!(catalog.photos[0].uuid, "synthetic-large-catalog-uuid");
        assert_eq!(number(&catalog.photos[0].image, "rating"), 5);
        assert!(catalog.photos[0].path.ends_with("test.ARW"));
        std::fs::write(&fixture.path, b"bad catalog").expect("replace only the unique synthetic source with invalid bytes");
        assert!(read(&fixture.path).is_err());
    }

    #[test]
    fn originals_on_network_shares_are_followed_wherever_the_catalog_is() {
        // Fork difference (README → Network drives and shares): upstream refuses an original on a
        // share other than the catalog's own; the fork follows it, so a catalog on this computer with
        // its originals on a NAS imports them (missing while the NAS is unreachable, as here).
        let dir = std::env::temp_dir().join(format!("app-lrcat-remote-roots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
        let source = dir.join("source.lrcat");
        for root in [r"\192.0.2.1\share\", "file://192.0.2.1/s/"] {
            std::fs::write(&source, native_catalog(&photo_tables((root, "")))).unwrap();
            let catalog = read(&source).unwrap();
            // followed (Windows), or not a path on this computer (a UNC path read on Linux or macOS): never refused
            assert!(!matches!(catalog.photos[0].original, Original::Refused(_)), "{root}: {:?}", catalog.photos[0]);
            assert!(!catalog.photos[0].original_is_file(), "{root}: the share is unreachable here");
            assert!(!catalog.warnings.iter().any(|w| w.contains("not opened")), "{root}: {:?}", catalog.warnings);
            let mut s = crate::Session::new();
            let report = import(&mut s, &source, false).unwrap();
            assert_eq!(report["missing"].as_array().map(Vec::len), Some(1), "{root}: {report}");
            assert!(!s.catalog.is_empty(), "{root}: the photo is catalogued, as missing until the share is reachable");
        }
        if cfg!(unix) {
            // `//<local folder>/` is that local folder on Linux and macOS: followed and found
            std::fs::write(&source, native_catalog(&photo_tables((&format!("/{}/", dir.display()), "")))).unwrap();
            assert!(read(&source).unwrap().photos[0].original_is_file());
        }
        // An absolute folder path would replace the root.
        let mut tables = photo_tables((dir.to_str().unwrap(), ""));
        tables[1].2[2] = SqlValue::Text(format!("{}/Photos/", dir.display()));
        std::fs::write(&source, native_catalog(&tables)).unwrap();
        assert!(matches!(read(&source).unwrap().photos[0].original, Original::Refused(_)));
        // A root beside the catalog is followed.
        std::fs::write(&source, native_catalog(&photo_tables((dir.to_str().unwrap(), "")))).unwrap();
        let catalog = read(&source).unwrap();
        assert_eq!(catalog.photos[0].original, Original::Local);
        assert!(catalog.photos[0].original_is_file());
        // A root that moved is found through its path relative to the catalog.
        std::fs::write(&source, native_catalog(&photo_tables((r"\\192.0.2.1\share\", "./")))).unwrap();
        let catalog = read(&source).unwrap();
        assert!(catalog.photos[0].original_is_file(), "{:?}", catalog.photos[0]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    /// One oversized record is left out and noted; the table itself still reads (issue #1311).
    fn an_oversized_record_is_noted_and_its_table_still_reads() {
        let mut main = vec![0u8; 2 * 512];
        main[..16].copy_from_slice(b"SQLite format 3\0");
        main[16..18].copy_from_slice(&512u16.to_be_bytes());
        main[18] = 1;
        main[19] = 1;
        main[21] = 64;
        main[22] = 32;
        main[23] = 32;
        main[28..32].copy_from_slice(&2u32.to_be_bytes());
        main[44..48].copy_from_slice(&4u32.to_be_bytes());
        main[56..60].copy_from_slice(&1u32.to_be_bytes());
        let sql = "CREATE TABLE optional_history (payload BLOB)";
        let schema = vec![
            SqlValue::Text("table".into()),
            SqlValue::Text("optional_history".into()),
            SqlValue::Text("optional_history".into()),
            SqlValue::Integer(2),
            SqlValue::Text(sql.into()),
        ];
        leaf_one(&mut main[..512], 100, 1, &schema);
        let page = &mut main[512..];
        page[0] = 0x0d;
        page[3..5].copy_from_slice(&1u16.to_be_bytes());
        let mut cell = varint((64 * 1024 * 1024 + 1) as u64);
        cell.extend(varint(1));
        let start = 500 - cell.len();
        page[start..start + cell.len()].copy_from_slice(&cell);
        page[8..10].copy_from_slice(&u16::try_from(start).unwrap_or(0).to_be_bytes());
        page[5..7].copy_from_slice(&u16::try_from(start).unwrap_or(0).to_be_bytes());
        let db = Database::open_with_wal(main, &[]).unwrap();
        let reader = Reader::new(db, 0);
        let mut warnings = Vec::new();
        let cancel = AtomicBool::new(false);
        let rows = reader.optional_table("optional_history", &mut warnings, &cancel).unwrap();
        assert!(rows.is_empty());
        assert!(warnings.is_empty(), "the table is not skipped: {warnings:?}");
        let notes = reader.take_notes();
        assert!(notes.iter().any(|n| n.contains("optional_history") && n.contains("1 record") && n.contains("too large")), "{notes:?}");
    }

    /// A Lightroom catalog's Apple ProRAW edit keeps the look's parameters as a nested table
    /// (`Look = { Name = "Apple ProRaw", Parameters = { ProfileGainTableMap = 100 } }`): the raw's own
    /// local tone mapping comes over, so the photo renders as bright as in Lightroom.
    #[test]
    fn apple_proraw_look_turns_on_the_camera_local_tone_mapping() {
        let settings = |gain: u32| {
            format!(
                "s = {{ CameraProfile = \"Apple Embedded Color Profile\", Exposure2012 = 0.4, Contrast2012 = 10, Vibrance = 30, \
                 Look = {{ Name = \"Apple ProRaw\", Amount = 1, UUID = \"D866CAE82BD24C3F896B6762BDDA6C50\", \
                 Parameters = {{ Version = \"18.5.1\", ProcessVersion = \"15.4\", ConvertToGrayscale = false, ProfileGainTableMap = {gain} }} }} }}"
            )
        };
        let map = |s: &str| mapped_settings(s, crate::crs::Target::RawAbsolute, 1.5, Orientation::Normal, 1.5).unwrap();
        let (partial, _) = map(&settings(100));
        assert_eq!(partial["profile"]["camera_local_tone"], true, "{partial}");
        assert_eq!(partial["light"]["exposure"], 0.4);
        let (partial, _) = map(&settings(0));
        assert_eq!(partial["profile"]["camera_local_tone"], false, "{partial}");
        // an edit without the look leaves the option alone
        let (partial, _) = map("s = { Exposure2012 = 0.4 }");
        assert!(partial.pointer("/profile/camera_local_tone").is_none(), "{partial}");
    }

    /// Issue #1234: develop settings are streamed into the photos, and a develop table that can't be read fails the
    /// import with a clear error instead of a warning that every photo arrives unedited.
    #[test]
    fn develop_settings_reach_the_photos_and_an_unreadable_table_fails_the_import() {
        use SqlValue::{Integer as I, Null as N, Text as T};
        let mut tables = photo_tables(("/catalog/", ""));
        tables.push(("Adobe_imageDevelopSettings", "id_local INTEGER PRIMARY KEY, image, text", vec![N, I(1), T("s = { Exposure2012 = 1 }".into())]));
        let path = std::env::temp_dir().join(format!("app-develop-catalog-{}.lrcat", std::process::id()));
        let mut bytes = native_catalog(&tables);
        std::fs::write(&path, &bytes).unwrap();
        let catalog = read(&path).unwrap();
        assert_eq!(catalog.photos[0].settings, "s = { Exposure2012 = 1 }");
        // The develop table's page (the fifth table, page 6) turns into an index page this reader refuses.
        bytes[5 * 2048] = 0x0a;
        std::fs::write(&path, &bytes).unwrap();
        let error = read(&path).unwrap_err();
        assert!(error.contains("develop settings could not be read"), "{error}");
        std::fs::remove_file(path).unwrap();
    }

    /// Every shape of `Adobe_images.captureTime`, read from a catalog file and imported: a year or a month alone (a
    /// scanned print's date; Lightroom also has it in the photo's XMP as `photoshop:DateCreated`) is kept as stated,
    /// as is every full time; what isn't a date is left out with one warning naming the image, its value stays in the
    /// import archive, and nothing panics.
    #[test]
    fn every_capture_time_shape_imports_as_stated_or_is_left_out() {
        use crate::lightroom_fixture::{self as fixture, Field, Table, text as t};
        // (captureTime, what the library keeps; None = left out with a warning, or nothing to keep)
        let shapes: &[(&str, Option<&str>)] = &[
            ("1983", Some("1983")),
            ("1983-04", Some("1983-04")),
            ("1983-04-12", Some("1983-04-12")),
            ("2024-01-16T12:34:56", Some("2024-01-16T12:34:56")),
            ("2024-01-16T12:34:56.12", Some("2024-01-16T12:34:56.12")),
            ("2024-01-16T12:34:56.123", Some("2024-01-16T12:34:56.123")),
            ("2024-01-16T12:34:56.123456", Some("2024-01-16T12:34:56.123456")),
            ("2024-01-16T12:34", Some("2024-01-16T12:34")),
            ("2024-01-16T12:34:56-07:00", Some("2024-01-16T12:34:56-07:00")),
            ("2024-01-16T12:34:56Z", Some("2024-01-16T12:34:56Z")),
            // a date with text after it reads and is kept, as before: Edit Capture Time counts it `unreadable`
            ("2024-01-16T12:34:56junk", Some("2024-01-16T12:34:56junk")),
            ("", None),
            ("1983-13", None),
            ("0000", None),
            ("2026-02-30", None),
            ("garbage", None),
            ("１９８３", None),
            ("1983-０4", None),
        ];
        let partial = |c: &str| c == "1983" || c == "1983-04";
        // Lightroom's `Adobe_AdditionalMetadata.xmp` for a file that states only `photoshop:DateCreated`
        let xmp = |date: &str| {
            fixture::compressed(&format!(
                "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
                 <rdf:Description rdf:about=\"\" xmlns:photoshop=\"http://ns.adobe.com/photoshop/1.0/\" \
                 photoshop:DateCreated=\"{date}\"/></rdf:RDF></x:xmpmeta>"
            ))
        };
        let n = |i: usize| i64::try_from(i + 1).unwrap();
        let tables = vec![
            Table {
                name: "AgLibraryRootFolder",
                columns: "id_local INTEGER PRIMARY KEY, id_global UNIQUE NOT NULL, absolutePath UNIQUE NOT NULL DEFAULT '', name NOT NULL DEFAULT '', relativePathFromCatalog",
                rows: vec![vec![Field::Integer(1), t("root-1"), t("/missing/scans/"), t("scans"), Field::Null]],
            },
            Table {
                name: "AgLibraryFolder",
                columns: "id_local INTEGER PRIMARY KEY, id_global UNIQUE NOT NULL, pathFromRoot NOT NULL DEFAULT '', rootFolder INTEGER NOT NULL DEFAULT 0",
                rows: vec![vec![Field::Integer(1), t("folder-1"), t("Photos/"), Field::Integer(1)]],
            },
            Table {
                name: "AgLibraryFile",
                columns: "id_local INTEGER PRIMARY KEY, id_global UNIQUE NOT NULL, baseName NOT NULL DEFAULT '', extension NOT NULL DEFAULT '', folder INTEGER NOT NULL DEFAULT 0, idx_filename NOT NULL DEFAULT ''",
                rows: (0..shapes.len())
                    .map(|i| {
                        vec![
                            Field::Integer(n(i)),
                            t(&format!("file-{i}")),
                            t(&format!("scan{i}")),
                            t("jpg"),
                            Field::Integer(1),
                            t(&format!("scan{i}.jpg")),
                        ]
                    })
                    .collect(),
            },
            Table {
                name: "Adobe_images",
                columns: "id_local INTEGER PRIMARY KEY, id_global UNIQUE NOT NULL, captureTime, fileFormat NOT NULL DEFAULT 'unset', fileHeight, fileWidth, rootFile INTEGER NOT NULL DEFAULT 0",
                rows: shapes
                    .iter()
                    .enumerate()
                    .map(|(i, (c, _))| {
                        let captured = if c.is_empty() { Field::Null } else { t(c) };
                        vec![
                            Field::Integer(n(i)),
                            t(&format!("image-{i}")),
                            captured,
                            t("JPG"),
                            Field::Integer(10),
                            Field::Integer(20),
                            Field::Integer(n(i)),
                        ]
                    })
                    .collect(),
            },
            Table {
                name: "Adobe_AdditionalMetadata",
                columns: "id_local INTEGER PRIMARY KEY, image INTEGER, xmp",
                rows: shapes
                    .iter()
                    .enumerate()
                    .filter(|(_, (c, _))| partial(c))
                    .map(|(i, (c, _))| vec![Field::Integer(n(i)), Field::Integer(n(i)), Field::Blob(xmp(c))])
                    .collect(),
            },
        ];
        let dir = fixture::dir("capture-time-shapes");
        let path = dir.join("shapes.lrcat");
        fixture::write(&path, &tables);
        let catalog = read(&path).unwrap();
        assert_eq!(catalog.photos.len(), shapes.len(), "{:?}", catalog.skipped);
        // the catalog's own value stays in the import archive, whatever the library keeps
        let archived = fixture::read_archive(&crate::lightroom_archive::store(&dir.join("Interop"), &catalog).unwrap().path);
        for photo in archived["photos"].as_array().unwrap() {
            let i = usize::try_from(photo["source_id"].as_i64().unwrap() - 1).unwrap();
            let (c, _) = shapes[i];
            let want = if c.is_empty() { Value::Null } else { json!(c) };
            assert_eq!(photo["image"]["captureTime"], want, "archived captureTime of image {}", i + 1);
        }
        let mut s = crate::Session::new();
        let r = apply(&mut s, catalog, false).unwrap();
        let mut warnings = Vec::new();
        for (i, (c, kept)) in shapes.iter().enumerate() {
            let id = PhotoId(r["mapping"][(i + 1).to_string()].as_u64().unwrap_or_else(|| panic!("image {} not imported: {r}", i + 1)));
            assert_eq!(s.catalog.photo(id).unwrap().captured.as_deref(), *kept, "captureTime “{c}”: {r}");
            if kept.is_none() && !c.is_empty() {
                warnings.push(format!("image {}: capture time “{c}” is not a date; imported without it", i + 1));
            }
        }
        let got: Vec<&str> = r["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|w| w.contains("capture time")).collect();
        assert_eq!(got, warnings, "one warning for each time that isn't a date, none for a partial one: {r}");
        // a reimport over the same records sets the same times again, partial ones included
        let again = apply(&mut s, read(&path).unwrap(), false).unwrap();
        assert_eq!(again["mapping"], r["mapping"]);
        for (i, (c, kept)) in shapes.iter().enumerate() {
            let id = PhotoId(r["mapping"][(i + 1).to_string()].as_u64().unwrap());
            assert_eq!(s.catalog.photo(id).unwrap().captured.as_deref(), *kept, "reimported captureTime “{c}”");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The reported failure: photos whose originals are on disk are added as files first and get Lightroom's capture
    /// time through `SetCaptured`, so one year-only date used to fail the whole import ("not a date: 1983"). Now every
    /// photo imports: a partial date as stated, one that isn't a date without it.
    #[test]
    fn a_partial_capture_time_on_a_file_on_disk_doesnt_fail_the_import() {
        use crate::lightroom_fixture::{self as fixture, Field, Table, text as t};
        let shapes = ["1983", "1983-04", "2024-01-16T12:34:56", "garbage"];
        let dir = fixture::dir("capture-time-on-disk");
        let originals = dir.join("originals");
        std::fs::create_dir_all(originals.join("Photos")).unwrap();
        for i in 0..shapes.len() {
            crate::tests_xmp::write_png(&originals.join("Photos").join(format!("scan{i}.png")), u8::try_from(i).unwrap());
        }
        let n = |i: usize| i64::try_from(i + 1).unwrap();
        let tables = vec![
            Table {
                name: "AgLibraryRootFolder",
                columns: "id_local INTEGER PRIMARY KEY, id_global UNIQUE NOT NULL, absolutePath UNIQUE NOT NULL DEFAULT '', name NOT NULL DEFAULT '', relativePathFromCatalog",
                rows: vec![vec![Field::Integer(1), t("root-1"), Field::Text(format!("{}/", originals.display())), t("originals"), Field::Null]],
            },
            Table {
                name: "AgLibraryFolder",
                columns: "id_local INTEGER PRIMARY KEY, id_global UNIQUE NOT NULL, pathFromRoot NOT NULL DEFAULT '', rootFolder INTEGER NOT NULL DEFAULT 0",
                rows: vec![vec![Field::Integer(1), t("folder-1"), t("Photos/"), Field::Integer(1)]],
            },
            Table {
                name: "AgLibraryFile",
                columns: "id_local INTEGER PRIMARY KEY, id_global UNIQUE NOT NULL, baseName NOT NULL DEFAULT '', extension NOT NULL DEFAULT '', folder INTEGER NOT NULL DEFAULT 0, idx_filename NOT NULL DEFAULT ''",
                rows: (0..shapes.len())
                    .map(|i| {
                        vec![
                            Field::Integer(n(i)),
                            t(&format!("file-{i}")),
                            t(&format!("scan{i}")),
                            t("png"),
                            Field::Integer(1),
                            t(&format!("scan{i}.png")),
                        ]
                    })
                    .collect(),
            },
            Table {
                name: "Adobe_images",
                columns: "id_local INTEGER PRIMARY KEY, id_global UNIQUE NOT NULL, captureTime, fileFormat NOT NULL DEFAULT 'unset', fileHeight, fileWidth, rootFile INTEGER NOT NULL DEFAULT 0",
                rows: shapes
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        vec![
                            Field::Integer(n(i)),
                            t(&format!("image-{i}")),
                            t(c),
                            t("PNG"),
                            Field::Integer(8),
                            Field::Integer(8),
                            Field::Integer(n(i)),
                        ]
                    })
                    .collect(),
            },
        ];
        let path = dir.join("on-disk.lrcat");
        fixture::write(&path, &tables);
        let mut s = crate::Session::new().with_fs();
        let r = apply(&mut s, read(&path).unwrap(), false).unwrap();
        assert_eq!(r["missing"], json!([]), "the originals are on disk: {r}");
        let kept: Vec<_> = (0..shapes.len())
            .map(|i| {
                let id = PhotoId(r["mapping"][(i + 1).to_string()].as_u64().unwrap_or_else(|| panic!("image {} not imported: {r}", i + 1)));
                s.catalog.photo(id).unwrap().captured.clone()
            })
            .collect();
        assert_eq!(kept[..3], [Some("1983".into()), Some("1983-04".into()), Some("2024-01-16T12:34:56".into())], "{r}");
        assert_ne!(kept[3].as_deref(), Some("garbage"), "{r}");
        assert!(r["warnings"].to_string().contains("image 4: capture time “garbage” is not a date"), "{r}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A record an earlier version stored with a capture time that isn't a date keeps it on a reimport, with a warning,
    /// rather than take Lightroom's (undoing the import could not put it back); a new virtual copy doesn't inherit it.
    #[test]
    fn a_stored_capture_time_that_is_not_a_date_is_kept_and_not_inherited() {
        let mut s = crate::Session::new();
        let r = apply(&mut s, sample(), false).unwrap();
        let master = PhotoId(r["mapping"]["1"].as_u64().unwrap());
        let mut broken = (**s.catalog.photo(master).unwrap()).clone();
        broken.captured = Some("garbage".into());
        // as an earlier version stored it, past the check `SetCaptured` makes
        s.commit("Earlier import", Op::Batch { ops: vec![Op::RemovePhoto { id: master }, Op::AddPhoto { photo: Box::new(broken) }] }).unwrap();
        // Lightroom's own time isn't applied over it
        let mut data = sample();
        data.photos.retain(|p| p.source_id == 1);
        let again = apply(&mut s, data, false).unwrap();
        assert_eq!(s.catalog.photo(master).unwrap().captured.as_deref(), Some("garbage"), "{again}");
        assert!(again["warnings"].to_string().contains("image 1: the library's capture time “garbage” is not a date"), "{again}");
        // a copy new this time starts from the stored master (whose time this catalog doesn't state) but not its time
        let mut data = sample();
        data.photos.iter_mut().for_each(|p| drop(p.image.remove("captureTime")));
        for p in &mut data.photos {
            if p.source_id == 2 {
                p.source_id = 3;
                p.uuid = "test-copy-2".into();
                p.image.insert("id_local".into(), json!(3));
            }
        }
        let again = apply(&mut s, data, false).unwrap();
        assert_eq!(s.catalog.photo(master).unwrap().captured.as_deref(), Some("garbage"), "{again}");
        let copy = PhotoId(again["mapping"]["3"].as_u64().unwrap());
        assert_eq!(s.catalog.photo(copy).unwrap().captured, None, "{again}");
        assert!(again["warnings"].to_string().contains("image 3: inherited capture time “garbage” is not a date"), "{again}");
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(master).unwrap().captured.as_deref(), Some("garbage"), "undo leaves it as it was");
    }

    /// Settings read from a file's XMP while this import adds it are not edits the library had: the
    /// catalog's settings and history win, for embedded XMP and sidecars alike, without
    /// `updateExisting`, and a setting the catalog leaves out (Lightroom omits those at zero) is
    /// taken neither from the file nor from a default import preset.
    #[test]
    fn a_photo_this_import_adds_takes_the_catalogs_settings_over_its_files_xmp() {
        let dir = crate::tests_xmp::temp_dir("lightroom-embedded-edits");
        let saved = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+1.00" crs:Dehaze="0" crs:Clarity2012="+20"/></rdf:RDF></x:xmpmeta>"#;
        let dng = dir.join("embedded.dng");
        std::fs::write(&dng, crate::tests_xmp::synthetic_dng_with(Some(saved), Default::default())).unwrap();
        let raw = dir.join("sidecar.dng");
        std::fs::write(&raw, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        std::fs::write(dir.join("sidecar.xmp"), saved).unwrap();
        let photo = |id: i64, path: &Path| CatalogPhoto {
            source_id: id,
            uuid: format!("photo-{id}"),
            path: path.to_string_lossy().into(),
            image: row(json!({"id_local":id,"fileFormat":"DNG","fileWidth":32,"fileHeight":24})),
            settings: "s = { Exposure2012 = 1, Dehaze = -50 }".into(),
            xmp: String::new(),
            keywords: Vec::new(),
            history: vec![
                row(json!({"id_local":id * 10,"dateCreated":1.0,"name":"Exposure","text":"s = { Exposure2012 = 1 }"})),
                row(json!({"id_local":id * 10 + 1,"dateCreated":2.0,"name":"Dehaze","text":"s = { Exposure2012 = 1, Dehaze = -50 }"})),
            ],
            snapshots: Vec::new(),
            caption: String::new(),
            rights: CatalogRights::default(),
            original: Original::Local,
            as_shot_white: None,
            capture_one: None,
        };
        let data = CatalogImport {
            source: "test.lrcat".into(),
            photos: vec![photo(1, &dng), photo(2, &raw)],
            collections: Vec::new(),
            members: Vec::new(),
            collection_content: Vec::new(),
            stacks: Vec::new(),
            warnings: Vec::new(),
            skipped: Vec::new(),
        };
        let mut s = crate::Session::new().with_fs();
        // a default import preset sets a value the catalog leaves out too
        let added = s.add_presets(vec![lcc_develop::Preset {
            id: "look".into(),
            name: "Look".into(),
            group: "g".into(),
            settings: json!({"effects": {"texture": 12.0}}),
            favorite: false,
            builtin: false,
        }]);
        s.import_defaults.raw_preset = added.first().cloned();
        let r = apply(&mut s, data, false).unwrap();
        assert_eq!(r["imported"], 2, "{r}");
        assert_eq!(r["preservedExistingEdits"], 0, "the library held nothing before the import: {r}");
        assert_eq!(r["historySteps"], 4, "each photo's two Lightroom steps are imported: {r}");
        for p in s.catalog.photos() {
            assert_eq!(p.develop.light.exposure, 1.0, "{}: the file's saved exposure and the catalog's agree", p.file_name);
            assert_eq!(p.develop.effects.dehaze, -50.0, "{}: the catalog's later edit is kept, not the file's", p.file_name);
            assert_eq!(p.develop.effects.clarity, 0.0, "{}: a setting the catalog leaves out is not taken from the file", p.file_name);
            assert_eq!(p.develop.effects.texture, 0.0, "{}: nor from a default import preset", p.file_name);
            let labels: Vec<_> = p.history.iter().map(|h| h.label.as_str()).collect();
            assert_eq!(labels, ["Exposure", "Dehaze"], "{}: the photo's Lightroom history is imported", p.file_name);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue #1312: after the import each photo's metadata status says whether its sidecar agrees with the catalog.
    /// One that agrees (keywords in another order too) is in step; one with an extra keyword or another copyright is a
    /// conflict (never read automatically: the catalog's values stay), named in the warnings; a photo without a
    /// sidecar has no status. None reads "changed in the catalog", as every photo did before.
    #[test]
    fn imported_photos_start_in_step_or_in_conflict_with_their_sidecars() {
        use lcc_catalog::XmpStatus;
        let dir = crate::tests_xmp::temp_dir("lightroom-sidecar-status");
        let packet = |keywords: &[&str], rights: &str| {
            let items: String = keywords.iter().map(|k| format!("<rdf:li>{k}</rdf:li>")).collect();
            format!(
                r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/" xmp:Rating="3"><dc:subject><rdf:Bag>{items}</rdf:Bag></dc:subject><dc:rights><rdf:Alt><rdf:li xml:lang="x-default">{rights}</rdf:li></rdf:Alt></dc:rights></rdf:Description></rdf:RDF></x:xmpmeta>"#
            )
        };
        let catalog_packet = packet(&["PCA", "Race"], "Catalog rights");
        let cases: [(&str, Option<String>, XmpStatus); 5] = [
            ("same", Some(catalog_packet.clone()), XmpStatus::InSync),
            ("reordered", Some(packet(&["Race", "PCA"], "Catalog rights")), XmpStatus::InSync),
            ("extra", Some(packet(&["PCA", "Race", "Tagged elsewhere"], "Catalog rights")), XmpStatus::Conflict),
            ("rights", Some(packet(&["PCA", "Race"], "Sidecar rights")), XmpStatus::Conflict),
            ("bare", None, XmpStatus::Unknown),
        ];
        let mut photos = Vec::new();
        for (i, (name, sidecar, _)) in cases.iter().enumerate() {
            let raw = dir.join(format!("{name}.dng"));
            // (different pixels: identical files would be one photo and its duplicates)
            let pixels: Vec<u16> = (0..32 * 24).map(|p| 256 + (p * 7 + i * 101) as u16).collect();
            std::fs::write(&raw, crate::tests_xmp::synthetic_dng_of(32, 24, "RGGB", pixels, None, Default::default())).unwrap();
            if let Some(xmp) = sidecar {
                std::fs::write(dir.join(format!("{name}.xmp")), xmp).unwrap();
            }
            let id = i as i64 + 1;
            photos.push(CatalogPhoto {
                source_id: id,
                uuid: format!("photo-{id}"),
                path: raw.to_string_lossy().into(),
                image: row(json!({"id_local":id,"fileFormat":"DNG","fileWidth":32,"fileHeight":24,"rating":3})),
                settings: String::new(),
                xmp: catalog_packet.clone(),
                keywords: vec!["PCA".into(), "Race".into()],
                history: Vec::new(),
                snapshots: Vec::new(),
                caption: String::new(),
                rights: CatalogRights::default(),
                original: Original::Local,
                as_shot_white: None,
                capture_one: None,
            });
        }
        let data = CatalogImport {
            source: "test.lrcat".into(),
            photos,
            collections: Vec::new(),
            members: Vec::new(),
            collection_content: Vec::new(),
            stacks: Vec::new(),
            warnings: Vec::new(),
            skipped: Vec::new(),
        };
        let mut s = crate::Session::new().with_fs();
        let r = apply(&mut s, data, false).unwrap();
        assert_eq!(r["imported"], 5, "{r}");
        for (i, (name, _, want)) in cases.iter().enumerate() {
            let id = PhotoId(r["mapping"][(i + 1).to_string()].as_u64().unwrap());
            let p = s.catalog.photo(id).unwrap();
            // the catalog's values were imported, whatever the sidecar says
            assert_eq!(p.meta.copyright, "Catalog rights", "{name}");
            assert!(!p.meta.keywords.iter().any(|k| k == "Tagged elsewhere"), "{name}");
            assert_eq!(s.xmp_status(id), *want, "{name}");
        }
        assert_eq!(r["sidecarsDisagree"], 2, "{r}");
        assert!(r["warnings"].to_string().contains("2 photos' XMP sidecars say something other than the catalog"), "{r}");
        // nothing reads a conflict automatically; Read Metadata from File settles it with the sidecar's values
        let extra = PhotoId(r["mapping"]["3"].as_u64().unwrap());
        let auto = s.execute("photo.autoReadMetadata", &json!({"ids": [extra.0]})).unwrap();
        assert_eq!(auto["conflicts"], json!([extra.0]), "{auto}");
        assert!(!s.catalog.photo(extra).unwrap().meta.keywords.iter().any(|k| k == "Tagged elsewhere"));
        s.selection.ids = vec![extra];
        s.execute("photo.readMetadataFromFile", &json!({"ids": [extra.0]})).unwrap();
        assert!(s.catalog.photo(extra).unwrap().meta.keywords.iter().any(|k| k == "Tagged elsewhere"));
        assert_eq!(s.xmp_status(extra), XmpStatus::InSync);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A catalog row whose develop text can't be read leaves a new photo with what its file's XMP and
    /// the default import preset gave it, not the camera's defaults (and shows that both reach it).
    #[test]
    fn unreadable_catalog_settings_leave_a_new_photos_file_settings() {
        let dir = crate::tests_xmp::temp_dir("lightroom-unreadable-settings");
        let saved = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Clarity2012="+20"/></rdf:RDF></x:xmpmeta>"#;
        let dng = dir.join("embedded.dng");
        std::fs::write(&dng, crate::tests_xmp::synthetic_dng_with(Some(saved), Default::default())).unwrap();
        let data = CatalogImport {
            source: "test.lrcat".into(),
            photos: vec![CatalogPhoto {
                source_id: 1,
                uuid: "photo-1".into(),
                path: dng.to_string_lossy().into(),
                image: row(json!({"id_local":1,"fileFormat":"DNG","fileWidth":32,"fileHeight":24})),
                settings: format!("s = {}0{}", "{".repeat(1000), "}".repeat(1000)),
                xmp: String::new(),
                keywords: Vec::new(),
                history: Vec::new(),
                snapshots: Vec::new(),
                caption: String::new(),
                rights: CatalogRights::default(),
                original: Original::Local,
                as_shot_white: None,
                capture_one: None,
            }],
            collections: Vec::new(),
            members: Vec::new(),
            collection_content: Vec::new(),
            stacks: Vec::new(),
            warnings: Vec::new(),
            skipped: Vec::new(),
        };
        let mut s = crate::Session::new().with_fs();
        let added = s.add_presets(vec![lcc_develop::Preset {
            id: "look".into(),
            name: "Look".into(),
            group: "g".into(),
            settings: json!({"effects": {"texture": 12.0}}),
            favorite: false,
            builtin: false,
        }]);
        s.import_defaults.raw_preset = added.first().cloned();
        let r = apply(&mut s, data, false).unwrap();
        assert_eq!(r["imported"], 1, "{r}");
        assert!(
            r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().is_some_and(|w| w.contains("settings"))),
            "the unreadable settings are reported: {r}"
        );
        let p = s.catalog.photos().next().unwrap();
        assert_eq!(p.develop.effects.clarity, 20.0, "the file's XMP is kept when the catalog's settings can't be read");
        assert_eq!(p.develop.effects.texture, 12.0, "and so is the default import preset");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A browsed (Local) photo joins the library through the import's add step, or, when its original
    /// is offline, through the catalog import alone. Settings browsing read from its file are not the
    /// library's edits and give way to the catalog's settings and history; a change made after
    /// browsing is kept, as for any other existing record.
    #[test]
    fn a_browsed_photo_keeps_only_edits_made_after_browsing() {
        use crate::lightroom_fixture::{self as fixture, Table};
        for (changed, offline) in [(true, false), (false, false), (true, true), (false, true)] {
            let dir = fixture::dir(&format!("browsed-edits-{changed}-{offline}"));
            let originals = dir.join("originals");
            std::fs::create_dir_all(originals.join("Photos")).unwrap();
            let original = originals.join("Photos/test.ARW");
            if !offline {
                std::fs::write(&original, b"original").unwrap();
            }
            let mut tables = fixture::one_photo(&originals, "s = { Dehaze = -50 }");
            tables.push(Table {
                name: "Adobe_libraryImageDevelopHistoryStep",
                columns: fixture::HISTORY_COLUMNS,
                rows: vec![fixture::history_step(2, 1, 10.0, "Dehaze", fixture::text("s = { Dehaze = -50 }"))],
            });
            let source = dir.join("source.lrcat");
            fixture::write(&source, &tables);
            let mut s = crate::Session::new();
            s.media.file_probe =
                Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, ..Default::default() })));
            let id = s.catalog.alloc_photo_id();
            let mut browsed = Photo::new(id, Source::File { path: original.to_string_lossy().into() }, "test.ARW", "ARW", 20, 10, "before");
            browsed.local = true;
            // as browsing a raw whose file's XMP holds develop settings leaves it
            let mut from_file = (*browsed.develop).clone();
            from_file.effects.dehaze = 10.0;
            // a setting the catalog's develop text leaves out (Lightroom omits those at zero)
            from_file.effects.clarity = 15.0;
            browsed.develop = Arc::new(from_file);
            browsed.edited = Some("before".into());
            browsed.set_local_baseline();
            s.commit("Browse folder", Op::AddPhoto { photo: Box::new(browsed) }).unwrap();
            if changed {
                let mut edit = (*s.catalog.photo(id).unwrap().develop).clone();
                edit.effects.dehaze = 25.0;
                s.set_develop(id, edit, "Personal edit").unwrap();
            }
            let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source, false).unwrap();
            let prepared = job.prepare(&std::sync::Arc::new(AtomicBool::new(false))).unwrap();
            let report = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
            assert_eq!(report["imported"], 1, "the browsed photo joins the library (offline: {offline}): {report}");
            let photo = s.catalog.photo(id).unwrap();
            assert!(!photo.local);
            let catalog_step = photo.history.iter().any(|h| h.label == "Dehaze");
            if changed {
                assert_eq!(report["preservedExistingEdits"], 1, "the edit came before the import (offline: {offline}): {report}");
                assert_eq!(photo.develop.effects.dehaze, 25.0, "the library's edit is kept (offline: {offline})");
                assert_eq!(photo.develop.effects.clarity, 15.0, "the kept settings are kept whole (offline: {offline})");
                assert!(!catalog_step, "the library's history is kept too (offline: {offline}): {:?}", photo.history);
            } else {
                assert_eq!(report["preservedExistingEdits"], 0, "browsing read the file, nobody edited it (offline: {offline}): {report}");
                assert_eq!(photo.develop.effects.dehaze, -50.0, "the catalog's settings replace the file's (offline: {offline})");
                assert_eq!(photo.develop.effects.clarity, 0.0, "a setting the catalog leaves out is not the file's (offline: {offline})");
                assert!(catalog_step, "the catalog's history is imported (offline: {offline}): {:?}", photo.history);
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// 2026-09-29T12:00:00Z and 2020-05-01T08:00:00Z, as Lightroom's `touchTime` (seconds since 2001-01-01T00:00:00Z)
    /// and as Unix seconds. Smart albums are judged a day after `RECENT` ([`smart_album_photos`]).
    const RECENT: (f64, i64) = (812_376_000.0, 1_790_683_200);
    const OLD: (f64, i64) = (610_012_800.0, 1_588_320_000);
    /// An imported photo's edit date, as Unix seconds.
    fn edit_instant(s: &crate::Session, id: PhotoId) -> Option<i64> {
        s.catalog.photo(id).unwrap().edited.as_deref().and_then(lcc_catalog::dates::instant)
    }
    /// A photo Lightroom holds no develop settings for.
    fn plain_photo(source_id: i64, image: Value) -> CatalogPhoto {
        let mut row = row(json!({"id_local":source_id,"fileFormat":"JPEG","fileWidth":20,"fileHeight":10}));
        if let Value::Object(extra) = image {
            row.extend(extra);
        }
        CatalogPhoto {
            source_id,
            uuid: format!("plain-{source_id}"),
            path: format!("/missing/plain-{source_id}.jpg"),
            image: row,
            settings: String::new(),
            xmp: String::new(),
            keywords: Vec::new(),
            history: Vec::new(),
            snapshots: Vec::new(),
            caption: String::new(),
            rights: CatalogRights::default(),
            original: Original::Local,
            as_shot_white: None,
            capture_one: None,
        }
    }
    /// A catalog's videos follow the one list of video extensions ([`crate::import::VIDEO_EXTENSIONS`]): each of its
    /// entries, in either letter case, is a video the catalog import keeps; formats nothing opens (AVI, WMV) and a
    /// `.ts` (TypeScript's) are neither a video nor a file type the app reads, so the import refuses them, and a
    /// photo the catalog does not call a VIDEO is no video whatever its extension.
    #[test]
    fn catalog_videos_follow_the_import_extension_list() {
        let kept = |name: &str, format: &str| {
            let mut p = plain_photo(1, json!({"fileFormat": format}));
            p.path = format!("/missing/{name}");
            let video = is_catalog_video(&p);
            let mut data = sample();
            data.photos = vec![p];
            refuse_non_media(&mut data);
            (video, data.photos.len() == 1)
        };
        for ext in crate::import::VIDEO_EXTENSIONS {
            for name in [format!("clip.{ext}"), format!("CLIP.{}", ext.to_uppercase())] {
                assert_eq!(kept(&name, "VIDEO"), (true, true), "{name}");
            }
        }
        for name in ["clip.avi", "clip.wmv", "clip.ts"] {
            assert_eq!(kept(name, "VIDEO"), (false, false), "{name}");
        }
        assert_eq!(kept("clip.mov", "JPEG"), (false, true), "not called a VIDEO: an image record by its format");
    }
    /// `sample()` (a virtual copy, then its master) with a Copy Name on the master, Lightroom's edit times, a photo
    /// with no develop settings (image 3), and smart collections that test both.
    fn copy_name_and_edit_date_sample() -> CatalogImport {
        let mut data = sample();
        data.photos[0].image.insert("touchTime".into(), json!(OLD.0));
        data.photos[1].image.insert("copyName".into(), json!("Web title"));
        data.photos[1].image.insert("touchTime".into(), json!(RECENT.0));
        data.photos.push(plain_photo(3, json!({"touchTime": RECENT.0})));
        data.collections.push(row(json!({"id_local":11,"name":"Has Copy Name","creationId":"com.adobe.ag.library.smart_collection"})));
        data.collections.push(row(json!({"id_local":12,"name":"Recently modified","creationId":"com.adobe.ag.library.smart_collection"})));
        data.collection_content = vec![
            row(json!({"collection":11,"owningModule":"ag.library.smart_collection",
                "content":"s = { { criteria = \"copyname\", operation = \"notEmpty\" } }"})),
            row(json!({"collection":12,"owningModule":"ag.library.smart_collection",
                "content":"s = { { criteria = \"touchTime\", operation = \"inLast\", value = 2, value_units = \"days\" } }"})),
        ];
        data
    }
    /// A smart album's photos, judged a day after `RECENT`.
    fn smart_album_photos(s: &crate::Session, name: &str) -> Vec<PhotoId> {
        let album = s.catalog.albums().find(|a| a.name == name).unwrap();
        assert!(album.is_smart(), "{name} is a smart album");
        lcc_catalog::rules::set_now(lcc_catalog::dates::local(RECENT.1 + 86_400));
        let photos = s.catalog.album_photos(album.id);
        lcc_catalog::rules::set_now(None);
        photos
    }

    #[test]
    fn copy_names_come_across_for_every_photo() {
        let mut s = crate::Session::new();
        let r = apply(&mut s, copy_name_and_edit_date_sample(), false).unwrap();
        let master = PhotoId(r["mapping"]["1"].as_u64().unwrap());
        let copy = PhotoId(r["mapping"]["2"].as_u64().unwrap());
        let plain = PhotoId(r["mapping"]["3"].as_u64().unwrap());
        let m = s.catalog.photo(master).unwrap();
        assert_eq!((m.copy_of, m.copy_name.as_deref()), (None, Some("Web title")), "a photo that isn't a virtual copy keeps its Copy Name");
        let c = s.catalog.photo(copy).unwrap();
        assert_eq!((c.copy_of, c.copy_name.as_deref()), (Some(master), Some("Mono")), "a virtual copy keeps its Copy Name");
        assert_eq!(s.catalog.photo(plain).unwrap().copy_name, None, "a photo with no Copy Name gets none");
        let named = smart_album_photos(&s, "Has Copy Name");
        assert!(named.contains(&master) && named.contains(&copy) && !named.contains(&plain), "{named:?}");
        assert_eq!(s.execute("photo.inspect", &json!({"id": master.0})).unwrap()["copy_name"], "Web title");
    }

    #[test]
    fn each_photo_is_dated_at_its_last_edit_in_lightroom() {
        let mut s = crate::Session::new();
        let r = apply(&mut s, copy_name_and_edit_date_sample(), false).unwrap();
        let id = |n: &str| PhotoId(r["mapping"][n].as_u64().unwrap());
        let (master, copy, plain) = (id("1"), id("2"), id("3"));
        assert_eq!(edit_instant(&s, master), Some(RECENT.1), "a photo with develop settings: Lightroom's edit time, not the import's");
        assert_eq!(edit_instant(&s, copy), Some(OLD.1));
        assert_eq!(edit_instant(&s, plain), Some(RECENT.1), "a photo with no develop settings is dated too");
        assert!(!s.catalog.photo(plain).unwrap().is_edited(), "a date doesn't make a photo edited");
        let recent = smart_album_photos(&s, "Recently modified");
        assert!(recent.contains(&master) && recent.contains(&plain) && !recent.contains(&copy), "{recent:?}");
        // an edit in the app dates the photo again (the test clock)
        let mut settings = (*s.catalog.photo(plain).unwrap().develop).clone();
        settings.light.exposure = 0.5;
        s.set_develop(plain, settings, "Personal edit").unwrap();
        assert_eq!(s.catalog.photo(plain).unwrap().edited.as_deref(), Some("2026-09-30T12:00:00"));
    }

    #[test]
    fn a_missing_or_broken_lightroom_edit_time_never_fails_the_import() {
        let mut s = crate::Session::new();
        let mut data = sample();
        // the master has develop settings and no `touchTime`; the plain photos have none and a broken one
        let broken = [json!(0), json!(-5.0), json!("yesterday"), json!(1e15), json!(1e300), Value::Null];
        for (n, t) in broken.iter().enumerate() {
            // (a time of 0 is only "never touched" with a `touchCount` of 0: here the count is above 0, or missing)
            let count = if n == 0 { json!(2) } else { json!(1) };
            data.photos.push(plain_photo(3 + n as i64, json!({"touchTime": t, "touchCount": count})));
        }
        data.photos.push(plain_photo(20, json!({})));
        data.photos.push(plain_photo(21, json!({"touchTime": 0.0})));
        data.photos[0].image.insert("touchTime".into(), json!(OLD.0));
        data.photos[1].image.remove("touchTime");
        let r = apply(&mut s, data, false).unwrap();
        let id = |n: i64| PhotoId(r["mapping"][n.to_string()].as_u64().unwrap());
        assert_eq!(s.catalog.photo(id(1)).unwrap().edited.as_deref(), Some("2026-09-30T12:00:00"), "with settings: dated at the import");
        for n in (3..3 + broken.len() as i64).chain([20, 21]) {
            assert_eq!(s.catalog.photo(id(n)).unwrap().edited, None, "image {n} without settings: no edit date");
        }
        assert_eq!(edit_instant(&s, id(2)), Some(OLD.1));
        let warnings: Vec<&str> = r["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|w| w.contains("edit time")).collect();
        assert_eq!(warnings.len(), 1, "one warning: {warnings:?}");
        let named = warnings[0].strip_prefix("images ").and_then(|w| w.split(':').next()).unwrap_or_default();
        assert_eq!(named, "1, 3, 4, 5, 6, 7, 8, 20, 21", "the warning names each image whose time can't be read: {}", warnings[0]);
    }

    /// A photo Lightroom never touched has `touchTime` 0 and `touchCount` 0 (Lightroom 6 to Lightroom Classic 16).
    /// It is no broken time: no warning, and no edit date even with develop settings, so it is not one the user edited.
    #[test]
    fn a_photo_lightroom_never_touched_has_no_edit_date_and_no_warning() {
        let mut s = crate::Session::new();
        let mut data = sample();
        data.photos.retain(|p| number(&p.image, "masterImage") == 0);
        data.photos[0].image.insert("touchTime".into(), json!(0.0));
        data.photos[0].image.insert("touchCount".into(), json!(0.0));
        data.photos.push(plain_photo(3, json!({"touchTime": 0.0, "touchCount": 0.0})));
        data.photos.push(plain_photo(4, json!({"touchTime": OLD.0, "touchCount": 1.0})));
        let r = apply(&mut s, data, false).unwrap();
        let id = |n: i64| PhotoId(r["mapping"][n.to_string()].as_u64().unwrap());
        assert!(*s.catalog.photo(id(1)).unwrap().develop != lcc_develop::DevelopSettings::default(), "its develop settings still come across");
        assert_eq!(s.catalog.photo(id(1)).unwrap().edited, None, "with settings: no edit date");
        assert_eq!(s.catalog.photo(id(3)).unwrap().edited, None, "without settings: no edit date");
        assert_eq!(edit_instant(&s, id(4)), Some(OLD.1));
        let warnings: Vec<&str> = r["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|w| w.contains("edit time")).collect();
        assert!(warnings.is_empty(), "{warnings:?}");
        // a second import, now reading it as never touched, keeps the date it had
        let mut first = sample();
        first.photos.retain(|p| number(&p.image, "masterImage") == 0);
        first.photos[0].image.insert("touchTime".into(), json!(OLD.0));
        let mut t = crate::Session::new();
        let r = apply(&mut t, first, false).unwrap();
        let dated = PhotoId(r["mapping"]["1"].as_u64().unwrap());
        let mut again = sample();
        again.photos.retain(|p| number(&p.image, "masterImage") == 0);
        again.photos[0].image.insert("touchTime".into(), json!(0.0));
        again.photos[0].image.insert("touchCount".into(), json!(0.0));
        apply(&mut t, again, true).unwrap();
        assert_eq!(edit_instant(&t, dated), Some(OLD.1), "an existing date stays");
    }

    #[test]
    fn a_photo_whose_settings_cant_be_read_is_still_dated_from_lightroom() {
        let mut s = crate::Session::new();
        let mut data = copy_name_and_edit_date_sample();
        data.photos[2].settings = format!("{}0{}", "{".repeat(1000), "}".repeat(1000));
        let r = apply(&mut s, data, false).unwrap();
        let plain = PhotoId(r["mapping"]["3"].as_u64().unwrap());
        assert!(r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().is_some_and(|w| w.starts_with("image 3 settings"))), "{r}");
        assert_eq!(edit_instant(&s, plain), Some(RECENT.1));
    }

    #[test]
    fn reimporting_brings_a_changed_copy_name_and_edit_time_across() {
        let mut s = crate::Session::new();
        let mut data = copy_name_and_edit_date_sample();
        data.photos[1].image.insert("copyName".into(), json!("Old title"));
        data.photos[1].image.insert("touchTime".into(), json!(OLD.0));
        let r = apply(&mut s, data, false).unwrap();
        let master = PhotoId(r["mapping"]["1"].as_u64().unwrap());
        let album = s.catalog.albums().find(|a| a.name == "Keepers").unwrap().id;
        assert!(s.catalog.album_photos(album).contains(&master));
        let before = (**s.catalog.photo(master).unwrap()).clone();
        let r = apply(&mut s, copy_name_and_edit_date_sample(), true).unwrap();
        assert_eq!(r["mapping"]["1"], master.0, "the same record");
        assert_eq!(s.catalog.photo(master).unwrap().copy_name.as_deref(), Some("Web title"));
        assert_eq!(edit_instant(&s, master), Some(RECENT.1));
        assert!(s.catalog.album_photos(album).contains(&master), "the photo stays in its album");
        s.undo_step().unwrap();
        assert_eq!(s.catalog.photo(master).unwrap().as_ref(), &before, "one undo step puts the earlier name and date back");
        assert!(s.catalog.album_photos(album).contains(&master));
    }

    #[test]
    fn a_photo_imported_without_settings_takes_lightrooms_later_ones() {
        let mut s = crate::Session::new();
        let data = copy_name_and_edit_date_sample();
        let r = apply(&mut s, data.clone(), false).unwrap();
        let plain = PhotoId(r["mapping"]["3"].as_u64().unwrap());
        assert!(s.catalog.photo(plain).unwrap().edited.is_some(), "dated, though unedited");
        // edited in Lightroom since, imported again without updating existing photos
        let mut later = data;
        later.photos[2].settings = "s = { Exposure2012 = 1.5 }".into();
        let r = apply(&mut s, later, false).unwrap();
        assert_eq!(s.catalog.photo(plain).unwrap().develop.light.exposure, 1.5, "Lightroom's settings apply");
        // (this test's imports keep no index, so the virtual copy comes in again as a new photo)
        // the master keeps its settings too, but they are the catalog's own (the library never edited them), so
        // nothing of the library's was kept over the catalog's (issue #1591, entry 1)
        assert_eq!(r["preservedExistingEdits"], 0, "{r}");
    }

    /// Two photos (`id_local` 0 and 2) in a one-row-per-table catalog, plus `extra` tables.
    fn two_photo_tables(extra: Vec<(&'static str, &'static str, Vec<Vec<SqlValue>>)>) -> Vec<(&'static str, &'static str, Vec<Vec<SqlValue>>)> {
        use SqlValue::{Integer as I, Text as T};
        let mut tables = one_row(photo_tables(("/catalog/", "")));
        tables[2].2.push(vec![I(2), I(1), T("two.ARW".into())]);
        tables[3].2 = vec![
            vec![I(0), T("zero".into()), I(1), T("ARW".into()), I(20), I(10), I(1), I(0)],
            vec![I(2), T("two".into()), I(2), T("ARW".into()), I(20), I(10), I(2), I(0)],
        ];
        tables.extend(extra);
        tables
    }

    /// Gives cell `cell` of table `table`'s leaf page (as [`native_catalog_rows`] lays them out) a reserved serial
    /// type, so that one record can't be read.
    fn damage_record(bytes: &mut [u8], table: usize, cell: usize) {
        let page = (table + 1) * 2048;
        let at = page + 8 + cell * 2;
        let mut pos = page + usize::from(u16::from_be_bytes([bytes[at], bytes[at + 1]]));
        for _ in 0..3 {
            // payload length, rowid, header length
            while bytes[pos] & 0x80 != 0 {
                pos += 1;
            }
            pos += 1;
        }
        bytes[pos] = 10;
    }

    /// A damaged record in a required table (`Adobe_images`) leaves out that photo, not the import, and always says
    /// so: the note is collected after the last table read, and names the table as required.
    #[test]
    fn a_bad_record_in_a_required_table_is_warned() {
        let dir = std::env::temp_dir().join(format!("lrcat-required-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bad.lrcat");
        let tables = two_photo_tables(Vec::new());
        assert_eq!(tables[3].0, "Adobe_images");
        let mut bytes = native_catalog_rows(&tables, None);
        damage_record(&mut bytes, 3, 1);
        std::fs::write(&path, bytes).unwrap();
        let catalog = read(&path).unwrap();
        let ids: Vec<_> = catalog.photos.iter().map(|p| p.source_id).collect();
        assert_eq!(ids, [0], "the readable photo imports");
        let w = &catalog.warnings;
        assert!(w.iter().any(|n| n.contains("Adobe_images") && n.contains("1 record") && n.contains("left out")), "{w:?}");
        assert!(w.iter().any(|n| n.contains("Adobe_images") && n.contains("required") && n.contains("may be missing")), "{w:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A keyword tree that loops or runs deeper than the app keeps is cut there with a warning instead of failing the
    /// whole import, and levels are kept as the app keeps a typed keyword (issue #1591, entry 7).
    #[test]
    fn a_looping_or_deep_keyword_tree_is_cut_with_a_warning() {
        let mut rows: HashMap<i64, Row> = HashMap::new();
        rows.insert(1, row(json!({"name": "A", "parent": 2})));
        rows.insert(2, row(json!({"name": "B", "parent": 1})));
        rows.insert(3, row(json!({"name": " Paris ", "parent": 0})));
        let deep = 150i64;
        for i in 0..deep {
            rows.insert(10 + i, row(json!({"name": format!("L{i}"), "parent": if i == 0 { 0 } else { 9 + i }})));
        }
        let mut warnings = Vec::new();
        assert_eq!(keyword_path(1, &rows, &mut warnings).as_deref(), Some("B|A"));
        assert!(warnings.iter().any(|w| w.contains("loop")), "{warnings:?}");
        assert_eq!(keyword_path(3, &rows, &mut warnings).as_deref(), Some("Paris"));
        let long = keyword_path(9 + deep, &rows, &mut warnings).unwrap();
        assert_eq!(lcc_catalog::keywords::levels(&long).count(), lcc_catalog::keywords::MAX_TREE_LEVELS);
        assert!(long.ends_with(&format!("L{}", deep - 1)), "the nearest levels are kept");
        assert!(warnings.iter().any(|w| w.contains("levels deep")), "{warnings:?}");
        // a parent that isn't there ends the path; a name of spaces is no level
        rows.insert(4, row(json!({"name": "  ", "parent": 9999})));
        assert_eq!(keyword_path(4, &rows, &mut warnings), None);
    }

    /// Keyword assignments are streamed, never kept as rows: each photo still gets every keyword assigned to it, with
    /// its hierarchy, and none of another photo's.
    #[test]
    fn streamed_keyword_assignments_reach_their_photos() {
        use SqlValue::{Integer as I, Null as N, Text as T};
        let dir = std::env::temp_dir().join(format!("lrcat-streamed-keywords-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("keywords.lrcat");
        let tables = two_photo_tables(vec![
            (
                "AgLibraryKeyword",
                "id_local INTEGER PRIMARY KEY, name, parent",
                vec![vec![N, T("Travel".into()), N], vec![N, T("Goa".into()), I(1)], vec![N, T("Beach".into()), N], vec![N, T("Night".into()), N]],
            ),
            (
                "AgLibraryKeywordImage",
                "id_local INTEGER PRIMARY KEY, image, tag",
                vec![vec![N, I(0), I(2)], vec![N, I(2), I(3)], vec![N, I(0), I(4)], vec![N, I(2), I(2)]],
            ),
        ]);
        std::fs::write(&path, native_catalog_rows(&tables, None)).unwrap();
        let catalog = read(&path).unwrap();
        let keywords = |id: i64| {
            let mut k = catalog.photos.iter().find(|p| p.source_id == id).unwrap().keywords.clone();
            k.sort();
            k
        };
        assert_eq!(keywords(0), ["Night", "Travel|Goa"]);
        assert_eq!(keywords(2), ["Beach", "Travel|Goa"]);
        assert!(catalog.warnings.is_empty(), "{:?}", catalog.warnings);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A side-table row whose `image` is missing, NULL, text or not a whole number names no photo. It used to read as
    /// photo 0 (or 2.5 as photo 2), so a catalog with a photo whose `id_local` is 0 gave that photo other rows' keywords,
    /// develop settings, XMP, history, snapshots and album membership. Such rows are left out with a warning per table;
    /// the rows that name photo 0 still go to it. Every table is checked before the test fails, so each one shows.
    #[test]
    fn side_table_rows_without_a_photo_id_go_to_no_photo() {
        use SqlValue::{Integer as I, Null as N, Real as R, Text as T};
        let dir = std::env::temp_dir().join(format!("lrcat-side-image-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("side.lrcat");
        let mut tables = one_row(photo_tables(("/catalog/", "")));
        tables[2].2.push(vec![I(2), I(1), T("two.ARW".into())]);
        tables[3].2 = vec![
            vec![I(0), T("zero".into()), I(1), T("ARW".into()), I(20), I(10), I(1), I(0)],
            vec![I(2), T("two".into()), I(2), T("ARW".into()), I(20), I(10), I(2), I(0)],
        ];
        let xmp = |title: &str| {
            T(format!(
                "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
                 <rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title><rdf:Alt>\
                 <rdf:li xml:lang=\"x-default\">{title}</rdf:li></rdf:Alt></dc:title></rdf:Description></rdf:RDF></x:xmpmeta>"
            ))
        };
        // each table: photo 0's own row first, then rows that name no photo (a later row for the same key used to win)
        tables.extend([
            (
                "Adobe_imageDevelopSettings",
                "id_local INTEGER PRIMARY KEY, image, text",
                vec![vec![N, I(0), T("s = { Exposure2012 = 0.5 }".into())], vec![N, N, T("s = { Exposure2012 = 1.75 }".into())]],
            ),
            (
                "Adobe_AdditionalMetadata",
                "id_local INTEGER PRIMARY KEY, image, xmp",
                vec![vec![N, I(0), xmp("Own title")], vec![N, T("x".into()), xmp("Stray title")]],
            ),
            (
                "AgLibraryKeyword",
                "id_local INTEGER PRIMARY KEY, name",
                ["Own", "Two", "StrayNull", "StrayText", "StrayReal"].iter().map(|k| vec![N, T((*k).into())]).collect(),
            ),
            (
                "AgLibraryKeywordImage",
                "id_local INTEGER PRIMARY KEY, image, tag",
                vec![vec![N, I(0), I(1)], vec![N, I(2), I(2)], vec![N, N, I(3)], vec![N, T("abc".into()), I(4)], vec![N, R(2.5), I(5)]],
            ),
            (
                "Adobe_libraryImageDevelopHistoryStep",
                "id_local INTEGER PRIMARY KEY, image, name",
                vec![vec![N, I(0), T("Own step".into())], vec![N, N, T("Stray step".into())]],
            ),
            (
                "Adobe_libraryImageDevelopSnapshot",
                "id_local INTEGER PRIMARY KEY, image, name",
                vec![vec![N, I(0), T("Own snapshot".into())], vec![N, N, T("Stray snapshot".into())]],
            ),
            ("AgLibraryCollection", "id_local INTEGER PRIMARY KEY, name", vec![vec![N, T("Own album".into())], vec![N, T("Stray album".into())]]),
            ("AgLibraryCollectionImage", "id_local INTEGER PRIMARY KEY, collection, image", vec![vec![N, I(1), I(0)], vec![N, I(2), N]]),
        ]);
        std::fs::write(&path, native_catalog_rows(&tables, None)).unwrap();
        let catalog = read(&path).unwrap();
        let photo = |id: i64| catalog.photos.iter().find(|p| p.source_id == id).unwrap();
        let names = |rows: &[Row]| rows.iter().map(|r| text(r, "name").to_string()).collect::<Vec<_>>();
        let mut wrong = Vec::new();
        let mut check = |what: &str, ok: bool, got: String| {
            if !ok {
                wrong.push(format!("{what}: {got}"));
            }
        };
        check("photo 0 keywords", photo(0).keywords == ["Own"], format!("{:?}", photo(0).keywords));
        check("photo 0 develop", photo(0).settings == "s = { Exposure2012 = 0.5 }", photo(0).settings.clone());
        check("photo 0 XMP", photo(0).xmp.contains("Own title") && !photo(0).xmp.contains("Stray"), photo(0).xmp.clone());
        check("photo 0 history", names(&photo(0).history) == ["Own step"], format!("{:?}", names(&photo(0).history)));
        check("photo 0 snapshots", names(&photo(0).snapshots) == ["Own snapshot"], format!("{:?}", names(&photo(0).snapshots)));
        check("photo 2 keywords", photo(2).keywords == ["Two"], format!("{:?}", photo(2).keywords));
        let expected = [
            "Adobe_imageDevelopSettings: 1 record skipped; its image is not a photo id",
            "Adobe_AdditionalMetadata: 1 record skipped; its image is not a photo id",
            "AgLibraryKeywordImage: 3 records skipped; their image is not a photo id",
            "Adobe_libraryImageDevelopHistoryStep: 1 record skipped; its image is not a photo id",
            "Adobe_libraryImageDevelopSnapshot: 1 record skipped; its image is not a photo id",
            "AgLibraryCollectionImage: 1 record added to no album; its image is not a photo id",
        ];
        check("warnings", catalog.warnings == expected, format!("{:?}", catalog.warnings));
        let mut s = crate::Session::new();
        let report = s.execute("library.importLightroom", &json!({"path": path})).unwrap();
        let zero = PhotoId(report["mapping"]["0"].as_u64().unwrap());
        check("Own album", album_named(&s, "Own album").photos == [zero], format!("{:?}", album_named(&s, "Own album").photos));
        check("Stray album", album_named(&s, "Stray album").photos.is_empty(), format!("{:?}", album_named(&s, "Stray album").photos));
        let keywords = &s.catalog.photo(zero).unwrap().meta.keywords;
        check("imported photo 0 keywords", *keywords == ["Own"], format!("{keywords:?}"));
        std::fs::remove_dir_all(dir).unwrap();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// A photo's `id_local` is read through f64 ([`number`]), so past 2^53 it is rounded. Its side-table rows are rounded
    /// the same way and still find it, with no warning, as before this check existed.
    #[test]
    fn side_table_rows_find_a_photo_whose_id_is_past_f64_precision() {
        use SqlValue::{Integer as I, Null as N, Text as T};
        let dir = std::env::temp_dir().join(format!("lrcat-large-image-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("large.lrcat");
        for id in [9_007_199_254_740_993_i64, 1_152_921_504_606_846_977, i64::MAX] {
            let mut tables = one_row(photo_tables(("/catalog/", "")));
            tables[3].2 = vec![vec![I(id), T("big".into()), I(1), T("ARW".into()), I(20), I(10), I(1), I(0)]];
            tables.extend([
                (
                    "Adobe_imageDevelopSettings",
                    "id_local INTEGER PRIMARY KEY, image, text",
                    vec![vec![N, I(id), T("s = { Exposure2012 = 0.5 }".into())]],
                ),
                ("AgLibraryKeyword", "id_local INTEGER PRIMARY KEY, name", vec![vec![N, T("Own".into())]]),
                ("AgLibraryKeywordImage", "id_local INTEGER PRIMARY KEY, image, tag", vec![vec![N, I(id), I(1)]]),
                ("Adobe_libraryImageDevelopSnapshot", "id_local INTEGER PRIMARY KEY, image, name", vec![vec![N, I(id), T("Own snapshot".into())]]),
                ("AgLibraryCollection", "id_local INTEGER PRIMARY KEY, name", vec![vec![N, T("Own album".into())]]),
                ("AgLibraryCollectionImage", "id_local INTEGER PRIMARY KEY, collection, image", vec![vec![N, I(1), I(id)]]),
            ]);
            std::fs::write(&path, native_catalog_rows(&tables, None)).unwrap();
            let catalog = read(&path).unwrap();
            let photo = &catalog.photos[0];
            assert_eq!(
                (photo.keywords.as_slice(), photo.settings.as_str(), photo.snapshots.len()),
                (&["Own".to_string()][..], "s = { Exposure2012 = 0.5 }", 1),
                "{id}"
            );
            assert!(catalog.warnings.is_empty(), "{id}: {:?}", catalog.warnings);
            let mut s = crate::Session::new();
            s.execute("library.importLightroom", &json!({"path": path})).unwrap();
            assert_eq!(album_named(&s, "Own album").photos.len(), 1, "{id}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An XMP packet that can't be decoded is reported under its photo's id; a row that names no photo is left out with the
    /// table's warning, not reported as photo 0's.
    #[test]
    fn an_undecodable_xmp_packet_is_reported_under_its_own_image() {
        use SqlValue::{Blob as B, Integer as I, Null as N};
        let mut tables = one_row(photo_tables(("/catalog/", "")));
        tables.push((
            "Adobe_AdditionalMetadata",
            "id_local INTEGER PRIMARY KEY, image, xmp",
            vec![vec![N, I(1), B(b"bad".to_vec())], vec![N, N, B(b"bad".to_vec())]],
        ));
        let catalog = read_tables(&tables, "xmp-label");
        assert_eq!(catalog.warnings, ["image 1: truncated XMP header", "Adobe_AdditionalMetadata: 1 record skipped; its image is not a photo id"]);
    }

    #[test]
    fn a_side_table_row_names_a_photo_only_by_a_whole_number() {
        let image = |v: Value| image_of(&row(json!({"image": v})));
        assert_eq!(image(json!(2)), Some(2));
        assert_eq!(image(json!(0)), Some(0));
        assert_eq!(image(json!(2.0)), Some(2));
        assert_eq!(image(json!(-3)), Some(-3));
        // as `number` reads a photo's `id_local`: rounded through f64, saturating at i64::MAX
        assert_eq!(image(json!(9_007_199_254_740_993_i64)), Some(9_007_199_254_740_992));
        assert_eq!(image(json!(i64::MAX)), Some(i64::MAX));
        for bad in [json!(null), json!(2.5), json!("2"), json!(1e19), json!(-1e19), json!(u64::MAX)] {
            assert_eq!(image(bad.clone()), None, "{bad}");
        }
        assert_eq!(image_of(&row(json!({"tag": 1}))), None);
    }
}

#[cfg(test)]
mod xmp_table_tests {
    use super::*;

    /// Issue #1311: a packet's camera-profile tables are left out however the text is split, quotes of either kind,
    /// and everything else is kept; a compressed packet reads the same; one still too large without them is refused.
    #[test]
    fn camera_profile_tables_are_left_out_of_a_packet() {
        let table = "x".repeat(300_000);
        let packet = format!(
            r#"<rdf:Description crs:CameraProfile="Adobe Standard" crs:Table_ABC123="{table}" dc:creator="Jo" crs:Table_9='{table}' photoshop:Credit="crs:Tab"/>"#
        );
        let want = r#"<rdf:Description crs:CameraProfile="Adobe Standard"  dc:creator="Jo"  photoshop:Credit="crs:Tab"/>"#;
        for split in [1usize, 7, 4096, packet.len()] {
            let mut s = TableStripper::default();
            for piece in packet.as_bytes().chunks(split) {
                s.feed(piece);
            }
            assert_eq!(String::from_utf8(s.finish()).unwrap(), want, "split {split}");
        }
        assert_eq!(strip_packet(packet.as_bytes(), false, 1 << 20).unwrap(), want);
        // compressed as Lightroom stores it: a 4-byte length, then zlib
        let mut blob = (packet.len() as u32).to_be_bytes().to_vec();
        blob.extend(miniz_oxide::deflate::compress_to_vec_zlib(packet.as_bytes(), 6));
        assert_eq!(strip_packet(&blob, true, 1 << 20).unwrap(), want);
        // still past the bound without its tables
        assert!(strip_packet(format!("{table}{table}").as_bytes(), false, 1000).is_err());
        // damaged compressed data: an error, never a panic
        assert!(strip_packet(&[0, 0, 0, 9, 1, 2, 3, 4, 5], true, 1000).is_err());
        assert!(strip_packet(blob.get(..blob.len() / 2).unwrap(), true, 1 << 20).is_err());
    }
}

#[cfg(test)]
mod tests_hostile_reads {
    use super::*;

    #[test]
    fn the_import_index_is_none_when_missing_refused_past_1_gib_and_a_fifo_is_not_opened() {
        let dir = lcc_testkit::TempDir::new("lc-lrindex");
        let file = dir.join("lightroom-index.json");
        assert!(load_index(Some(&file)).unwrap().photos.is_empty(), "missing: an empty index");
        assert!(load_index(None).unwrap().photos.is_empty());
        // (a sparse file: it reports a length past the limit without holding the bytes; elsewhere than Unix it would)
        #[cfg(unix)]
        {
            let f = std::fs::File::create(&file).unwrap();
            f.set_len(MAX_INDEX_BYTES + 1).unwrap();
            drop(f);
            let err = load_index(Some(&file)).err().unwrap();
            assert!(err.to_string().contains("exceeds 1 GiB"), "{err}");
            std::fs::remove_file(&file).unwrap();
        }
        std::fs::write(&file, "{\"photos\":{\"a\":1},\"collections\":{}}").unwrap();
        assert_eq!(load_index(Some(&file)).unwrap().photos.get("a"), Some(&1));
        std::fs::remove_file(&file).unwrap();
        if !lcc_testkit::make_fifo(&file) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        assert!(lcc_testkit::within(10, move || load_index(Some(&file)).is_err()).expect("a FIFO must not be opened"));
    }

    #[test]
    fn a_fifo_named_for_the_catalog_is_not_opened() {
        let dir = lcc_testkit::TempDir::new("lc-lrcat-fifo");
        let fifo = dir.join("pipe.lrcat");
        if !lcc_testkit::make_fifo(&fifo) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let got = lcc_testkit::within(10, move || open_catalog(&fifo, &AtomicBool::new(false)).is_err()).expect("a FIFO must not be opened");
        assert!(got);
    }
}
