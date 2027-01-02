//! What a library's folder holds, name by name: the one table every list of "which files belong to a library" reads.
//!
//! Each entry says what a name *is* ([`Class`]) and what a copy of the library does with it ([`Fate`]: kept, or left out
//! for a stated reason). [`library_entry`] is the one place that says which a name is; the scheduled backup, the copy
//! kept before an upgrade, the v3 migration copy, the backup mark, the places that clear a cache and the places that look
//! for backups all read the table instead of keeping a list of their own. The engine's tests check it against the names the
//! engine declares and those their own runs of the app write; a file written by a path they do not drive is not caught,
//! so a new file goes into the table in the change that adds it. This module has no file-system code and is built for every target, so the web build can read the
//! same names.
//!
//! The entry file (`<library name>.<catalog extension>`) and [`SETTINGS_FILE`] are the two names the table does not list:
//! the first is named after the library, the second is added to every copy by its caller.

use crate::journal::{LOG, SNAPSHOT};

/// The v4 store.
pub const DB_FILE: &str = "catalog.redb";
/// The catalog's settings: backup schedule and folder, the library id, the last backup, the window layout.
pub const SETTINGS_FILE: &str = "catalog-settings.json";
/// The default folder of backups, inside the library, and the folder the first versions of the app used (a capital B).
pub const BACKUPS_DIR: &str = "backups";
const LEGACY_BACKUPS_DIR: &str = "Backups";
/// The folder of what importing another program's catalog leaves in a library, and its one file that a copy keeps.
pub const INTEROP_DIR: &str = "Interop";
pub const LIGHTROOM_INDEX: &str = "Interop/lightroom-index.json";
/// The generative fills.
pub const GENFILL_DIR: &str = "genfill";

/// Device sync's replica of the library.
pub const DEVICE_SYNC_DIR: &str = "sync";
/// What the Immich connection keeps in a library, and its folders of state: each sync's bases, the album remembered for a
/// collection, and which asset a photo is.
pub const IMMICH_DIR: &str = "Immich";
pub const IMMICH_SYNC_SUBDIR: &str = "sync";
pub const IMMICH_PUBLISH_SUBDIR: &str = "publish";
pub const IMMICH_LINK_SUBDIR: &str = "link";
/// The publish services and where each photo went (`lcc_publish`).
pub const PUBLISH_FILE: &str = "publish.json";
/// The plan of an import that is not finished.
pub const IMPORT_FINISHING_FILE: &str = "import-finishing.json";

/// How a path of the library is tied to the catalog beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tie {
    /// The file or folder, whole.
    Whole,
    /// Each file of the folder that matches the pattern.
    Each(&'static str),
}

/// What holds the catalog's own ids, or says what the catalog held, so that a restore whose backup lacks it sets it aside
/// instead of leaving it beside another catalog: a sync would push the older values to the server, and a publish service
/// or a remembered album would act on whatever the restored catalog gives the same id to. The one list: the restore plans
/// from it and its journal accepts from it. (The paired caches and the generative fills, which go by photo id, are the
/// restore's own.)
pub const CATALOG_TIED: &[(&str, Tie)] = &[
    (DEVICE_SYNC_DIR, Tie::Whole),
    ("Immich/sync", Tie::Whole),
    ("Immich/publish", Tie::Each("*.album")),
    ("Immich/link", Tie::Each("*.json")),
    (PUBLISH_FILE, Tie::Whole),
    (IMPORT_FINISHING_FILE, Tie::Whole),
    // what the importer remembers of another program's catalog names albums by their ids here: left beside a catalog from
    // before that import, a second import would put photos into whatever albums have those ids now
    (LIGHTROOM_INDEX, Tie::Whole),
];

/// Whether `path` (relative, `/` between the parts) is one [`CATALOG_TIED`] names.
pub fn is_catalog_tied(path: &str) -> bool {
    CATALOG_TIED.iter().any(|(name, tie)| match tie {
        Tie::Whole => path == *name,
        Tie::Each(pattern) => {
            path.strip_prefix(name).and_then(|rest| rest.strip_prefix('/')).is_some_and(|file| !file.contains('/') && name_matches(pattern, file))
        }
    })
}

/// The names of the stores that are rebuilt by a scan or an indexing pass, one file per model, as patterns
/// ([`name_matches`]): the places that drop such an index read them from here.
pub const FACE_SCANNED: &str = "face-scanned.bin";
pub const FACE_EMBEDDINGS: &str = "face-embeddings-*.bin";
pub const FACE_PROTOTYPES: &str = "face-prototypes-*.json";
pub const ML_EMBEDDINGS: &str = "ml-embeddings-*.bin";

/// What a name in a library's folder is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// The catalog itself: the store, its op log and the stub snapshot.
    Catalog,
    /// The user's own work, which nothing can rebuild: settings, presets, people, concepts, publish services, looks.
    UserMade,
    /// Derived from the catalog and tied to the point it was made at: the scanned sets, the embeddings, the skip record,
    /// the folder stamps. Whether a copy keeps one is decided entry by entry ([`Fate`]).
    Paired,
    /// Large and rebuilt on demand: previews, smart previews, denoised products, subject masks, spot fills.
    Bulky,
    /// The photographs themselves, and what other programs hold: backed up as files, not with the catalog.
    Foreign,
    /// A lock, or a file being made and renamed into place when whole.
    Transient,
    /// Where the user left off, and the plan of work in progress: true of this moment only.
    SessionState,
    /// A folder of backups.
    BackupRoot,
    /// Something the app set aside because it was damaged, for a person to look at.
    Evidence,
    /// What a restore replaced, or what a rolled-back restore had put in place: kept so a restore can be undone, and not part
    /// of a copy of the library.
    SetAside,
    /// Written by the app, and nobody has decided what a copy does with it.
    Undecided,
    /// A key, a token or a credential: never copied.
    Secret,
}

impl Class {
    /// The class as a manifest names it.
    pub const fn key(self) -> &'static str {
        match self {
            Class::Catalog => "catalog",
            Class::UserMade => "userMade",
            Class::Paired => "paired",
            Class::Bulky => "bulky",
            Class::Foreign => "foreign",
            Class::Transient => "transient",
            Class::SessionState => "sessionState",
            Class::BackupRoot => "backupRoot",
            Class::Evidence => "evidence",
            Class::SetAside => "setAside",
            Class::Undecided => "undecided",
            Class::Secret => "secret",
        }
    }

    /// What the class is, in a few words (the generated page of what a backup holds).
    pub const fn label(self) -> &'static str {
        match self {
            Class::Catalog => "the catalog",
            Class::UserMade => "your own work",
            Class::Paired => "tied to the catalog",
            Class::Bulky => "large, built again on demand",
            Class::Foreign => "photos and other programs' files",
            Class::Transient => "a working file",
            Class::SessionState => "where you left off",
            Class::BackupRoot => "backups",
            Class::Evidence => "set aside for you to look at",
            Class::SetAside => "set aside by a restore",
            Class::Undecided => "not decided",
            Class::Secret => "a secret",
        }
    }
}

/// What a copy of the library does with a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// Part of every copy of the library's files.
    Kept,
    /// Left out of copies, for this reason.
    NotKept(&'static str),
}

/// One entry of [`LIBRARY_FILES`].
#[derive(Clone, Copy, Debug)]
pub struct LibraryFile {
    /// The name, or a pattern in which `*` stands for any text ([`name_matches`]): `face-embeddings-*.bin` is one file
    /// per model. A name with a `/` is one file of a folder that the copy does not take whole.
    pub name: &'static str,
    pub class: Class,
    pub fate: Fate,
    /// A folder, not a file (a copy of one takes the regular files directly inside it).
    pub folder: bool,
    /// `Some` when a change to this file makes a backup worth taking ([`marked_files`]), with what a missing file adds to
    /// the mark (`prefs.json` has always added `-`, the others nothing, so a library without them is marked as it was).
    pub mark: Option<&'static [u8]>,
    /// The mark takes the file's size and modification time, not its bytes ([`stamped_files`]): a cache that can run to
    /// megabytes and is appended to by a scan is not read at every quit to see whether it changed.
    pub stamp: bool,
    /// A folder taken whole, at any depth (`genfill/<photo>/<generation>…`, `edge/` inside), not one level of files.
    pub tree: bool,
    /// Kept by a backup, not by the copy kept before an upgrade: the upgrade does not touch it, and a copy of it for every
    /// format bump would be most of what the copy weighs.
    pub backups_only: bool,
    /// The user's switch that turns the entry off ([`BackupOptions`]); `None` is always on.
    pub switch: Option<Switch>,
    /// A file the app adds to at its end while it runs: a copy takes what was there when it was opened, so that what is
    /// added meanwhile does not fail the copy (the readers drop a half-written last record).
    pub appended: bool,
    /// `Some(extension)` for a folder of finished files each named from what it was made from, never from a photo id:
    /// a copy takes only the files with that extension (not one still being written), and a restore adds those the
    /// library lacks instead of replacing the folder.
    pub content_named: Option<&'static str>,
    /// A cache the app makes again from the photos, at a cost of hours: a backup takes it when it can, and neither a
    /// backup nor a restore fails over it (it is left out, and said to be).
    pub remade: bool,
}

/// What a user may switch off in a backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    /// The generative fills (`genfill/`): results that cost money or minutes to make, and can be large.
    Genfill,
}

/// The user's choices about what a backup holds (Library Settings). The default is everything the table keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupOptions {
    pub genfill: bool,
}

impl Default for BackupOptions {
    fn default() -> Self {
        BackupOptions { genfill: true }
    }
}

impl BackupOptions {
    fn allows(&self, f: &LibraryFile) -> bool {
        match f.switch {
            None => true,
            Some(Switch::Genfill) => self.genfill,
        }
    }
}

const fn kept(name: &'static str, class: Class, folder: bool) -> LibraryFile {
    LibraryFile {
        name,
        class,
        fate: Fate::Kept,
        folder,
        mark: None,
        stamp: false,
        tree: false,
        backups_only: false,
        switch: None,
        appended: false,
        content_named: None,
        remade: false,
    }
}

const fn left(name: &'static str, class: Class, folder: bool, why: &'static str) -> LibraryFile {
    LibraryFile { fate: Fate::NotKept(why), ..kept(name, class, folder) }
}

impl LibraryFile {
    const fn marked(self, absent: &'static [u8]) -> LibraryFile {
        LibraryFile { mark: Some(absent), ..self }
    }

    /// Marked by size and modification time.
    const fn stamped(self) -> LibraryFile {
        LibraryFile { mark: Some(b""), stamp: true, ..self }
    }

    /// A folder taken whole.
    const fn whole(self) -> LibraryFile {
        LibraryFile { tree: true, ..self }
    }

    const fn in_backups_only(self) -> LibraryFile {
        LibraryFile { backups_only: true, ..self }
    }

    const fn switched_by(self, switch: Switch) -> LibraryFile {
        LibraryFile { switch: Some(switch), ..self }
    }

    const fn appended_to(self) -> LibraryFile {
        LibraryFile { appended: true, ..self }
    }

    const fn made_again(self) -> LibraryFile {
        LibraryFile { remade: true, ..self }
    }

    /// A folder of content-named files ([`LibraryFile::content_named`]), taken whole.
    const fn content_named_by(self, extension: &'static str) -> LibraryFile {
        LibraryFile { tree: true, content_named: Some(extension), ..self }
    }
}

/// The extension of the files of the content-named folder `name` ([`LibraryFile::content_named`]).
pub fn content_named_extension(name: &str) -> Option<&'static str> {
    LIBRARY_FILES.iter().find(|f| name_matches(f.name, name)).and_then(|f| f.content_named)
}

/// The table's entry for `name`, an entry of a library's folder.
// (the web build copies no library's folder)
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn entry_for(name: &str) -> Option<&'static LibraryFile> {
    LIBRARY_FILES.iter().find(|f| name_matches(f.name, name))
}

/// Everything the app writes into a library's folder beside the entry file and the settings, in the order a copy takes
/// the kept names.
pub const LIBRARY_FILES: &[LibraryFile] = &[
    // the catalog's own files
    kept(DB_FILE, Class::Catalog, false),
    kept(LOG, Class::Catalog, false),
    kept(SNAPSHOT, Class::Catalog, false),
    // which library the folder is and where its photo ids were forked (`crate::lineage`): its own file, since an older
    // build rewrites the settings and drops what it does not know
    kept("lineage.json", Class::Catalog, false),
    // a log that could not be read to its end, copied aside at an open before the log was cut there
    left("catalog.log.damaged-*", Class::Evidence, false, "a damaged log the app set aside, kept for the user to look at"),
    // the user's own work: `prefs.json` and `presets.json` (the library's settings, and the develop presets, folders and
    // favourites when it keeps its own store), `folder-stamps.json` (the watched folders' last poll), `people.json`
    // (named people, their roles, the examples they were taught from and the suggestions the user accepted or refused:
    // derived from faces, and not rebuilt without teaching it again), `concepts.json` (the objects the user taught),
    // `publish.json` (the publish services and where each photo went) and `Profiles/` (the `.cube` looks the user
    // imported, which `presets.json` refers to when the library keeps its own store)
    kept("prefs.json", Class::UserMade, false).marked(b"-"),
    kept("presets.json", Class::UserMade, false).marked(b""),
    kept("folder-stamps.json", Class::Paired, false),
    kept("people.json", Class::UserMade, false).marked(b""),
    kept("concepts.json", Class::UserMade, false).marked(b""),
    kept("publish.json", Class::UserMade, false).marked(b""),
    kept("Profiles", Class::UserMade, true),
    // the face training choices (which of a person's confirmed faces recognition learns from, and which it was told to
    // leave out: the user's choice in People mode), one file per model
    kept(FACE_PROTOTYPES, Class::UserMade, false).stamped(),
    // what the importer of another program's catalog keeps to recognise, at a second import, what it has already
    // brought in: the virtual copies and albums have no file to recognise them by, and the catalog holds nothing of
    // them (issue #1312); the rest of `Interop/` is left out below
    kept(LIGHTROOM_INDEX, Class::UserMade, false),
    // the scanned sets: which photos the focus scan and the face scan have been through, 8 bytes a photo. Reading a large
    // library takes hours to days (about 48 to 89 hours of faces at 680,000 photos), and a restored catalog is paired with
    // its own set, so every copy keeps them. They are appended to in place by a scan, so a copy is made only after the
    // engine has saved what a scan holds (`Session::quiesce_for_backup`)
    kept("focus-scanned.bin", Class::Paired, false).stamped().appended_to(),
    kept(FACE_SCANNED, Class::Paired, false).stamped().appended_to(),
    // the generative fills: the patches (`<photo id>/<generation>-<n>.lcpatch`, `edge/` inside) and the record of each
    // generation, which can be results the user paid for; large, so the user may switch them off, and the copy kept
    // before an upgrade (which the upgrade does not touch them in) leaves them out
    kept(GENFILL_DIR, Class::UserMade, true).whole().in_backups_only().switched_by(Switch::Genfill),
    // what takes hours of a processor or graphics card to make again: the face embeddings and the search index (one file
    // per model, tied to photo ids, so a restore merges them), the denoised pictures and the Subject model's selections.
    // Only a backup takes them; thumbnails, smart previews and spot fills are left out (made again as they are wanted)
    kept(FACE_EMBEDDINGS, Class::Paired, false).in_backups_only().made_again().appended_to(),
    // (stamped: indexing changes nothing in the catalog, so without it a library that was only indexed looks unchanged)
    kept(ML_EMBEDDINGS, Class::Paired, false).in_backups_only().made_again().stamped(),
    kept("denoise", Class::Bulky, true).in_backups_only().made_again().content_named_by("lcdn"),
    kept("subject-masks", Class::Bulky, true).in_backups_only().made_again().content_named_by("lcsm"),
    // left out on purpose
    left(
        "view.json",
        Class::SessionState,
        false,
        "where the user left off (source, sort, selection), not something set up; rewritten at every close",
    ),
    left(
        "import-finishing.json",
        Class::SessionState,
        false,
        "the plan of an import not yet finished, bound to this moment's photo ids; removed when it is done",
    ),
    left(
        "background-skipped.json",
        Class::Paired,
        false,
        "which photos the background jobs found nothing to do for; they are tried again if it is lost",
    ),
    left("thumbs", Class::Bulky, true, "a cache: thumbnails"),
    left("Smart Previews", Class::Bulky, true, "a cache: smart previews, built again from the originals"),
    left("fills", Class::Bulky, true, "a cache: spot-removal fills, computed again"),
    left("Originals", Class::Foreign, true, "the photo files the library copied in: the photos themselves, backed up as files, not with the catalog"),
    left("Synced", Class::Foreign, true, "copies of photos synced from other devices, which still have them"),
    left("Immich", Class::Foreign, true, "files downloaded from the Immich server, which still has them"),
    // (the legacy spelling first: the order the places that look for backups have always tried them in)
    left(LEGACY_BACKUPS_DIR, Class::BackupRoot, true, "the backups themselves, under the name the first versions used"),
    left(BACKUPS_DIR, Class::BackupRoot, true, "the backups themselves"),
    left(
        INTEROP_DIR,
        Class::Foreign,
        true,
        "archives and lists of exceptions of imports from other programs, about what the source catalog holds, which is the real source; only Forget reads one back, for its warnings about the source as a whole (issue #2329); the import index in it is kept",
    ),
    left("sync", Class::Undecided, true, "device-sync state (the replica of the library); whether a backup keeps it is not decided"),
    left(
        "backup.json",
        Class::Transient,
        false,
        "what a backup holds, checksummed (`crate::manifest`): it is made with a backup and lives in its folder",
    ),
    left("catalog.lock", Class::Transient, false, "the lock that keeps a second program out of the open library"),
    left("catalog.lock.owner", Class::Transient, false, "a note of who holds the lock"),
    left("*.tmp", Class::Transient, false, "a file being written, renamed into place when whole"),
    left("*.new", Class::Transient, false, "a store being made, renamed into place when whole"),
    left("*.rewrite", Class::Transient, false, "a store being rewritten, renamed into place when whole"),
    left("*.migrating", Class::Transient, false, "a store being migrated, renamed into place when whole"),
    left("*.partial", Class::Transient, false, "a backup or copy being made, renamed into place when whole"),
    left("*.corrupt-*", Class::Evidence, false, "a damaged settings file the app set aside, kept for the user to look at"),
    // a restore (`crate::restore`): its record while files are moving, its files from the backup waiting to go in (the folder
    // being filled is `*.partial`, above), and the two folders it leaves behind
    left(
        "restore.journal",
        Class::Transient,
        false,
        "the record of a restore that is under way: made before the first file moves, retired when it ends",
    ),
    left(".restore-*.staged", Class::Transient, true, "a restore's files from the backup, waiting to be moved in"),
    left("before-restore *", Class::SetAside, true, "what a restore replaced, kept so that it can be undone; a copy of the library does not hold it"),
    left("restore-abandoned-*", Class::SetAside, true, "what a rolled-back restore had put in place, kept for you to look at"),
];

/// What the app keeps in its own settings folder (`lcc_engine::config::config_dir()`), one per user and beside every
/// library: none of it belongs to one library, so no backup of a library holds it, and a restore of one never touches it.
/// The names are the ones the engine and the app write today; a name here is read from the code that writes it, and the
/// engine's tests check the ones it declares as constants ([`app_entry`]).
pub const APP_FILES: &[LibraryFile] = &[
    left("ui.json", Class::UserMade, false, "the interface's settings and the list of recent libraries"),
    left("Library Store", Class::UserMade, true, "presets, folders and favourites shared by the libraries that keep none of their own"),
    left("sensor-maps", Class::UserMade, true, "each camera's sensor map, learned over many shots, and the dark frames"),
    left("connections.json", Class::Undecided, false, "the connected services (machine-local); what a restore does with it is not decided"),
    left(
        "genfill-consent.json",
        Class::Undecided,
        false,
        "the generative-fill terms accepted (machine-local); what a restore does with it is not decided",
    ),
    left("genfill-keys.json", Class::Secret, false, "the API keys of the generative-fill services"),
    left("genfill-keys.lock", Class::Transient, false, "the lock a change to the generative-fill keys is made under"),
    left("credentials.enc", Class::Secret, false, "the credentials of the connected services"),
    left("credentials.json", Class::Secret, false, "which credentials are stored"),
    left("instance.json", Class::Secret, false, "a token and the process id of the running copy"),
    left("control-token-*", Class::Secret, false, "the token of the control channel, written while it is on"),
    left("immich", Class::Bulky, true, "the Immich accounts' cache"),
    left("logs", Class::Transient, true, "the log files"),
    left("window-init.marker", Class::Transient, false, "a marker that a window opened, to notice a graphics failure"),
    left("window-hung", Class::Transient, false, "which graphics backends hung or died while a window was starting"),
    left("window-lost", Class::Transient, false, "which graphics backend a window lost its device with"),
    left("window-renderer-2", Class::Transient, false, "the graphics backend chosen for the window"),
    left("gpu-init.marker", Class::Transient, false, "a marker that the graphics card was being set up, to notice a failure"),
    left("gpu-lost.marker", Class::Transient, false, "a marker that the graphics card was lost"),
    left("control-surfaces.json", Class::UserMade, false, "the settings of control surfaces"),
    left("ui.json.corrupt-*", Class::Evidence, false, "a damaged settings file of the interface, set aside"),
    left("ui.json.layout-*", Class::Evidence, false, "the interface's settings as they were before a damaged layout was dropped"),
    left("models", Class::Bulky, true, "downloaded face models"),
    left("denoise-models", Class::Bulky, true, "downloaded denoise models"),
    left("ml-models", Class::Bulky, true, "downloaded search and selection models"),
];

/// What the library's folder holds under a name: see [`library_entry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryEntry {
    /// Part of every copy of the library's files (a backup, and the copy kept before an upgrade, but for the entries
    /// that are `backups_only`).
    Kept,
    /// Left out of copies, for this reason ([`LIBRARY_FILES`]).
    NotKept(&'static str),
    /// A name nobody classified: a file the app started writing without saying whether a copy keeps it.
    Unknown,
}

/// Whether `name` (an entry of a library's folder) is kept by the copies of the library, is left out on purpose, or has
/// not been classified.
pub fn library_entry(name: &str) -> LibraryEntry {
    if name == SETTINGS_FILE || is_entry_file(name) {
        return LibraryEntry::Kept;
    }
    match LIBRARY_FILES.iter().find(|f| name_matches(f.name, name)).map(|f| f.fate) {
        Some(Fate::Kept) => LibraryEntry::Kept,
        Some(Fate::NotKept(why)) => LibraryEntry::NotKept(why),
        None => LibraryEntry::Unknown,
    }
}

/// `name` is the library's entry file: any name with a catalog extension.
pub(crate) fn is_entry_file(name: &str) -> bool {
    std::path::Path::new(name).extension().and_then(|x| x.to_str()).is_some_and(|x| lcc_brand::catalog_exts().any(|c| c.eq_ignore_ascii_case(x)))
}

/// What `name` (an entry of a library's folder) is: the catalog's entry and settings files, or the class of the first
/// entry of [`LIBRARY_FILES`] that matches it; `None` for a name nobody classified.
pub fn class_of(name: &str) -> Option<Class> {
    if name == SETTINGS_FILE || is_entry_file(name) {
        return Some(Class::Catalog);
    }
    LIBRARY_FILES.iter().find(|f| name_matches(f.name, name)).map(|f| f.class)
}

/// What the app's settings folder holds under `name` ([`APP_FILES`]): left out of every backup, for this reason, or a name
/// nobody classified. (The same answer as [`library_entry`], for the other folder.)
pub fn app_entry(name: &str) -> LibraryEntry {
    match APP_FILES.iter().find(|f| name_matches(f.name, name)).map(|f| f.fate) {
        Some(Fate::Kept) => LibraryEntry::Kept,
        Some(Fate::NotKept(why)) => LibraryEntry::NotKept(why),
        None => LibraryEntry::Unknown,
    }
}

/// `name` against `pattern`, in which `*` stands for any text (also none): the text before the first `*` starts the
/// name, the text after the last ends it (the two never overlap), and the pieces between come in order.
pub fn name_matches(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let (Some(first), Some(last)) = (parts.next(), parts.next_back()) else { return pattern == name };
    let Some(mut rest) = name.strip_prefix(first) else { return false };
    for middle in parts {
        let Some(at) = rest.find(middle) else { return false };
        rest = rest.get(at + middle.len()..).unwrap_or_default();
    }
    rest.ends_with(last)
}

/// Everything of a library to keep before an upgrade or in a backup, except the entry file and the settings file (each
/// caller adds those): the catalog's own files, then the user's own work. A name may be a pattern (one file per model),
/// which the caller expands against the library's folder. A name the library doesn't have is skipped by the copy, so the
/// v3 migration's copy (a library with no `catalog.redb` yet) uses the same list.
pub fn files_to_keep() -> Vec<&'static str> {
    LIBRARY_FILES.iter().filter(|f| f.fate == Fate::Kept && !f.backups_only).map(|f| f.name).collect()
}

/// What a backup keeps with the user's `options`: [`files_to_keep`], and the entries only a backup keeps.
pub fn backup_files(options: &BackupOptions) -> impl Iterator<Item = &'static LibraryFile> + '_ {
    LIBRARY_FILES.iter().filter(move |f| f.fate == Fate::Kept && options.allows(f))
}

/// The kept entries that are not the catalog's own files and that every copy takes: what the app keeps beside the
/// catalog.
pub fn kept_state() -> impl Iterator<Item = &'static LibraryFile> {
    LIBRARY_FILES.iter().filter(|f| f.fate == Fate::Kept && f.class != Class::Catalog && !f.backups_only)
}

/// The names left out of copies, each with the reason.
pub fn not_kept() -> impl Iterator<Item = (&'static str, &'static str)> {
    LIBRARY_FILES.iter().filter_map(|f| match f.fate {
        Fate::NotKept(why) => Some((f.name, why)),
        Fate::Kept => None,
    })
}

/// The files whose change makes a backup worth taking ([`crate::Journal::backup_mark`]): the user's own work, not the
/// folder stamps, which change at every poll of a watched folder. Each with what a missing file adds to the mark.
pub fn marked_files() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    LIBRARY_FILES.iter().filter(|f| !f.stamp).filter_map(|f| f.mark.map(|absent| (f.name, absent)))
}

/// The files whose size and modification time, not their bytes, go into the backup mark (the scanned sets).
pub fn stamped_files() -> impl Iterator<Item = &'static str> {
    LIBRARY_FILES.iter().filter(|f| f.stamp).map(|f| f.name)
}

/// The folders (inside a library) that may hold backups of it, in the order they are looked in.
pub fn backup_root_names() -> impl Iterator<Item = &'static str> {
    LIBRARY_FILES.iter().filter(|f| f.class == Class::BackupRoot).map(|f| f.name)
}

/// The page `docs/backup-contents.md`: every name the app writes into a library's folder and into its own settings folder,
/// and what a backup does with it. Generated from the tables, so it says what the code does (a test compares the file
/// with this, and rewrites it when `BK_UPDATE_DOCS` is set).
pub fn contents_page() -> String {
    fn rows(files: &[LibraryFile], backup_column: bool) -> String {
        let mut out = String::new();
        for f in files {
            let name = format!("`{}{}`", f.name, if f.folder { "/" } else { "" });
            let (kept, why) = match f.fate {
                Fate::Kept => {
                    let mut extra = Vec::new();
                    let only = f.content_named.map(|extension| format!("its `.{extension}` files"));
                    if let Some(only) = only.as_deref() {
                        extra.push(only);
                    } else if f.name == GENFILL_DIR {
                        // the folder holds more than fills, and what it holds of a request is private
                        extra.push("the whole folder, with the records of paid requests and their prompts and replies");
                    } else if f.tree {
                        extra.push("the whole folder");
                    }
                    if f.switch.is_some() {
                        extra.push("you can switch it off");
                    }
                    let base = if f.backups_only { "a backup only" } else { "**yes**" };
                    let kept = if extra.is_empty() { base.to_string() } else { format!("{base} ({})", extra.join("; ")) };
                    (kept, if f.backups_only { "the copy kept before an upgrade leaves it out".to_string() } else { String::new() })
                }
                Fate::NotKept(why) => ("no".to_string(), why.to_string()),
            };
            if backup_column {
                out.push_str(&format!("| {name} | {} | {kept} | {why} |\n", f.class.label()));
            } else {
                out.push_str(&format!("| {name} | {} | {why} |\n", f.class.label()));
            }
        }
        out
    }
    let mut page = String::new();
    page.push_str("<!-- Generated from `crates/catalog/src/library_files.rs` by the test `the_contents_page_is_generated_from_the_tables`. Do not edit: change the table, then run that test with `BK_UPDATE_DOCS=1`. -->\n\n");
    page.push_str("# What a backup holds\n\n");
    page.push_str("A library's backup holds the catalog (`catalog.redb`, `catalog.log`, `catalog.snap`), the library's entry file and `catalog-settings.json`, and what the table below marks as kept. The same list, less the entries marked \"a backup only\", is what the copy kept before an upgrade and the copy kept before a v3 migration hold. A name the table does not list is left out, so a file the app starts writing has to be added to the table.\n\n");
    page.push_str("## In a library's folder\n\n| Name | What it is | In a backup | Why |\n|---|---|---|---|\n");
    page.push_str(&rows(LIBRARY_FILES, true));
    page.push_str("\n## In the app's settings folder\n\nNone of this belongs to one library, so no backup of a library holds it, and a restore never touches it.\n\n| Name | What it is | Why |\n|---|---|---|\n");
    page.push_str(&rows(APP_FILES, false));
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a copy keeps, name by name, and what a change marks: a copy that takes a different set of names is a change
    /// of behavior, and this is where it is noticed. (It was the six names, `Profiles` and the catalog's own, until the
    /// face training choices and the Lightroom import index joined them.)
    #[test]
    fn the_table_gives_the_lists_a_copy_takes() {
        assert_eq!(
            files_to_keep(),
            [
                "catalog.redb",
                "catalog.log",
                "catalog.snap",
                "lineage.json",
                "prefs.json",
                "presets.json",
                "folder-stamps.json",
                "people.json",
                "concepts.json",
                "publish.json",
                "Profiles",
                "face-prototypes-*.json",
                "Interop/lightroom-index.json",
                "focus-scanned.bin",
                "face-scanned.bin"
            ]
        );
        let marked: Vec<_> = marked_files().collect();
        assert_eq!(marked, [("prefs.json", &b"-"[..]), ("presets.json", b""), ("people.json", b""), ("concepts.json", b""), ("publish.json", b"")]);
        assert_eq!(backup_root_names().collect::<Vec<_>>(), ["Backups", "backups"], "the order they were always tried in");
        assert_eq!(stamped_files().collect::<Vec<_>>(), ["face-prototypes-*.json", "focus-scanned.bin", "face-scanned.bin", "ml-embeddings-*.bin"]);
        assert_eq!(
            not_kept().count(),
            27,
            "the 27 names left out before the generative fills, less them, the scanned sets, the embeddings, the denoised pictures and \
             the selections, plus `backup.json`, the four of a restore and the damaged log"
        );
        let backup: Vec<_> = backup_files(&BackupOptions::default()).map(|f| f.name).collect();
        assert!(
            backup.ends_with(&["face-scanned.bin", "genfill", "face-embeddings-*.bin", "ml-embeddings-*.bin", "denoise", "subject-masks"]),
            "a backup also takes the fills and what is slow to make again: {backup:?}"
        );
        assert!(!files_to_keep().contains(&"genfill"), "the copy before an upgrade does not");
        let off: Vec<_> = backup_files(&BackupOptions { genfill: false }).map(|f| f.name).collect();
        let mut expected = files_to_keep();
        expected.extend(["face-embeddings-*.bin", "ml-embeddings-*.bin", "denoise", "subject-masks"]);
        assert_eq!(off, expected, "the switch is for the fills alone");
    }

    /// The class says what a name is, and so mostly what a copy does with it.
    #[test]
    fn a_class_fixes_what_a_copy_does_unless_it_is_paired_or_evidence() {
        for f in LIBRARY_FILES {
            match f.class {
                Class::Catalog | Class::UserMade => assert_eq!(f.fate, Fate::Kept, "{} is the user's own and must be kept", f.name),
                // large and made again on demand: left out, but for the content-named folders a backup alone takes
                Class::Bulky if f.content_named.is_some() => assert!(f.backups_only && f.tree, "{}", f.name),
                Class::Bulky
                | Class::Foreign
                | Class::Transient
                | Class::SessionState
                | Class::BackupRoot
                | Class::Undecided
                | Class::Secret
                | Class::SetAside => {
                    assert!(matches!(f.fate, Fate::NotKept(_)), "{} is left out by its class", f.name)
                }
                // decided entry by entry: the folder stamps and the embeddings are kept, the skip record and the damaged
                // copies are not
                Class::Paired | Class::Evidence => {}
            }
        }
    }

    /// The names this table spells out are the ones their writers use.
    #[test]
    fn the_table_names_what_the_writers_name() {
        let listed = |name: &str, class: Class| assert_eq!(class_of(name), Some(class), "{name}");
        listed(crate::lock::LOCK, Class::Transient);
        listed(crate::lock::OWNER, Class::Transient);
        listed(crate::manifest::MANIFEST_FILE, class_of("backup.json").unwrap());
        listed(crate::lineage::LINEAGE_FILE, Class::Catalog);
        listed(crate::restore_journal::JOURNAL_FILE, Class::Transient);
        listed(&format!("{}2026-01-01 000000", crate::restore_journal::SET_ASIDE_PREFIX), Class::SetAside);
        listed(&format!("{}2026-01-01 000000", crate::restore_journal::ABANDONED_PREFIX), Class::SetAside);
        listed(&format!("{}.damaged-7", crate::journal::LOG), Class::Evidence);
    }

    /// A name appears once, a reason is never empty, and nothing is a pattern by accident.
    #[test]
    fn every_entry_is_distinct_and_says_why_it_is_left_out() {
        for (i, f) in LIBRARY_FILES.iter().enumerate() {
            assert!(!f.name.is_empty(), "entry {i} has no name");
            assert!(LIBRARY_FILES.iter().skip(i + 1).all(|g| g.name != f.name), "{} is listed twice", f.name);
            if let Fate::NotKept(why) = f.fate {
                assert!(!why.is_empty(), "{}: a name left out says why", f.name);
            }
            assert!(f.mark.is_none() || f.fate == Fate::Kept, "{} marks a change but is not kept", f.name);
        }
    }

    /// A name nobody classified is unknown, never kept or left out by default (and the spelling is exact).
    #[test]
    fn a_name_in_the_library_folder_is_kept_left_out_with_a_reason_or_unknown() {
        for f in LIBRARY_FILES.iter().filter(|f| f.fate == Fate::Kept).map(|f| f.name.replace('*', "model")).chain([SETTINGS_FILE.to_string()]) {
            assert_eq!(library_entry(&f), LibraryEntry::Kept, "{f}");
        }
        assert_eq!(
            library_entry(&format!("My Library.{}", lcc_brand::CATALOG_EXT)),
            LibraryEntry::Kept,
            "the entry file, whatever the library is called"
        );
        for (pattern, why) in not_kept() {
            let sample = pattern.replace('*', "x");
            assert_eq!(library_entry(&sample), LibraryEntry::NotKept(why), "{sample}");
        }
        for kept in ["people.json", "concepts.json", "publish.json", "Profiles"] {
            assert_eq!(library_entry(kept), LibraryEntry::Kept, "{kept}");
        }
        for left_out in ["view.json", "thumbs", "Smart Previews", "fills", "catalog.lock", "catalog.redb.rewrite"] {
            assert!(matches!(library_entry(left_out), LibraryEntry::NotKept(_)), "{left_out}");
        }
        for unknown in ["mystery.json", "profiles", "People.json", "people.json.bak", "", "face-embeddings.bin"] {
            assert_eq!(library_entry(unknown), LibraryEntry::Unknown, "{unknown:?}");
        }
    }

    /// No pattern of what is left out can match a name that is kept, so the order of the entries decides nothing.
    #[test]
    fn nothing_kept_is_matched_by_a_pattern_of_what_is_left_out() {
        for kept in files_to_keep().into_iter().chain([SETTINGS_FILE]) {
            let sample = kept.replace('*', "model");
            for (pattern, _) in not_kept() {
                assert!(!name_matches(pattern, &sample), "{pattern} matches {sample}");
            }
        }
    }

    /// Nothing of the app's settings folder is in any backup, a secret is said to be one, and a name nobody classified is
    /// unknown.
    #[test]
    fn the_app_settings_folder_is_left_out_whole() {
        for f in APP_FILES {
            assert!(matches!(f.fate, Fate::NotKept(_)), "{} is in the app's folder, which no backup of a library holds", f.name);
            let sample = f.name.replace('*', "7980");
            assert!(matches!(app_entry(&sample), LibraryEntry::NotKept(_)), "{sample}");
        }
        for secret in ["genfill-keys.json", "credentials.enc", "instance.json", "control-token-7980"] {
            assert!(APP_FILES.iter().any(|f| f.class == Class::Secret && name_matches(f.name, secret)), "{secret} is a secret");
        }
        assert_eq!(app_entry("something-new.json"), LibraryEntry::Unknown);
        assert_eq!(app_entry(""), LibraryEntry::Unknown);
        assert_eq!(app_entry("control-token-"), app_entry("control-token-"), "a star may match nothing");
        assert!(matches!(app_entry("control-token-"), LibraryEntry::NotKept(_)));
        assert!(LIBRARY_FILES.iter().all(|f| APP_FILES.iter().all(|g| g.name != f.name)), "a name is the library's or the app's, not both");
    }

    /// `docs/backup-contents.md` is the tables, as text: a change to a table that leaves the page as it was is noticed.
    #[test]
    fn the_contents_page_is_generated_from_the_tables() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/backup-contents.md");
        let page = contents_page();
        assert!(page.contains("prompts and replies"), "the page says that a backup holds the prompts of paid requests");
        if std::env::var_os("BK_UPDATE_DOCS").is_some() {
            std::fs::write(&path, &page).unwrap();
        }
        // A Windows checkout can hold the page with CRLF line endings; the page is generated with LF (as
        // the em-dash test in lcc-ui-egui already reads source files with).
        let on_disk = std::fs::read_to_string(&path).unwrap_or_default().replace("\r\n", "\n");
        assert!(on_disk == page, "docs/backup-contents.md is out of date: run `BK_UPDATE_DOCS=1 cargo test -p lcc-catalog the_contents_page`");
    }

    /// The names the engine drops an index by are entries of the table.
    #[test]
    fn the_index_patterns_are_entries_of_the_table() {
        for pattern in [FACE_SCANNED, FACE_EMBEDDINGS, FACE_PROTOTYPES, ML_EMBEDDINGS] {
            assert!(LIBRARY_FILES.iter().any(|f| f.name == pattern), "{pattern}");
        }
    }

    /// `*` is any text, also none; the text before the first and after the last never share a character.
    #[test]
    fn a_star_matches_any_text_and_the_ends_never_overlap() {
        assert!(name_matches("a*b", "ab"), "none between");
        assert!(name_matches("a*b", "axxb"), "some between");
        assert!(!name_matches("a*b", "a"), "one below: no end");
        assert!(!name_matches("a*b", "b"), "one below: no start");
        assert!(!name_matches("ab*ba", "aba"), "the ends would share the middle a");
        assert!(name_matches("ab*ba", "abba"), "at the length where they just meet");
        assert!(name_matches("ab*ba", "abxba"), "one above");
        assert!(name_matches("*.corrupt-*", "x.corrupt-"), "two stars, the last empty");
        assert!(!name_matches("*.corrupt-*", "x.corrupt"), "the middle piece is needed");
        assert!(name_matches("a*b*c", "abc") && name_matches("a*b*c", "aXbYc") && !name_matches("a*b*c", "acb"), "pieces in order");
        assert!(name_matches("exact", "exact") && !name_matches("exact", "exact2") && !name_matches("exact", "exac"), "no star: equal");
        assert!(!name_matches("exact", ""), "an empty name");
    }
}
