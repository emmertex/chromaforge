//! What a command whose meaning depends on the source shown does for each kind of source, and for several sources
//! shown together (a union, [`crate::Session::union`]).
//!
//! [`rule`] is the one place the answer is written: Remove from Collection, Delete Photo and Remove from Catalog (the
//! commands and their menu items' `enabled()`) and the Delete key ask it through [`decide`], and `library.sourceRules`
//! lists it (rendered in `docs/source-rules.md`). The row commands (Delete Collection, Rename, Remove Folder) and Add
//! to Collection never act on the sources shown: their rows record that. For several
//! sources the most restrictive one wins: the first source, in the order they were chosen, that refuses a command
//! refuses it for all of them, with its own reason; when every source allows it, it runs on each.

use lcc_catalog::{AlbumId, Filter, PhotoId};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{LibrarySource, Session, UnionMember};

/// A command whose meaning can depend on the source shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceAction {
    /// Remove from Collection without naming one (`album.removePhotos` with no `id`).
    RemoveFromCollection,
    /// The Delete key in the Library: takes the photos out of the collection shown, or deletes them.
    DeleteKey,
    /// Photo ▸ Delete Photo (`photo.delete`): to Recently Deleted.
    Delete,
    /// Remove from Catalog (`photo.removeFromCatalog`).
    RemoveFromCatalog,
    /// Delete Collection, Rename, Delete / Remove Folder from a sidebar row (`album.delete`, `album.rename`,
    /// `library.removeFolder`).
    RowCommands,
    /// Add to Collection (`album.addPhotos`, the B key's target collection).
    AddToCollection,
}

impl SourceAction {
    pub const ALL: [SourceAction; 6] = [
        SourceAction::RemoveFromCollection,
        SourceAction::DeleteKey,
        SourceAction::Delete,
        SourceAction::RemoveFromCatalog,
        SourceAction::RowCommands,
        SourceAction::AddToCollection,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SourceAction::RemoveFromCollection => "Remove from Collection",
            SourceAction::DeleteKey => "Delete key",
            SourceAction::Delete => "Delete Photo",
            SourceAction::RemoveFromCatalog => "Remove from Catalog",
            SourceAction::RowCommands => "Delete Collection, Rename, Delete / Remove Folder",
            SourceAction::AddToCollection => "Add to Collection",
        }
    }
}

/// A source as the rules tell them apart: a collection's kind matters, a folder's path doesn't.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceKind {
    Collection,
    SmartCollection,
    CollectionSet,
    /// A folder of the library (`libraryFolder`).
    Folder,
    /// A folder on disk (Browse).
    BrowsedFolder,
    AllPhotos,
    RecentlyAdded,
    Picks,
    PreviousImport,
    PreviousExport,
    QuickCollection,
    RecentlyDeleted,
    Missing,
    OnThisDay,
}

impl SourceKind {
    pub const ALL: [SourceKind; 14] = [
        SourceKind::Collection,
        SourceKind::SmartCollection,
        SourceKind::CollectionSet,
        SourceKind::Folder,
        SourceKind::BrowsedFolder,
        SourceKind::AllPhotos,
        SourceKind::RecentlyAdded,
        SourceKind::Picks,
        SourceKind::PreviousImport,
        SourceKind::PreviousExport,
        SourceKind::QuickCollection,
        SourceKind::RecentlyDeleted,
        SourceKind::Missing,
        SourceKind::OnThisDay,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SourceKind::Collection => "Collection",
            SourceKind::SmartCollection => "Smart collection",
            SourceKind::CollectionSet => "Collection set",
            SourceKind::Folder => "Folder",
            SourceKind::BrowsedFolder => "Browsed folder",
            SourceKind::AllPhotos => "All Photographs",
            SourceKind::RecentlyAdded => "Recently Added",
            SourceKind::Picks => "Picks",
            SourceKind::PreviousImport => "Previous Import",
            SourceKind::PreviousExport => "Previous Export",
            SourceKind::QuickCollection => "Quick Collection",
            SourceKind::RecentlyDeleted => "Recently Deleted",
            SourceKind::Missing => "Missing Photos",
            SourceKind::OnThisDay => "On This Day",
        }
    }

    /// Whether this kind can be shown with others (the rest are always shown alone): the source's own answer
    /// ([`LibrarySource::joins_union`]), so the two can't drift apart.
    pub fn joins_union(self) -> bool {
        let source = match self {
            SourceKind::Collection | SourceKind::SmartCollection | SourceKind::CollectionSet => LibrarySource::Album(AlbumId(0)),
            SourceKind::Folder => LibrarySource::LibraryFolder,
            SourceKind::BrowsedFolder => LibrarySource::Folder,
            SourceKind::AllPhotos => LibrarySource::All,
            SourceKind::RecentlyAdded => LibrarySource::RecentlyAdded,
            SourceKind::Picks => LibrarySource::Picks,
            SourceKind::PreviousImport => LibrarySource::PreviousImport,
            SourceKind::PreviousExport => LibrarySource::PreviousExport,
            SourceKind::QuickCollection => LibrarySource::QuickCollection,
            SourceKind::RecentlyDeleted => LibrarySource::RecentlyDeleted,
            SourceKind::Missing => LibrarySource::Missing,
            SourceKind::OnThisDay => LibrarySource::Memories,
        };
        source.joins_union()
    }
}

/// The kind of `source`; `None` for a collection the catalog doesn't hold (any more).
pub fn kind_of(s: &Session, source: LibrarySource) -> Option<SourceKind> {
    Some(match source {
        LibrarySource::Album(a) => {
            let al = s.catalog.album(a)?;
            if al.folder {
                SourceKind::CollectionSet
            } else if al.is_smart() {
                SourceKind::SmartCollection
            } else {
                SourceKind::Collection
            }
        }
        LibrarySource::LibraryFolder => SourceKind::Folder,
        LibrarySource::Folder => SourceKind::BrowsedFolder,
        LibrarySource::All => SourceKind::AllPhotos,
        LibrarySource::RecentlyAdded => SourceKind::RecentlyAdded,
        LibrarySource::Picks => SourceKind::Picks,
        LibrarySource::PreviousImport => SourceKind::PreviousImport,
        LibrarySource::PreviousExport => SourceKind::PreviousExport,
        LibrarySource::QuickCollection => SourceKind::QuickCollection,
        LibrarySource::RecentlyDeleted => SourceKind::RecentlyDeleted,
        LibrarySource::Missing => SourceKind::Missing,
        LibrarySource::Memories => SourceKind::OnThisDay,
    })
}

/// Why Remove from Collection without an `id` is refused on a source that isn't a collection.
pub const NO_ALBUM: &str = "no album: pass `id` or show an album";
/// ... on a smart collection.
pub const SMART: &str = "smart collections update automatically: change their rules";
/// ... on a collection set.
pub const SET: &str = "collection folders don't hold photos";
/// ... on a collection the catalog no longer holds.
pub const GONE: &str = "no such collection";

/// What one source does for one command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// The command acts on this source itself (Remove from Collection takes the photos out of it).
    ThisSource,
    /// The command acts on the photos, whatever the source (Delete Photo, Remove from Catalog).
    Photos,
    /// The Delete key deletes the photos from the library here (to Recently Deleted).
    DeleteFromLibrary,
    /// The Delete key does nothing here, quietly (a collection set holds no photos of its own).
    Nothing,
    /// Refused, with the reason.
    Refused(&'static str),
    /// The command acts on the sidebar row it was chosen from, never on the sources shown.
    RowClicked,
    /// The command acts on the collection it names (or the target collection), never on the sources shown.
    NamedCollection,
}

impl Rule {
    fn describe(self) -> String {
        match self {
            Rule::ThisSource => "acts on this source".into(),
            Rule::Photos => "acts on the selected photos".into(),
            Rule::DeleteFromLibrary => "deletes the photos (to Recently Deleted)".into(),
            Rule::Nothing => "does nothing".into(),
            Rule::Refused(why) => format!("refused: {why}"),
            Rule::RowClicked => "acts on the row clicked".into(),
            Rule::NamedCollection => "acts on the named or target collection".into(),
        }
    }
}

/// The rule: what a source of `kind` does for `action`. Every kind answers for every action (no catch-all arm), so a
/// new kind of source has to say what it allows.
pub fn rule(kind: SourceKind, action: SourceAction) -> Rule {
    use SourceKind as K;
    match action {
        SourceAction::RemoveFromCollection => match kind {
            K::Collection => Rule::ThisSource,
            K::SmartCollection => Rule::Refused(SMART),
            K::CollectionSet => Rule::Refused(SET),
            K::Folder
            | K::BrowsedFolder
            | K::AllPhotos
            | K::RecentlyAdded
            | K::Picks
            | K::PreviousImport
            | K::PreviousExport
            | K::QuickCollection
            | K::RecentlyDeleted
            | K::Missing
            | K::OnThisDay => Rule::Refused(NO_ALBUM),
        },
        SourceAction::DeleteKey => match kind {
            K::Collection => Rule::ThisSource,
            K::SmartCollection => Rule::Refused(SMART),
            K::CollectionSet => Rule::Nothing,
            K::Folder
            | K::BrowsedFolder
            | K::AllPhotos
            | K::RecentlyAdded
            | K::Picks
            | K::PreviousImport
            | K::PreviousExport
            | K::QuickCollection
            | K::RecentlyDeleted
            | K::Missing
            | K::OnThisDay => Rule::DeleteFromLibrary,
        },
        SourceAction::Delete | SourceAction::RemoveFromCatalog => match kind {
            K::Collection
            | K::SmartCollection
            | K::CollectionSet
            | K::Folder
            | K::BrowsedFolder
            | K::AllPhotos
            | K::RecentlyAdded
            | K::Picks
            | K::PreviousImport
            | K::PreviousExport
            | K::QuickCollection
            | K::RecentlyDeleted
            | K::Missing
            | K::OnThisDay => Rule::Photos,
        },
        SourceAction::RowCommands => match kind {
            K::Collection
            | K::SmartCollection
            | K::CollectionSet
            | K::Folder
            | K::BrowsedFolder
            | K::AllPhotos
            | K::RecentlyAdded
            | K::Picks
            | K::PreviousImport
            | K::PreviousExport
            | K::QuickCollection
            | K::RecentlyDeleted
            | K::Missing
            | K::OnThisDay => Rule::RowClicked,
        },
        SourceAction::AddToCollection => match kind {
            K::Collection
            | K::SmartCollection
            | K::CollectionSet
            | K::Folder
            | K::BrowsedFolder
            | K::AllPhotos
            | K::RecentlyAdded
            | K::Picks
            | K::PreviousImport
            | K::PreviousExport
            | K::QuickCollection
            | K::RecentlyDeleted
            | K::Missing
            | K::OnThisDay => Rule::NamedCollection,
        },
    }
}

/// What several sources shown together do, from their rules (in words, for the table).
fn union_rule(action: SourceAction) -> &'static str {
    match action {
        SourceAction::RemoveFromCollection => {
            "runs on every collection shown, in one undo step, when each source allows it; otherwise refused with the reason of the first source that refuses"
        }
        SourceAction::DeleteKey => {
            "deletes the photos when no collection, smart collection or collection set is shown; otherwise does what Remove from Collection does on them"
        }
        SourceAction::Delete | SourceAction::RemoveFromCatalog => {
            "acts on the selected photos as for one source; the result lists the sources shown that held them"
        }
        SourceAction::RowCommands => {
            "acts on the row clicked only; Remove Folder's dialog and Delete Collection's hover say the other sources shown stay"
        }
        SourceAction::AddToCollection => "never uses the sources shown",
    }
}

/// The whole table, for `library.sourceRules` and `docs/source-rules.md`.
pub fn table() -> Value {
    let actions: Vec<Value> = SourceAction::ALL
        .iter()
        .map(|a| {
            let kinds: Vec<Value> = SourceKind::ALL
                .iter()
                .map(|k| {
                    let r = rule(*k, *a);
                    let mut v = json!({"kind": k, "label": k.label(), "rule": r.describe()});
                    if let Rule::Refused(why) = r {
                        v["refused"] = json!(why);
                    }
                    v
                })
                .collect();
            json!({"action": a, "label": a.label(), "severalSources": union_rule(*a), "kinds": kinds})
        })
        .collect();
    json!({"actions": actions})
}

/// The table as Markdown, as `docs/source-rules.md` holds it between its markers.
pub fn table_markdown() -> String {
    let mut out = String::new();
    for a in SourceAction::ALL {
        out.push_str(&format!("### {}\n\nSeveral sources: {}.\n\n| Source | What it does |\n|---|---|\n", a.label(), union_rule(a)));
        for k in SourceKind::ALL {
            let shown_alone = if k.joins_union() { "" } else { " (always shown alone)" };
            out.push_str(&format!("| {}{} | {} |\n", k.label(), shown_alone, rule(k, a).describe()));
        }
        out.push('\n');
    }
    out
}

/// The sources shown: the union's members, or the one source as a member.
pub(crate) fn shown_members(s: &Session) -> Vec<UnionMember> {
    if let Some(m) = s.union() {
        return m.to_vec();
    }
    vec![match s.source {
        LibrarySource::LibraryFolder => UnionMember::folder(s.library_folder.as_deref().unwrap_or("."), s.folder_subfolders),
        other => UnionMember::new(other),
    }]
}

/// What the sources shown say for `action`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Run on these collections (Remove from Collection, the Delete key in collections).
    Collections(Vec<AlbumId>),
    /// Act on the photos (Delete Photo, Remove from Catalog, the Delete key outside collections).
    Photos,
    /// Do nothing, quietly.
    Nothing,
    /// Refused: the reason (named after its source when several are shown).
    Refused(String),
}

/// The sources shown, asked about `action`: one source answers with its rule; several with the first refusal among
/// them, else what they share.
pub fn decide(s: &Session, action: SourceAction) -> Decision {
    let members = shown_members(s);
    let several = members.len() > 1;
    let refusal = |m: &UnionMember, why: &str| {
        if several { Decision::Refused(format!("“{}”: {why}", member_label(s, m))) } else { Decision::Refused(why.to_string()) }
    };
    let effective = match action {
        // the Delete key deletes when nothing shown is a collection of any kind, else it removes from collections
        SourceAction::DeleteKey => {
            let rules: Vec<(Option<SourceKind>, &UnionMember)> = members.iter().map(|m| (kind_of(s, m.source), m)).collect();
            let all_delete = rules.iter().all(|(k, _)| k.is_some_and(|k| rule(k, SourceAction::DeleteKey) == Rule::DeleteFromLibrary));
            if all_delete {
                return Decision::Photos;
            }
            if !several {
                return match rules.first().and_then(|(k, _)| *k).map(|k| rule(k, SourceAction::DeleteKey)) {
                    Some(Rule::Nothing) => Decision::Nothing,
                    Some(Rule::Refused(why)) => Decision::Refused(why.into()),
                    Some(_) => match members.first().map(|m| m.source) {
                        Some(LibrarySource::Album(a)) => Decision::Collections(vec![a]),
                        _ => Decision::Photos,
                    },
                    // a collection gone (until the view catches up): the key deletes, as it did
                    None => Decision::Photos,
                };
            }
            SourceAction::RemoveFromCollection
        }
        a => a,
    };
    let mut albums = Vec::new();
    for m in &members {
        let Some(kind) = kind_of(s, m.source) else {
            // a collection gone: nothing to remove from; commands on the selected photos don't need it
            if effective == SourceAction::RemoveFromCollection {
                return refusal(m, GONE);
            }
            continue;
        };
        match rule(kind, effective) {
            Rule::Refused(why) => return refusal(m, why),
            Rule::ThisSource => {
                if let LibrarySource::Album(a) = m.source {
                    albums.push(a);
                }
            }
            Rule::Nothing => return Decision::Nothing,
            Rule::Photos | Rule::DeleteFromLibrary | Rule::RowClicked | Rule::NamedCollection => {}
        }
    }
    if albums.is_empty() { Decision::Photos } else { Decision::Collections(albums) }
}

/// A source's name as the sidebar shows it: the collection's name, the folder's last part, the Catalog source's.
pub(crate) fn member_label(s: &Session, m: &UnionMember) -> String {
    match (m.source, m.folder.as_deref()) {
        (LibrarySource::LibraryFolder, Some(f)) => {
            let f = f.trim_end_matches(['/', '\\']);
            f.rsplit(['/', '\\']).next().filter(|x| !x.is_empty()).unwrap_or(f).to_string()
        }
        (src, _) => src.label(&s.catalog),
    }
}

/// For several sources shown: which of them hold each of `ids`, as `[{…the source's library.source params, name, photos}]` (a photo in
/// two sources counts in both; sources holding none are left out). Asked before the photos change, since afterwards
/// they no longer match. `None` for one source.
pub(crate) fn holders(s: &Session, ids: &[PhotoId]) -> Option<Value> {
    let members = s.union()?;
    if ids.is_empty() {
        return Some(json!([]));
    }
    let mut out = Vec::new();
    for m in members {
        let f = Filter { any_of: vec![s.union_term(m)], only: ids.to_vec(), ..Default::default() };
        let n = s.catalog.count(&f);
        if n > 0 {
            let mut v = m.params();
            v["name"] = json!(member_label(s, m));
            v["photos"] = json!(n);
            out.push(v);
        }
    }
    Some(Value::Array(out))
}

/// The collection shown, when one is shown alone; `None` for any other source and for several shown together (then
/// no one collection is "the active collection" of the view: dialogs that prefill one leave it empty).
pub fn collection_shown_alone(s: &Session) -> Option<AlbumId> {
    match s.source {
        LibrarySource::Album(a) if s.union().is_none() => Some(a),
        _ => None,
    }
}
