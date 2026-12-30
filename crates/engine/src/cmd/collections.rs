//! Collection export / import: a collection, smart collection or collection set (with what is
//! inside it) written as a small JSON definition, and read back into this or another library.
//! Photos are matched by file path, else by file name and capture time.

use lcc_catalog::{Album, AlbumId, Filter, Op, PhotoId, Source};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::{Result, Session};

/// The format tag of a definition file.
const FORMAT: &str = "collection-definition";
/// Limits (hostile files stay bounded).
const MAX_DEPTH: usize = 16;
const MAX_ALBUMS: usize = 10_000;
const MAX_PHOTOS: usize = 1_000_000;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct PhotoRef {
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    file_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    captured: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Def {
    name: String,
    /// "set" (holds collections), "smart" (rules) or "collection" (photos).
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    rules: Option<Filter>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    photos: Vec<PhotoRef>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    children: Vec<Def>,
    /// The set holds collections deeper than a definition goes; they are not in it.
    #[serde(skip)]
    cut: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct File {
    format: String,
    version: u32,
    collections: Vec<Def>,
}

fn def_of(s: &Session, id: AlbumId, depth: usize) -> Option<Def> {
    let a = s.catalog.album(id)?;
    let mut d = Def { name: a.name.clone(), ..Default::default() };
    if a.folder {
        d.kind = "set".into();
        if depth < MAX_DEPTH {
            let kids: Vec<AlbumId> = s.catalog.albums().filter(|c| c.parent == Some(id)).map(|c| c.id).collect();
            d.children = kids.into_iter().filter_map(|k| def_of(s, k, depth + 1)).collect();
        } else {
            d.cut = s.catalog.albums().any(|c| c.parent == Some(id));
        }
    } else if let Some(rules) = &a.smart {
        d.kind = "smart".into();
        d.rules = Some((**rules).clone());
    } else {
        d.kind = "collection".into();
        d.photos = a
            .photos
            .iter()
            .filter_map(|p| s.catalog.photo(*p))
            .map(|p| PhotoRef {
                path: match &p.source {
                    Source::File { path } => Some(path.clone()),
                    Source::Demo { .. } => None,
                },
                file_name: p.file_name.clone(),
                captured: p.captured.clone(),
            })
            .collect();
    }
    Some(d)
}

/// Why importing `d` would leave something of it out, if it would.
fn left_out(d: &Def, albums: &mut usize, max_albums: usize, max_photos: usize) -> Option<String> {
    *albums = albums.saturating_add(1);
    if *albums > max_albums {
        return Some(format!("it holds more than {max_albums} collections, the most one definition can bring back"));
    }
    if d.cut {
        return Some(format!("“{}” has collections nested more than {MAX_DEPTH} sets deep, which a definition can't hold", d.name));
    }
    if d.photos.len() > max_photos {
        return Some(format!("“{}” holds {} photos, and a definition can bring back at most {max_photos} per collection", d.name, d.photos.len()));
    }
    d.children.iter().find_map(|c| left_out(c, albums, max_albums, max_photos))
}

/// The definition file's text, refused when the import would not take all of it back: `limit` is the largest file read
/// ([`crate::memory::own_file_limit`]).
fn definition_text(file: &File, limit: u64) -> std::result::Result<String, String> {
    let mut albums = 0;
    if let Some(why) = file.collections.iter().find_map(|d| left_out(d, &mut albums, MAX_ALBUMS, MAX_PHOTOS)) {
        return Err(format!("not exported: {why}; export smaller collections"));
    }
    let text = serde_json::to_string_pretty(file).map_err(|e| e.to_string())?;
    if text.len() as u64 > limit {
        return Err(format!(
            "not exported: the definition would be {} MB, more than the {} MB that can be imported here; export smaller collections",
            (text.len() as u64 >> 20) + 1,
            limit >> 20
        ));
    }
    Ok(text)
}

fn export(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "album.exportDefinition";
    let id = p.get("id").and_then(Value::as_u64).map(AlbumId).ok_or_else(|| bad(c, "missing id"))?;
    let d = def_of(s, id, 0).ok_or_else(|| bad(c, format!("no collection {}", id.0)))?;
    let file = File { format: FORMAT.into(), version: 1, collections: vec![d] };
    let text = definition_text(&file, crate::memory::own_file_limit()).map_err(|e| bad(c, e))?;
    match str_param(p, "path").filter(|x| !x.is_empty()) {
        Some(path) => {
            std::fs::write(path, &text).map_err(|e| bad(c, format!("{path}: {e}")))?;
            Ok(json!({"path": path}))
        }
        // (through the text, so numbers read as they do in the file)
        None => serde_json::from_str(&text).map_err(|e| bad(c, e.to_string())),
    }
}

struct Importer<'a> {
    s: &'a Session,
    ops: Vec<Op>,
    next: u64,
    created: usize,
    matched: usize,
    unmatched: usize,
}

impl Importer<'_> {
    fn find(&self, r: &PhotoRef) -> Option<PhotoId> {
        let photos = || self.s.catalog.photos().filter(|p| !p.deleted);
        if let Some(path) = &r.path
            && let Some(p) = photos().find(|p| matches!(&p.source, Source::File { path: q } if q == path))
        {
            return Some(p.id);
        }
        // by name and capture time (the same file elsewhere), name alone only when it's unique
        let named: Vec<&std::sync::Arc<lcc_catalog::Photo>> = photos().filter(|p| p.file_name.eq_ignore_ascii_case(&r.file_name)).take(64).collect();
        if let Some(cap) = &r.captured
            && let Some(p) = named.iter().find(|p| p.captured.as_deref() == Some(cap.as_str()))
        {
            return Some(p.id);
        }
        named.first().filter(|_| named.len() == 1 && r.captured.is_none()).map(|p| p.id)
    }

    fn add(&mut self, d: &Def, parent: Option<AlbumId>, depth: usize) -> std::result::Result<(), String> {
        if depth > MAX_DEPTH || self.created >= MAX_ALBUMS {
            return Ok(());
        }
        let name = d.name.trim();
        let name = if name.is_empty() { "Imported Collection" } else { name };
        let id = AlbumId(self.next);
        self.next += 1;
        self.created += 1;
        let mut album = Album { parent, ..Album::new(id, name) };
        match d.kind.as_str() {
            "set" => album.folder = true,
            "smart" => {
                let rules = d.rules.clone().ok_or_else(|| format!("“{name}”: a smart collection without rules"))?;
                // the sources of a view of several are the view's, never a rule's
                if !rules.any_of.is_empty() {
                    return Err(format!("“{name}”: a smart collection's rules can't hold anyOf"));
                }
                album.smart = Some(Box::new(rules));
            }
            _ => {
                for r in d.photos.iter().take(MAX_PHOTOS) {
                    match self.find(r) {
                        Some(pid) if !album.photos.contains(&pid) => {
                            album.photos.push(pid);
                            self.matched += 1;
                        }
                        Some(_) => {}
                        None => self.unmatched += 1,
                    }
                }
                album.cover = album.photos.first().copied();
            }
        }
        let is_set = album.folder;
        self.ops.push(Op::AddAlbum { album });
        if is_set {
            for c in &d.children {
                self.add(c, Some(id), depth + 1)?;
            }
        }
        Ok(())
    }
}

fn import(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "album.importDefinition";
    let text = match (str_param(p, "path").filter(|x| !x.is_empty()), p.get("definition")) {
        (Some(path), _) => {
            let len = std::fs::metadata(path).map_err(|e| bad(c, format!("{path}: {e}")))?.len();
            let limit = crate::memory::own_file_limit();
            if len > limit {
                return Err(bad(c, format!("{path} is {} MB, more than the {} MB this computer can import", len >> 20, limit >> 20)));
            }
            std::fs::read_to_string(path).map_err(|e| bad(c, format!("{path}: {e}")))?
        }
        (None, Some(v)) => v.to_string(),
        (None, None) => return Err(bad(c, "give path or definition")),
    };
    let file: File = serde_json::from_str(&text).map_err(|e| bad(c, format!("not a collection definition: {e}")))?;
    if file.format != FORMAT {
        return Err(bad(c, format!("not a collection definition (format `{}`)", file.format)));
    }
    let parent = p.get("parent").and_then(Value::as_u64).map(AlbumId);
    if let Some(pa) = parent
        && !s.catalog.album(pa).is_some_and(|a| a.folder)
    {
        return Err(bad(c, "parent must be a collection set"));
    }
    let first = s.catalog.alloc_album_id().0;
    let mut im = Importer { s, ops: Vec::new(), next: first, created: 0, matched: 0, unmatched: 0 };
    for d in file.collections.iter().take(MAX_ALBUMS) {
        im.add(d, parent, 0).map_err(|e| bad(c, e))?;
    }
    let (ops, created, matched, unmatched) = (im.ops, im.created, im.matched, im.unmatched);
    if ops.is_empty() {
        return Err(bad(c, "the definition holds no collection"));
    }
    // later ids must not collide with the ones used here
    for _ in 1..created {
        s.catalog.alloc_album_id();
    }
    s.commit("Import Collection", Op::Batch { ops })?;
    // the file's first collection or set, with all inside it
    super::library::show_made(s, p, AlbumId(first), false)?;
    Ok(json!({"created": created, "photos": matched, "unmatched": unmatched, "id": first}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "album.exportDefinition",
            "Export Collection Definition",
            [],
            None,
            "{id, path?}: a collection, smart collection or collection set (with everything inside) as JSON: written to `path`, else returned",
            always,
            export
        ),
        cmd!(
            "album.importDefinition",
            "Import Collection Definition",
            [],
            None,
            "{path | definition, parent?: set id, show?: bool (show the first one, default false)}: recreate collections from a definition; photos are matched by path, else by file name and capture time; one undo step → {created, photos, unmatched, id}",
            always,
            import
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sixteen sets inside one another export whole; one more is refused instead of being left out.
    #[test]
    fn sets_nested_past_what_a_definition_holds_are_refused() {
        let mut s = Session::new();
        let mut parent: Option<AlbumId> = None;
        let mut top = 0;
        for depth in 0..=MAX_DEPTH {
            let id = s.catalog.alloc_album_id();
            let album = Album { parent, folder: true, ..Album::new(id, format!("set {depth}")) };
            s.commit("Add", Op::AddAlbum { album }).unwrap();
            if depth == 0 {
                top = id.0;
            }
            parent = Some(id);
        }
        assert!(export(&mut s, &json!({"id": top})).is_ok());
        let id = s.catalog.alloc_album_id();
        s.commit("Add", Op::AddAlbum { album: Album { parent, folder: true, ..Album::new(id, "one too deep") } }).unwrap();
        let err = export(&mut s, &json!({"id": top})).unwrap_err().to_string();
        assert!(err.contains("nested more than 16"), "{err}");
    }

    fn of(name: &str, photos: usize, children: Vec<Def>) -> Def {
        let photos = vec![PhotoRef { file_name: "a.jpg".into(), ..Default::default() }; photos];
        Def { name: name.into(), kind: "collection".into(), photos, children, ..Default::default() }
    }

    fn out(d: &Def, max_albums: usize, max_photos: usize) -> Option<String> {
        left_out(d, &mut 0, max_albums, max_photos)
    }

    #[test]
    fn what_an_import_would_leave_out_is_found_at_its_limits() {
        let one = of("Picks", 3, Vec::new());
        assert_eq!(out(&one, 1, 3), None);
        assert!(out(&one, 1, 2).unwrap().contains("“Picks” holds 3 photos"));
        assert!(out(&one, 0, 3).is_some());

        // the set and both children count; a child over the photo limit is found
        let set = of("Set", 0, vec![of("A", 1, Vec::new()), of("B", 2, Vec::new())]);
        assert_eq!(out(&set, 3, 2), None);
        assert!(out(&set, 2, 2).unwrap().contains("more than 2 collections"));
        assert!(out(&set, 3, 1).unwrap().contains("“B”"));

        // a set cut off at the depth a definition holds is found however deep it sits
        let deep = of("Top", 0, vec![Def { cut: true, ..of("Deep", 0, Vec::new()) }]);
        assert!(out(&deep, 10, 10).unwrap().contains("“Deep” has collections nested"));
    }

    #[test]
    fn a_definition_larger_than_can_be_imported_is_not_written() {
        let file = File { format: FORMAT.into(), version: 1, collections: vec![of("Picks", 5, Vec::new())] };
        let len = definition_text(&file, u64::MAX).unwrap().len() as u64;
        assert!(definition_text(&file, len).is_ok());
        assert!(definition_text(&file, len - 1).unwrap_err().contains("not exported"));
    }
}
