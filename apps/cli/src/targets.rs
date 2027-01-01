//! Which photos a subcommand (`cull`, `quality-scan`) was asked to act on. There is one way of saying it per run:
//! two that disagree are refused, never settled silently, since the commands write to the photos they pick.

/// A `--scope` value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Scope {
    Selection,
    View,
    Folder,
    Collection,
    Catalog,
}

impl Scope {
    fn parse(v: &str) -> Option<Scope> {
        Some(match v {
            // (the engine's commands spell it both ways)
            "selection" | "selected" => Scope::Selection,
            "view" => Scope::View,
            "folder" => Scope::Folder,
            "collection" | "album" => Scope::Collection,
            "catalog" => Scope::Catalog,
            _ => return None,
        })
    }
}

/// The photos asked for.
#[derive(Debug, PartialEq)]
pub(crate) enum Which {
    /// Nothing was said: the subcommand's own default.
    Unsaid,
    Ids(Vec<u64>),
    /// A folder on disk, absolute.
    Folder(String),
    /// A collection, with `--scope collection` implied.
    Collection(u64),
    /// `--scope` alone.
    Scope(Scope),
}

/// The target options as they are read.
#[derive(Default)]
pub(crate) struct Targets {
    folder: Option<String>,
    scope: Option<Scope>,
    ids: Option<Vec<u64>>,
    collection: Option<u64>,
}

fn once<T: PartialEq>(slot: &mut Option<T>, value: T, what: &str) -> Result<(), String> {
    if slot.as_ref().is_some_and(|old| *old != value) {
        return Err(format!("{what} is given twice, with different values"));
    }
    *slot = Some(value);
    Ok(())
}

impl Targets {
    /// The positional FOLDER. Catalog paths are absolute, so it is made absolute from the current folder.
    pub fn folder(&mut self, v: &str) -> Result<(), String> {
        if self.folder.is_some() {
            return Err(format!("unexpected `{v}` (one folder, at most)"));
        }
        // (an empty word is refused here: it would otherwise mean "whatever folder is open")
        self.folder = Some(absolute_folder(v)?);
        Ok(())
    }

    pub fn scope(&mut self, v: &str) -> Result<(), String> {
        let scope = Scope::parse(v).ok_or_else(|| format!("--scope: expected selection, view, folder, collection or catalog, not {v:?}"))?;
        once(&mut self.scope, scope, "--scope")
    }

    pub fn ids(&mut self, v: &str) -> Result<(), String> {
        if v.trim().is_empty() {
            return Err("--ids: list must not be empty".into());
        }
        let ids = v
            .split(',')
            .map(|part| part.trim().parse::<u64>().map_err(|_| format!("--ids takes photo ids, not {part:?}")))
            .collect::<Result<Vec<_>, _>>()?;
        once(&mut self.ids, ids, "--ids")
    }

    pub fn collection(&mut self, flag: &str, v: &str) -> Result<(), String> {
        let id = v.parse().map_err(|_| format!("{flag}: expected a positive integer id, got {v:?}"))?;
        once(&mut self.collection, id, flag)
    }

    /// The one way the photos were named, or why the options contradict each other.
    pub fn which(self) -> Result<Which, String> {
        let clash = |a: &str, b: &str| Err(format!("{a} and {b} name different photos: give one of them"));
        if let Some(ids) = self.ids {
            return match (self.folder, self.collection, self.scope) {
                (Some(_), _, _) => clash("--ids", "a FOLDER"),
                (_, Some(_), _) => clash("--ids", "--collection"),
                (_, _, Some(_)) => clash("--ids", "--scope"),
                (None, None, None) => Ok(Which::Ids(ids)),
            };
        }
        match (self.folder, self.collection, self.scope) {
            (Some(_), Some(_), _) => clash("a FOLDER", "--collection"),
            (Some(dir), None, None | Some(Scope::Folder)) => Ok(Which::Folder(dir)),
            (Some(_), None, Some(_)) => clash("a FOLDER", "--scope"),
            (None, Some(id), None | Some(Scope::Collection)) => Ok(Which::Collection(id)),
            (None, Some(_), Some(_)) => clash("--collection", "--scope"),
            (None, None, Some(scope)) => Ok(Which::Scope(scope)),
            (None, None, None) => Ok(Which::Unsaid),
        }
    }
}

/// `folder` as an absolute path: how the catalog records where files are, so a folder typed relative to the current
/// one still names its photos.
pub(crate) fn absolute_folder(folder: &str) -> Result<String, String> {
    if folder.trim().is_empty() {
        return Err("the folder name is empty".into());
    }
    std::path::absolute(folder)
        .map_err(|e| format!("folder {folder:?}: {e}"))?
        .into_os_string()
        .into_string()
        .map_err(|_| format!("folder {folder:?}: the current folder's name is not valid UTF-8; give the full path"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn which(set: impl FnOnce(&mut Targets) -> Result<(), String>) -> Result<Which, String> {
        let mut t = Targets::default();
        set(&mut t)?;
        t.which()
    }

    #[test]
    fn one_way_of_naming_photos_is_taken() {
        assert_eq!(which(|_| Ok(())), Ok(Which::Unsaid));
        assert_eq!(which(|t| t.ids("1, 2")), Ok(Which::Ids(vec![1, 2])));
        assert_eq!(which(|t| t.scope("selected")), Ok(Which::Scope(Scope::Selection)));
        assert_eq!(which(|t| t.scope("album")), Ok(Which::Scope(Scope::Collection)));
        assert_eq!(which(|t| t.collection("--collection", "7")), Ok(Which::Collection(7)));
        assert_eq!(which(|t| t.collection("--album", "7").and_then(|()| t.scope("collection"))), Ok(Which::Collection(7)));
        let trip = absolute_folder("trip").unwrap();
        assert!(std::path::Path::new(&trip).is_absolute(), "{trip}");
        assert_eq!(which(|t| t.folder("trip")), Ok(Which::Folder(trip.clone())));
        assert_eq!(which(|t| t.folder("./trip").and_then(|()| t.scope("folder"))), Ok(Which::Folder(trip)));
    }

    #[test]
    fn contradictions_are_refused_in_either_order() {
        type Set = fn(&mut Targets) -> Result<(), String>;
        let ids: Set = |t| t.ids("1");
        let folder: Set = |t| t.folder("trip");
        let collection: Set = |t| t.collection("--collection", "7");
        let catalog: Set = |t| t.scope("catalog");
        let selection: Set = |t| t.scope("selection");
        let pairs = [
            (ids, folder),
            (ids, collection),
            (ids, catalog),
            (folder, collection),
            (folder, catalog),
            (collection, selection),
            (catalog, selection),
        ];
        for (n, (a, b)) in pairs.iter().enumerate() {
            assert!(which(|t| a(t).and_then(|()| b(t))).is_err(), "pair {n}");
            assert!(which(|t| b(t).and_then(|()| a(t))).is_err(), "pair {n} reversed");
        }
        for bad in ["", "  "] {
            assert!(which(|t| t.ids(bad)).is_err());
            assert!(which(|t| t.folder(bad)).is_err(), "an empty folder is not the open one");
        }
        assert!(which(|t| t.scope("moon")).is_err());
        assert!(which(|t| t.ids("1,x")).is_err());
        assert!(which(|t| t.collection("--collection", "-1")).is_err());
    }
}
