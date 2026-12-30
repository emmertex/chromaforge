//! Lazy, unsaved lookup indexes rebuilt on demand and kept current by `Catalog::apply`.
//! Keyword index is invalidated on any keyword-affecting op and rebuilt lazily.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use crate::query::{photo_directly_in, photo_in_root};
use crate::{AlbumId, Catalog, Op, Photo, PhotoId, Source, StackId};

#[derive(Default)]
pub(crate) struct Indexes {
    /// None if a photo appears in >1 stack (hand-edited file); falls back to linear scan.
    stacks: OnceLock<Option<HashMap<PhotoId, StackId>>>,
    /// Regular albums only (smart albums empty).
    albums: OnceLock<HashMap<AlbumId, HashSet<PhotoId>>>,
    pub(crate) folder_collections: OnceLock<HashMap<AlbumId, Vec<AlbumId>>>,
    folders: OnceLock<HashMap<String, HashSet<PhotoId>>>,
    /// Lower-cased file name -> photos.
    names: OnceLock<HashMap<String, HashSet<PhotoId>>>,
    keywords: OnceLock<crate::keywords::KeywordIndex>,
    keyword_tree: OnceLock<std::sync::Arc<Vec<crate::keywords::KeywordNode>>>,
    /// Lower-cased free-text search fields; touched photos removed until >1/8 stale, then dropped.
    search: OnceLock<HashMap<PhotoId, Box<[Box<str>]>>>,
    /// Lower-cased Text-rule text.
    rule_text: OnceLock<HashMap<PhotoId, Box<str>>>,
    /// Original -> its virtual copies (`Photo::copy_of`), each list sorted.
    copies: OnceLock<HashMap<PhotoId, Vec<PhotoId>>>,
    /// Content key -> photos.
    contents: OnceLock<HashMap<String, Vec<PhotoId>>>,
    /// Whether any smart album queries `sameContent`.
    contents_asked: OnceLock<bool>,
    /// Reference photo -> Vignetting Calibration state; dropped on any relevant op.
    pub(crate) vignetting_references: OnceLock<HashMap<PhotoId, crate::ReferenceState>>,
}

/// Clones start empty (made for saving, not querying).
impl Clone for Indexes {
    fn clone(&self) -> Self {
        Indexes::default()
    }
}

/// Derived state: ignored in equality.
impl PartialEq for Indexes {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for Indexes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let stacks = self.stacks.get().map(|m| m.as_ref().map(HashMap::len));
        f.debug_struct("Indexes")
            .field("stacks", &stacks)
            .field("albums", &self.albums.get().map(HashMap::len))
            .field("folders", &self.folders.get().map(HashMap::len))
            .field("names", &self.names.get().map(HashMap::len))
            .field("copies", &self.copies.get().map(HashMap::len))
            .field("keywords", &self.keywords.get().is_some())
            .field("keyword_tree", &self.keyword_tree.get().is_some())
            .field("search", &self.search.get().map(HashMap::len))
            .field("rule_text", &self.rule_text.get().map(HashMap::len))
            .finish()
    }
}

impl Indexes {
    /// Invalidate indexes affected by `op`.
    pub(crate) fn op_applied(&mut self, op: &Op) {
        // Keep keyword index only for ops that cannot alter keywords.
        let keeps_keywords = matches!(
            op,
            Op::SetRating { .. }
                | Op::SetFlag { .. }
                | Op::SetLabel { .. }
                | Op::SetDevelop { .. }
                | Op::SetVersions { .. }
                | Op::SetHistory { .. }
                | Op::PushHistory { .. }
                | Op::SetHistoryCursor { .. }
                | Op::SetBefore { .. }
                | Op::SetExported { .. }
                | Op::SetMergeSources { .. }
                | Op::SetPreview { .. }
                | Op::SetSensorNoise { .. }
                | Op::SetCaptured { .. }
                | Op::SetFile { .. }
                | Op::Relink { .. }
                | Op::SetSha1 { .. }
                | Op::SetAnalysis { .. }
                | Op::SetCullReport { .. }
                | Op::SetEmbeddedStamp { .. }
                | Op::SetRewritten { .. }
                | Op::Batch { .. }
                | Op::ImportChunk { .. }
                | Op::ImportUnchunk { .. }
                | Op::ImportStatus { .. }
                | Op::ImportDrop { .. }
        );
        if !keeps_keywords {
            self.keywords = OnceLock::new();
            self.keyword_tree = OnceLock::new();
        }
        // Keep reference state only for ops that cannot alter map table, files, SHA-1s, or deleted state.
        let keeps_references = matches!(
            op,
            Op::SetRating { .. }
                | Op::SetFlag { .. }
                | Op::SetLabel { .. }
                | Op::SetDevelop { .. }
                | Op::SetVersions { .. }
                | Op::SetHistory { .. }
                | Op::PushHistory { .. }
                | Op::SetHistoryCursor { .. }
                | Op::SetBefore { .. }
                | Op::SetExported { .. }
                | Op::SetMergeSources { .. }
                | Op::SetPreview { .. }
                | Op::SetSensorNoise { .. }
                | Op::SetCaptured { .. }
                | Op::SetMeta { .. }
                | Op::SetAnalysis { .. }
                | Op::SetCullReport { .. }
                | Op::SetEmbeddedStamp { .. }
                | Op::SetRewritten { .. }
                | Op::Batch { .. }
                | Op::ImportChunk { .. }
                | Op::ImportUnchunk { .. }
                | Op::ImportStatus { .. }
                | Op::ImportDrop { .. }
        );
        if !keeps_references {
            self.vignetting_references = OnceLock::new();
        }
    }

    /// Evict `id` from text indexes; drop entire index if >1/8 of `photos` are missing.
    pub(crate) fn photo_touched(&mut self, id: PhotoId, photos: usize) {
        let gone = |len: usize| len.saturating_mul(8) < photos.saturating_mul(7);
        if let Some(m) = self.search.get_mut() {
            m.remove(&id);
            if gone(m.len()) {
                self.search = OnceLock::new();
            }
        }
        if let Some(m) = self.rule_text.get_mut() {
            m.remove(&id);
            if gone(m.len()) {
                self.rule_text = OnceLock::new();
            }
        }
    }

    pub(crate) fn stack_changed(&mut self, id: StackId, old: &[PhotoId], new: &[PhotoId]) {
        let Some(Some(m)) = self.stacks.get_mut() else { return };
        for p in old {
            if m.get(p) == Some(&id) {
                m.remove(p);
            }
        }
        for p in new {
            m.insert(*p, id);
        }
    }

    pub(crate) fn file_changed(&mut self, id: PhotoId, old: Option<&str>, new: Option<&str>) {
        if old == new {
            return;
        }
        if let Some(m) = self.folders.get_mut() {
            rekey(m, id, old.and_then(photo_folder_index_key), new.and_then(photo_folder_index_key));
        }
        if let Some(m) = self.names.get_mut() {
            rekey(m, id, old.and_then(file_name_index_key), new.and_then(file_name_index_key));
        }
    }

    /// Photo `id`, a copy of `root` when that is `Some`, is added (`added`) or removed. A photo that is no copy changes
    /// nothing here.
    pub(crate) fn copy_changed(&mut self, id: PhotoId, root: Option<PhotoId>, added: bool) {
        let (Some(m), Some(root)) = (self.copies.get_mut(), root) else { return };
        if added {
            let list = m.entry(root).or_default();
            if let Err(at) = list.binary_search(&id) {
                list.insert(at, id);
            }
        } else if let Some(list) = m.get_mut(&root) {
            list.retain(|c| *c != id);
            if list.is_empty() {
                m.remove(&root);
            }
        }
    }

    pub(crate) fn album_changed(&mut self, id: AlbumId, photos: Option<&[PhotoId]>) {
        let Some(m) = self.albums.get_mut() else { return };
        match photos {
            Some(photos) => {
                m.insert(id, photos.iter().copied().collect());
            }
            None => {
                m.remove(&id);
            }
        }
    }

    fn content_changed(&mut self, id: PhotoId, old: Option<&str>, new: Option<String>) {
        let Some(m) = self.contents.get_mut() else { return };
        if let Some(old) = old
            && let Some(ids) = m.get_mut(old)
        {
            ids.retain(|p| *p != id);
            if ids.is_empty() {
                m.remove(old);
            }
        }
        if let Some(new) = new {
            m.entry(new).or_default().push(id);
        }
    }

    pub(crate) fn albums_changed(&mut self) {
        self.contents_asked = OnceLock::new();
        self.folder_collections = OnceLock::new();
    }
}

fn rekey(m: &mut HashMap<String, HashSet<PhotoId>>, id: PhotoId, old: Option<String>, new: Option<String>) {
    if let Some(k) = old
        && let Some(set) = m.get_mut(&k)
    {
        set.remove(&id);
        if set.is_empty() {
            m.remove(&k);
        }
    }
    if let Some(k) = new {
        m.entry(k).or_default().insert(id);
    }
}

fn plain_posix(path: &str) -> bool {
    !cfg!(windows)
        && path.starts_with('/')
        && !path.contains('\\')
        && !path.contains("//")
        && !path.contains("/./")
        && !path.contains("/../")
        && !path.ends_with('/')
        && !path.ends_with("/.")
        && !path.ends_with("/..")
}

/// Lower-cased folder key of a file path (`None` for bare relative names); fast path for plain POSIX.
pub fn photo_folder_index_key(path: &str) -> Option<String> {
    let cut = |key: &str| key.rsplit_once('/').map(|(dir, _)| if dir.is_empty() { "/".to_string() } else { dir.to_lowercase() });
    if plain_posix(path) { cut(path) } else { cut(&crate::query::folder_key(path)) }
}

/// Folder-index key matching `photo_folder_index_key`.
pub fn folder_index_key(folder: &str) -> String {
    let key = crate::query::folder_key(folder).to_lowercase();
    // Root keys end in `/` (`c:/`, `//srv/share/`); strip trailing `/` to match file folder keys.
    match key.strip_suffix('/') {
        Some(k) if !k.is_empty() => k.to_string(),
        _ => key,
    }
}

/// Lower-cased file name (`/` and `\` both treated as separators across platforms).
pub fn file_name_index_key(path: &str) -> Option<String> {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().filter(|n| !n.is_empty() && *n != "." && *n != "..").map(str::to_lowercase)
}

pub(crate) fn file_path(s: &Source) -> Option<&str> {
    match s {
        Source::File { path } => Some(path),
        Source::Demo { .. } => None,
    }
}

fn sorted(set: Option<&HashSet<PhotoId>>) -> Vec<PhotoId> {
    let mut v: Vec<PhotoId> = set.map(|s| s.iter().copied().collect()).unwrap_or_default();
    v.sort_unstable();
    v
}

/// Base content hash (without `:dup<id>`); `None` for virtual copies, deleted, or local-only photos.
pub(crate) fn content_key(p: &Photo) -> Option<&str> {
    if p.copy_of.is_some() || p.deleted || p.local {
        return None;
    }
    p.content_hash.as_deref().map(|h| h.split(':').next().unwrap_or(h)).filter(|h| !h.is_empty())
}

impl Catalog {
    /// True if `p` is this catalog's own instance (`ptr::eq`), not a modified copy.
    fn is_own(&self, p: &crate::Photo) -> bool {
        self.photos.get(&p.id).is_some_and(|own| std::ptr::eq(&**own, p))
    }

    /// Cached search fields for `p`; `build` populates the whole index on first pass.
    pub(crate) fn search_fields(&self, p: &crate::Photo, build: bool) -> Option<&[Box<str>]> {
        if !self.is_own(p) {
            return None;
        }
        let m = if build {
            self.index.search.get_or_init(|| self.photos.values().map(|p| (p.id, crate::query::search_fields_of(p))).collect())
        } else {
            self.index.search.get()?
        };
        m.get(&p.id).map(|f| &**f)
    }

    /// Cached Text-rule text for `p`.
    pub(crate) fn rule_text(&self, p: &crate::Photo) -> Option<&str> {
        if !self.is_own(p) {
            return None;
        }
        let m = self.index.rule_text.get_or_init(|| self.photos.values().map(|p| (p.id, crate::rules::rule_text_of(p).into())).collect());
        m.get(&p.id).map(|t| &**t)
    }

    /// The virtual copies of photo `root`, by id (none for a photo with no copies, a copy, or one that is not there).
    /// Read from a lookup built on the first ask and kept current as photos come and go, so asking once for every photo
    /// of a library does not read the library once each time.
    pub fn copies_of(&self, root: PhotoId) -> Vec<PhotoId> {
        let m = self.index.copies.get_or_init(|| {
            let mut m: HashMap<PhotoId, Vec<PhotoId>> = HashMap::new();
            // (the photos are in id order, so each list is sorted as it is built)
            for p in self.photos.values() {
                if let Some(root) = p.copy_of {
                    m.entry(root).or_default().push(p.id);
                }
            }
            m
        });
        m.get(&root).cloned().unwrap_or_default()
    }

    pub(crate) fn stack_id_of(&self, photo: PhotoId) -> Option<StackId> {
        let m = self.index.stacks.get_or_init(|| {
            let mut m = HashMap::new();
            for s in self.stacks.values() {
                for p in &s.photos {
                    if m.insert(*p, s.id).is_some_and(|other| other != s.id) {
                        return None;
                    }
                }
            }
            Some(m)
        });
        match m {
            Some(m) => m.get(&photo).copied(),
            // Fallback: first stack in id order.
            None => self.stacks.values().find(|s| s.photos.contains(&photo)).map(|s| s.id),
        }
    }

    pub(crate) fn album_lists(&self, album: AlbumId, photo: PhotoId) -> bool {
        let m = self.index.albums.get_or_init(|| self.albums.values().map(|a| (a.id, a.photos.iter().copied().collect())).collect());
        m.get(&album).is_some_and(|s| s.contains(&photo))
    }

    fn file_index(&self, key: fn(&str) -> Option<String>) -> HashMap<String, HashSet<PhotoId>> {
        let mut m: HashMap<String, HashSet<PhotoId>> = HashMap::new();
        for p in self.photos.values() {
            if let Some(k) = file_path(&p.source).and_then(key) {
                m.entry(k).or_default().insert(p.id);
            }
        }
        m
    }

    /// Photos directly in `folder_key` (case-insensitive grouping; caller checks exact path), sorted by id.
    pub fn photos_in_folder_any_case(&self, folder_key: &str) -> Vec<PhotoId> {
        sorted(self.index.folders.get_or_init(|| self.file_index(photo_folder_index_key)).get(folder_key))
    }

    /// True if library has non-deleted, non-local photos strictly below `root`.
    pub(crate) fn holds_photos_below(&self, root: &str) -> bool {
        let lower = root.to_lowercase();
        let own = lower.trim_end_matches('/');
        self.index
            .folders
            .get_or_init(|| self.file_index(photo_folder_index_key))
            .iter()
            .filter(|(k, _)| crate::query::key_within(k, &lower) && k.trim_end_matches('/') != own)
            .flat_map(|(_, ids)| ids)
            .any(|id| self.photos.get(id).is_some_and(|p| p.in_library() && photo_in_root(p, root) && !photo_directly_in(p, root)))
    }

    /// Photos with file name `name_lower` (case-insensitive), sorted by id.
    pub fn photos_named_any_case(&self, name_lower: &str) -> Vec<PhotoId> {
        sorted(self.index.names.get_or_init(|| self.file_index(file_name_index_key)).get(name_lower))
    }

    pub(crate) fn keyword_index(&self) -> &crate::keywords::KeywordIndex {
        self.index.keywords.get_or_init(|| crate::keywords::KeywordIndex::build(self))
    }

    pub(crate) fn cached_keyword_tree(
        &self,
        build: impl FnOnce() -> std::sync::Arc<Vec<crate::keywords::KeywordNode>>,
    ) -> std::sync::Arc<Vec<crate::keywords::KeywordNode>> {
        self.index.keyword_tree.get_or_init(build).clone()
    }

    fn contents(&self) -> &HashMap<String, Vec<PhotoId>> {
        self.index.contents.get_or_init(|| {
            let mut m: HashMap<String, Vec<PhotoId>> = HashMap::with_capacity(self.photos.len());
            for p in self.photos.values() {
                if let Some(k) = content_key(p) {
                    m.entry(k.to_string()).or_default().push(p.id);
                }
            }
            m
        })
    }

    pub fn has_same_content(&self, p: &Photo) -> bool {
        content_key(p).is_some_and(|k| self.contents().get(k).is_some_and(|ids| ids.iter().any(|id| *id != p.id)))
    }

    /// True if content index is built or a smart album queries `sameContent`.
    pub(crate) fn follows_contents(&self) -> bool {
        self.index.contents.get().is_some()
            || *self.index.contents_asked.get_or_init(|| {
                self.albums.values().any(|a| a.smart.as_ref().and_then(|f| f.rule_set.as_ref()).is_some_and(|r| r.reads("sameContent")))
            })
    }

    pub(crate) fn content_of(&self, id: PhotoId) -> Option<String> {
        self.photos.get(&id).and_then(|p| content_key(p)).map(str::to_string)
    }

    /// Update content index and touch twin photos when `id`'s content changes.
    pub(crate) fn content_moved(&mut self, id: PhotoId, old: Option<String>, new: Option<String>) {
        if old == new {
            return;
        }
        let built = self.index.contents.get().is_some();
        let twins: Vec<PhotoId> =
            [&old, &new].into_iter().flatten().filter_map(|k| self.contents().get(k.as_str())).flatten().copied().filter(|p| *p != id).collect();
        if built {
            self.index.content_changed(id, old.as_deref(), new);
        }
        for p in twins {
            self.touch(p);
        }
    }
}
