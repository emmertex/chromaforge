//! The colour labels Lightroom Classic keeps of folders and collections.
//!
//! A photo's label is a name in the language Lightroom ran in; a folder's is the colour's own key (`yellow`), whatever the
//! language: a row of `AgLibraryFolderLabel` with `folder` (`AgLibraryFolder.id_local`), `label` and `labelType` (`Color`),
//! as seen in a catalog of Lightroom Classic 16 in German. A collection's is the same in `AgLibraryCollectionLabel`, with
//! `collection` (`AgLibraryCollection.id_local`). The tables are missing from older catalogs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use lcc_catalog::folders::folder_has_custom_order;
use lcc_catalog::imports::{ImportRecord, LabelMark};
use lcc_catalog::query::folder_key;
use lcc_catalog::{AlbumId, Catalog, ColorLabel};
use serde::{Deserialize, Serialize};

use crate::lightroom_catalog::{LEFT_OUT_NAMED, Original, Row, id_of, number, original_path, text};

/// The table of the folders' labels.
pub(crate) const FOLDER_LABELS: &str = "AgLibraryFolderLabel";
/// The table of the collections' labels.
pub(crate) const COLLECTION_LABELS: &str = "AgLibraryCollectionLabel";

/// A folder's colour label in a Lightroom catalog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderLabel {
    /// Its `AgLibraryFolder.id_local`.
    pub folder: i64,
    /// The folder, as the paths of the photos in it have it.
    pub path: String,
    pub label: ColorLabel,
}

/// A collection's colour label in a Lightroom catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionLabel {
    /// Its `AgLibraryCollection.id_local`.
    pub collection: i64,
    pub label: ColorLabel,
}

/// The colour that `row` of a label table names: `None` for a row without one, `Err` with what it says for one that is no
/// colour here.
fn color_of(row: &Row) -> Result<Option<ColorLabel>, String> {
    let (label, kind) = (text(row, "label").trim(), text(row, "labelType").trim());
    if label.is_empty() || label.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let shown = |s: &str| s.chars().take(64).collect::<String>();
    // (a table without the column reads as blank)
    if !kind.is_empty() && !kind.eq_ignore_ascii_case("color") {
        return Err(format!("“{}” of the kind “{}”", shown(label), shown(kind)));
    }
    ColorLabel::parse(label).map(Some).ok_or_else(|| format!("“{}”", shown(label)))
}

/// The folder `path_from_root` under `root`, spelled as in the paths of its photos; `None` when it is not to be looked at.
fn folder_path(root: &str, path_from_root: &str, catalog: &Path) -> Option<String> {
    // (resolved as an original in it is, so that both come out alike)
    let (inside, original) = original_path(root, path_from_root, "photo", catalog);
    if matches!(original, Original::Refused(_)) {
        return None;
    }
    let end = inside.rfind(['/', '\\'])?;
    inside.get(..end.max(1)).map(str::to_string)
}

/// The labels in `rows` ([`FOLDER_LABELS`]) of the catalog's `folders` under `root_paths`. A row that names no folder of the
/// catalog is passed over, as Lightroom does; a label that is no colour here is named in `warnings`.
pub(crate) fn folder_labels(
    rows: &[Row],
    folders: &HashMap<i64, Row>,
    root_paths: &HashMap<i64, String>,
    catalog: &Path,
    warnings: &mut Vec<String>,
) -> Vec<FolderLabel> {
    let mut out: BTreeMap<i64, FolderLabel> = BTreeMap::new();
    let mut unknown = 0usize;
    for row in rows {
        let Some((id, folder)) = id_of(row, "folder").and_then(|id| Some((id, folders.get(&id)?))) else { continue };
        let Some(root) = id_of(folder, "rootFolder").and_then(|r| root_paths.get(&r)).filter(|r| !r.is_empty()) else { continue };
        let Some(path) = folder_path(root, text(folder, "pathFromRoot"), catalog) else { continue };
        match color_of(row) {
            Ok(Some(label)) => {
                out.insert(id, FolderLabel { folder: id, path, label });
            }
            Ok(None) => {}
            Err(what) => {
                unknown += 1;
                if unknown <= LEFT_OUT_NAMED {
                    warnings.push(format!("folder {path}: its label {what} is no color label here; the folder is imported without it"));
                }
            }
        }
    }
    if unknown > LEFT_OUT_NAMED {
        warnings.push(format!("{unknown} folders in all have a label that is no color label here"));
    }
    out.into_values().collect()
}

/// Those of `labels` that an import is to set in the library as it is, each folder once: of a folder without a label here,
/// and with `update_existing` of one with another. `import`: the import so far, whose own labels are not set again (the user
/// may have changed one since).
pub(crate) fn to_set<'a>(cat: &Catalog, labels: &'a [FolderLabel], update_existing: bool, import: Option<&ImportRecord>) -> Vec<&'a FolderLabel> {
    let marks = import.into_iter().flat_map(|rec| rec.before.values()).flat_map(|b| &b.labels);
    let mut done: HashSet<String> = marks
        .filter_map(|m| match m {
            LabelMark::Folder { folder, .. } => Some(folder_key(folder)),
            LabelMark::Album { .. } | LabelMark::Name { .. } => None,
        })
        .collect();
    labels
        .iter()
        .filter(|l| folder_has_custom_order(&l.path) && wanted(cat.folder_color_label(&l.path), l.label, update_existing))
        .filter(|l| done.insert(folder_key(&l.path)))
        .collect()
}

/// The labels in `rows` ([`COLLECTION_LABELS`]) of the catalog's `collections`. A row that names none of them is passed over; a
/// label that is no colour here is named in `warnings`.
pub(crate) fn collection_labels(rows: &[Row], collections: &[Row], warnings: &mut Vec<String>) -> Vec<CollectionLabel> {
    let known: HashMap<i64, &Row> = collections.iter().filter_map(|c| Some((id_of(c, "id_local")?, c))).collect();
    let mut out: BTreeMap<i64, CollectionLabel> = BTreeMap::new();
    let mut unknown = 0usize;
    for row in rows {
        let Some((id, collection)) = id_of(row, "collection").and_then(|id| Some((id, known.get(&id)?))) else { continue };
        // (Lightroom's own are not imported)
        if number(collection, "systemOnly") != 0 {
            continue;
        }
        match color_of(row) {
            Ok(Some(label)) => {
                out.insert(id, CollectionLabel { collection: id, label });
            }
            Ok(None) => {}
            Err(what) => {
                unknown += 1;
                if unknown <= LEFT_OUT_NAMED {
                    let name = text(collection, "name");
                    warnings.push(format!("collection “{name}”: its label {what} is no color label here; the collection is imported without it"));
                }
            }
        }
    }
    if unknown > LEFT_OUT_NAMED {
        warnings.push(format!("{unknown} collections in all have a label that is no color label here"));
    }
    out.into_values().collect()
}

/// Whether an import is to set `label` on `album`, which was there, as the library is now. `marked`: those whose label
/// the import has set so far, which it does not set again (the user may have changed one since).
pub(crate) fn album_to_set(cat: &Catalog, album: AlbumId, label: ColorLabel, update_existing: bool, marked: &HashSet<AlbumId>) -> bool {
    !marked.contains(&album) && cat.album(album).is_some_and(|a| !a.quick && wanted(a.label, label, update_existing))
}

/// Whether an import puts `label` where `now` is.
pub(crate) fn wanted(now: Option<ColorLabel>, label: ColorLabel, update_existing: bool) -> bool {
    now.is_none_or(|now| update_existing && now != label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lightroom_fixture::{Field, Table, catalog_with, text};

    const COLUMNS: &str = "id_local INTEGER PRIMARY KEY, folder INTEGER, label, labelType";

    /// Folder 1 is `Photos/`, 2 the root folder itself, 3 `Photos/Empty/`, 4 in a root that isn't there.
    fn with_labels(root: &Path, labels: &[(Field, &str, &str)]) -> std::path::PathBuf {
        catalog_with(root, "labels", 1, |tables| {
            let folders = tables.iter_mut().find(|t| t.name == "AgLibraryFolder").unwrap();
            for (id, path, of) in [(2, "", 1), (3, "Photos/Empty/", 1), (4, "Gone/", 9)] {
                folders.rows.push(vec![Field::Integer(id), Field::Text(format!("folder-{id}")), text(path), Field::Integer(of)]);
            }
            let rows = labels.iter().zip(1..).map(|((folder, label, kind), id)| vec![Field::Integer(id), folder.clone(), text(label), text(kind)]);
            tables.push(Table { name: FOLDER_LABELS, columns: COLUMNS, rows: rows.collect() });
        })
    }

    #[test]
    fn a_label_that_cannot_be_read_is_passed_over_and_an_unknown_one_is_named() {
        let root = lcc_testkit::TempDir::new("lcc-folder-labels");
        let lr = with_labels(
            &root,
            &[
                (Field::Integer(1), "yellow", "Color"),
                (Field::Integer(2), "orange", "Color"),
                (Field::Integer(3), "red", "Star"),
                (Field::Integer(4), "red", "Color"),
                (Field::Integer(77), "red", "Color"),
                (Field::Null, "red", "Color"),
                (Field::Integer(3), "", "Color"),
            ],
        );
        let data = crate::lightroom_catalog::read(&lr).unwrap();
        let photos = root.join("originals-labels").join("Photos");
        assert_eq!(data.folder_labels.len(), 1, "{:?}", data.folder_labels);
        assert_eq!((Path::new(&data.folder_labels[0].path), data.folder_labels[0].label), (photos.as_path(), ColorLabel::Yellow));
        let said: Vec<&String> = data.warnings.iter().filter(|w| w.contains("color label")).collect();
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[0].contains("“orange”") && said[1].contains("“red” of the kind “Star”"), "{said:?}");
    }

    #[test]
    fn a_collection_gets_its_label_and_one_that_cannot_be_read_does_not_stop_the_import() {
        let root = lcc_testkit::TempDir::new("lcc-collection-labels");
        let lr = catalog_with(&root, "collections", 1, |tables| {
            let of = [(Field::Integer(1), "purple", "Color"), (Field::Integer(2), "orange", "Color"), (Field::Integer(9), "red", "Color")];
            let rows = of.into_iter().chain([(Field::Null, "red", "Color"), (Field::Text("x".into()), "", "")]).zip(1..);
            let rows = rows.map(|((id, label, kind), n)| vec![Field::Integer(n), id, text(label), text(kind)]).collect();
            tables.push(Table { name: COLLECTION_LABELS, columns: "id_local INTEGER PRIMARY KEY, collection, label, labelType", rows });
        });
        let mut s = crate::Session::new().with_fs();
        s.open_library(root.join("lib"), false).unwrap();
        let done = s.execute("library.importLightroom", &serde_json::json!({"path": lr.to_string_lossy()})).unwrap();
        let label = |name: &str| s.catalog.albums().find(|a| a.name == name).unwrap().label;
        assert_eq!((label("Set"), label("Trip")), (Some(ColorLabel::Purple), None));
        let said = done.to_string();
        assert!(said.contains("collection “Trip”: its label “orange” is no color label here"), "{said}");
        assert!(!said.contains("not read"), "{said}");
    }

    #[test]
    fn many_unknown_labels_are_named_up_to_a_limit_then_counted() {
        let folders: HashMap<i64, Row> =
            (1..=30).map(|n| (n, serde_json::from_value(serde_json::json!({"rootFolder": 1, "pathFromRoot": format!("{n}/")})).unwrap())).collect();
        let rows: Vec<Row> = (1..=30)
            .map(|n| serde_json::from_value(serde_json::json!({"folder": n, "label": "é".repeat(500), "labelType": "Color"})).unwrap())
            .collect();
        let root = std::env::temp_dir().to_string_lossy().into_owned();
        let mut warnings = Vec::new();
        assert!(folder_labels(&rows, &folders, &HashMap::from([(1, root)]), &std::env::temp_dir().join("a.lrcat"), &mut warnings).is_empty());
        assert_eq!(warnings.len(), LEFT_OUT_NAMED + 1);
        assert!(warnings.last().unwrap().starts_with("30 folders"));
    }

    /// Through the command, into a library on disk: the folders as the Folders panel lists them, after it was closed too.
    #[test]
    fn the_folders_panel_shows_the_labels_also_of_a_folder_that_holds_only_folders() {
        let root = lcc_testkit::TempDir::new("lcc-folder-labels-shown");
        let lr = with_labels(&root, &[(Field::Integer(1), "yellow", "Color"), (Field::Integer(2), "purple", "Color")]);
        let open = || {
            let mut s = crate::Session::new().with_fs();
            s.open_library(root.join("lib"), false).unwrap();
            s
        };
        let mut s = open();
        s.execute("library.importLightroom", &serde_json::json!({"path": lr.to_string_lossy()})).unwrap();
        s.persist().unwrap();
        let shown = |s: &crate::Session| {
            fn walk(nodes: &[lcc_catalog::folders::FolderNode], out: &mut Vec<(String, usize, ColorLabel)>) {
                for n in nodes {
                    out.extend(n.label.map(|l| (n.name.clone(), n.own, l)));
                    walk(&n.children, out);
                }
            }
            let mut out = Vec::new();
            walk(&s.catalog.folder_tree(), &mut out);
            out
        };
        let want = vec![("originals-labels".to_string(), 0, ColorLabel::Purple), ("Photos".to_string(), 1, ColorLabel::Yellow)];
        assert_eq!(shown(&s), want);
        drop(s);
        assert_eq!(shown(&open()), want, "opened again");
    }
}
