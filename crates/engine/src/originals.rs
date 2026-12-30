//! Never write over an original: exports, renders and other files the app writes for the user
//! must not land on a catalogued photo's own file (or its XMP sidecar), whatever the conflict
//! setting or exact path asked for. [`OriginalGuard`] is a snapshot of the library's originals
//! that answers "would writing here replace one?" by file identity (the same file under another
//! spelling, through `..`, a link or a case-insensitive volume counts), not by comparing strings.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use lcc_catalog::safe_file::same_file;
use lcc_catalog::{Catalog, Source};

#[cfg(test)]
thread_local! {
    /// Guards over a whole catalog made on this thread ([`OriginalGuard::new`]; tests: an export run makes one).
    pub(crate) static MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The library's originals and their sidecars, looked up by file name.
///
/// Making a guard only lists the originals (a pass over the catalog); the lookup by file name, about fifteen entries
/// per photo, is made by the first check that needs it. A guard is made on the UI thread and checked on the thread that
/// writes, and a library of 100,000 photos takes ~360 ms to index and ~13 ms to list (FX-231, FX-232).
#[derive(Debug, Default)]
pub struct OriginalGuard {
    /// The originals as protected: (path on disk, the photo's file name).
    originals: Vec<(PathBuf, String)>,
    /// lower-case file name → (path on disk, what it is: "the original of IMG_1.CR3", …), made from `originals` by the
    /// first check.
    by_name: std::sync::OnceLock<HashMap<String, Vec<(PathBuf, String)>>>,
    /// The entries of `by_name` that are symlinks, by the lower-case name of the file each one
    /// resolves to, found on the first check that needs them from folder listings (one `read_dir`
    /// per folder, no per-file open: a `read_link` per original took minutes on Windows).
    links: std::sync::OnceLock<HashMap<String, Vec<(PathBuf, String)>>>,
}

impl OriginalGuard {
    /// The originals of every photo in `catalog`.
    pub fn new(catalog: &Catalog) -> Self {
        #[cfg(test)]
        MADE.with(|m| m.set(m.get() + 1));
        let mut g = Self::default();
        for p in catalog.photos() {
            if let Source::File { path } = &p.source {
                g.add(Path::new(path), &p.file_name);
            }
        }
        g
    }

    /// Protect `path` (an original named `label`) and its sidecars (`IMG_1.xmp`, `IMG_1.CR3.xmp`).
    pub fn add(&mut self, path: &Path, label: &str) {
        if path.file_name().is_none() {
            return;
        }
        self.by_name = std::sync::OnceLock::new();
        self.links = std::sync::OnceLock::new();
        self.originals.push((path.to_path_buf(), label.to_string()));
    }

    /// How many originals it protects.
    #[cfg(test)]
    pub(crate) fn originals_len(&self) -> usize {
        self.originals.len()
    }

    /// The lookup by lower-case file name, made on first use.
    fn index(&self) -> &HashMap<String, Vec<(PathBuf, String)>> {
        self.by_name.get_or_init(|| {
            let mut by_name: HashMap<String, Vec<(PathBuf, String)>> = HashMap::new();
            for (path, label) in &self.originals {
                let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else { continue };
                let mut put = |file: String, p: PathBuf, what: String| by_name.entry(file.to_lowercase()).or_default().push((p, what));
                put(name.clone(), path.clone(), format!("the original of {label}"));
                let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                put(format!("{stem}.xmp"), path.with_extension("xmp"), format!("the XMP sidecar of {label}"));
                put(format!("{name}.xmp"), PathBuf::from(format!("{}.xmp", path.to_string_lossy())), format!("the XMP sidecar of {label}"));
                // every other spelling the reader accepts (`.XMP`, `.Xmp`, a recased photo extension)
                for c in crate::sidecar::sidecar_candidates(&path.to_string_lossy(), crate::sidecar::SidecarNaming::Stem) {
                    if let Some(file) = c.file_name().map(|n| n.to_string_lossy().to_string()) {
                        put(file, c, format!("the XMP sidecar of {label}"));
                    }
                }
            }
            by_name
        })
    }

    /// `Err` (a message for the user) when writing `target` would replace a protected file, or
    /// create a protected sidecar that isn't there yet.
    pub fn check(&self, target: &Path) -> Result<(), String> {
        if std::fs::symlink_metadata(target).is_err() {
            unresolvable_dot_dot(target)?;
            return self.check_new(target); // nothing there to replace
        }
        let mut names: Vec<String> = target.file_name().map(|n| n.to_string_lossy().to_lowercase()).into_iter().collect();
        if let Some(n) = std::fs::canonicalize(target).ok().and_then(|c| c.file_name().map(|n| n.to_string_lossy().to_lowercase())) {
            names.push(n);
        }
        for n in &names {
            for (p, what) in self.index().get(n).into_iter().flatten() {
                if same_file(p, target) {
                    return Err(crate::said::message(
                        lcc_brand::msgid(
                            "{path} is {what} in the library: The app never writes over an original (choose another folder or file name)",
                        ),
                        &[("path", &target.display()), ("what", &described(what))],
                    ));
                }
            }
        }
        // An imported symlink can have a different name from its original. A write to that
        // original would change what the library reads through the link. A symlink resolves to the
        // same file as the target, so it has the target's resolved name: look the target's own
        // names up in the links, found once per guard, not once per target.
        let links = self.links.get_or_init(|| self.resolve_links());
        for n in &names {
            for (p, what) in links.get(n).into_iter().flatten() {
                if same_file(p, target) {
                    return Err(crate::said::message(
                        lcc_brand::msgid(
                            "{path} is {what} in the library: The app never writes over an original (choose another folder or file name)",
                        ),
                        &[("path", &target.display()), ("what", &described(what))],
                    ));
                }
            }
        }
        Ok(())
    }

    /// The indexed entries that are symlinks, keyed by the lower-case name of the file each one
    /// resolves to. Each folder is listed once and only the entries the listing reports as
    /// symlinks are resolved. A folder that is there but can't be listed has each of its entries
    /// asked instead; a folder that is gone, and a dangling link, have nothing to replace.
    fn resolve_links(&self) -> HashMap<String, Vec<(PathBuf, String)>> {
        let mut by_folder: HashMap<&Path, Vec<(String, &PathBuf, &String)>> = HashMap::new();
        for (p, what) in self.index().values().flatten() {
            if let Some(name) = p.file_name() {
                by_folder.entry(folder_of(p)).or_default().push((name.to_string_lossy().to_lowercase(), p, what));
            }
        }
        let mut out: HashMap<String, Vec<(PathBuf, String)>> = HashMap::new();
        for (folder, entries) in by_folder {
            let listed = std::fs::read_dir(folder).and_then(|listing| {
                let mut links = std::collections::HashSet::new();
                for e in listing {
                    let e = e?;
                    // an entry whose type can't be read is resolved below, like a link
                    if e.file_type().map_or(true, |t| t.is_symlink()) {
                        links.insert(e.file_name().to_string_lossy().to_lowercase());
                    }
                }
                Ok(links)
            });
            let links = match listed {
                Ok(links) if links.is_empty() => continue,
                Ok(links) => Some(links),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => None,
            };
            for (name, p, what) in entries {
                let is_link = match &links {
                    Some(links) => links.contains(&name),
                    None => std::fs::read_link(p).is_ok(),
                };
                if !is_link {
                    continue;
                }
                let Some(resolved) = std::fs::canonicalize(p).ok().and_then(|c| c.file_name().map(|n| n.to_string_lossy().to_lowercase())) else {
                    continue;
                };
                out.entry(resolved).or_default().push((p.clone(), what.clone()));
            }
        }
        out
    }

    /// A new file with a sidecar's name in that sidecar's folder would be read back as the
    /// photo's edits; one at the path of an original that is missing would be read as that photo
    /// (a render in place of its raw, FX-185). The folders are compared by identity, so `sub/../` or
    /// a link counts; a folder that isn't there yet (the original's folder went with it) by its path.
    fn check_new(&self, target: &Path) -> Result<(), String> {
        let Some(name) = target.file_name().map(|n| n.to_string_lossy().to_lowercase()) else { return Ok(()) };
        for (p, what) in self.index().get(&name).into_iter().flatten() {
            if same_folder(folder_of(p), folder_of(target)) {
                return Err(crate::said::message(
                    lcc_brand::msgid("{path} would become {what} in the library (choose another folder or file name)"),
                    &[("path", &target.display()), ("what", &described(what))],
                ));
            }
        }
        Ok(())
    }

    /// Whether a file written at `target`, where nothing is now, would become a catalogued photo's
    /// original or sidecar ([`OriginalGuard::check`] refuses it). Exports count such a name as taken,
    /// so Unique moves past it and Skip skips it, as for an original that is there.
    pub fn claims(&self, target: &Path) -> bool {
        std::fs::symlink_metadata(target).is_err() && self.check_new(target).is_err()
    }
}

/// What the index calls a protected file, made translatable for the refusal that names it (not while indexing: a
/// large library would fill the table of remembered messages with files nobody is told about).
fn described(what: &str) -> String {
    let named = |prefix, template| what.strip_prefix(prefix).map(|name| crate::said::message(template, &[("name", &name)]));
    named("the original of ", lcc_brand::msgid("the original of {name}"))
        .or_else(|| named("the XMP sidecar of ", lcc_brand::msgid("the XMP sidecar of {name}")))
        .unwrap_or_else(|| what.to_string())
}

/// Whether folders `a` and `b` are the same: by identity when both are there, by path when one is
/// missing (a missing original's folder may be created by the write itself).
fn same_folder(a: &Path, b: &Path) -> bool {
    if a.exists() && b.exists() {
        return same_file(a, b);
    }
    let norm = |p: &Path| p.components().filter(|c| *c != std::path::Component::CurDir).collect::<PathBuf>();
    norm(a) == norm(b)
}

fn is_xmp(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp"))
}

/// `Err` when `path` has a `..` in a folder part that cannot be resolved yet. `missing/../IMG_1.jpg`
/// names an existing file once the writer creates `missing`, so while `missing` is not there the
/// path cannot be checked against the originals: refuse it (upstream #4125, db4a4e2b5, for
/// [`crate::Session::check_write_target`]; here for every [`OriginalGuard::check`] too, #1635).
fn unresolvable_dot_dot(path: &Path) -> Result<(), String> {
    if path.components().any(|c| c == std::path::Component::ParentDir) && std::fs::canonicalize(folder_of(path)).is_err() {
        return Err(format!("{}: the folder part has `..` components that cannot be resolved; use a path without them", path.display()));
    }
    Ok(())
}

/// The folder `path` is in (`.` for a bare file name).
fn folder_of(path: &Path) -> &Path {
    path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

impl crate::Session {
    /// A guard over this library's originals (see [`OriginalGuard`]).
    pub fn original_guard(&self) -> OriginalGuard {
        OriginalGuard::new(&self.catalog)
    }

    /// `Err` when writing `path` would replace a catalogued photo's original or sidecar, or
    /// create one of its sidecars or a missing original. A free path that isn't an `.xmp` and that
    /// no photo's original is named (the usual case) is answered without building the guard over
    /// the whole library.
    pub fn check_write_target(&self, path: &str) -> Result<(), String> {
        let path = Path::new(path);
        if std::fs::symlink_metadata(path).is_err() {
            unresolvable_dot_dot(path)?;
            let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase());
            let an_originals_name = |n: &str| {
                self.catalog.photos().any(|p| matches!(&p.source, Source::File { path } if Path::new(path).file_name().is_some_and(|f| f.to_string_lossy().to_lowercase() == n)))
            };
            if !is_xmp(path) && !name.as_deref().is_some_and(an_originals_name) {
                return Ok(()); // nothing there to replace, and no sidecar or missing original to create
            }
        }
        self.original_guard().check(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_catalog::{Op, Photo, PhotoId};

    #[test]
    fn originals_and_their_sidecars_are_protected_by_identity() {
        let d = std::env::temp_dir().join(format!("lc-originals-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let orig = d.join("IMG_1.jpg");
        std::fs::write(&orig, b"original").unwrap();
        std::fs::write(d.join("IMG_1.xmp"), b"<x/>").unwrap();
        std::fs::write(d.join("other.jpg"), b"other").unwrap();
        let mut c = Catalog::default();
        let p = Photo::new(PhotoId(1), Source::File { path: orig.to_string_lossy().to_string() }, "IMG_1.jpg", "JPEG", 10, 10, "2026-01-01");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let g = OriginalGuard::new(&c);
        assert!(g.check(&orig).unwrap_err().contains("original of IMG_1.jpg"));
        assert!(g.check(&d.join("sub/../IMG_1.jpg")).is_err(), "another spelling of the same file");
        assert!(g.check(&d.join("IMG_1.xmp")).unwrap_err().contains("sidecar"));
        assert!(g.check(&d.join("other.jpg")).is_ok(), "an ordinary existing file");
        assert!(g.check(&d.join("new.jpg")).is_ok(), "a free name");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// An export overwrite found symlinked originals with a `read_link` per original (minutes in a
    /// large Windows library). They now come from folder listings, and a original symlinked under
    /// another name is still refused.
    #[cfg(unix)]
    #[test]
    fn an_original_symlinked_under_another_name_is_found_from_folder_listings() {
        let d = std::env::temp_dir().join(format!("lc-originals-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        let real = d.join("out/export.jpg");
        std::fs::write(&real, b"pixels").unwrap();
        std::fs::write(d.join("out/other.jpg"), b"other").unwrap();
        let link = d.join("lib/IMG_1.jpg");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut c = Catalog::default();
        let p = Photo::new(PhotoId(1), Source::File { path: link.to_string_lossy().to_string() }, "IMG_1.jpg", "JPEG", 10, 10, "2026-01-01");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        // originals in folders that aren't there have nothing to replace
        for i in 0..200 {
            let p = Photo::new(
                PhotoId(i + 2),
                Source::File { path: d.join(format!("gone/{}/IMG_{i}.jpg", i % 5)).to_string_lossy().to_string() },
                &format!("IMG_{i}.jpg"),
                "JPEG",
                10,
                10,
                "2026-01-01",
            );
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let g = OriginalGuard::new(&c);
        assert!(g.check(&real).unwrap_err().contains("original of IMG_1.jpg"), "the file the library reads through the link");
        assert!(g.check(&d.join("out/other.jpg")).is_ok(), "an ordinary existing file");
        let links = g.links.get().unwrap_or(&HashMap::new()).values().flatten().count();
        assert_eq!(links, 1, "only the symlink is resolved");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The symlink index is built by the first check; an original added after it must still be
    /// found, so `add` drops the index and the next check builds it again.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_original_added_after_a_check_is_found_by_the_next_one() {
        let d = std::env::temp_dir().join(format!("lc-originals-symlink-late-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        let real = d.join("out/export.jpg");
        std::fs::write(&real, b"pixels").unwrap();
        let plain = d.join("lib/IMG_0.jpg");
        std::fs::write(&plain, b"plain").unwrap();
        let link = d.join("lib/IMG_1.jpg");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut g = OriginalGuard::default();
        g.add(&plain, "IMG_0.jpg");
        assert!(g.check(&real).is_ok(), "nothing in the library reads this file yet");
        assert!(g.links.get().is_some(), "the first check built the index");
        g.add(&link, "IMG_1.jpg");
        assert!(g.links.get().is_none(), "adding an original drops the index");
        assert!(g.check(&real).unwrap_err().contains("original of IMG_1.jpg"), "the index built again sees the new link");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A symlinked original whose file is gone has nothing a write could replace through it: an
    /// export over an ordinary file next to where it pointed goes ahead, and nothing panics.
    #[cfg(unix)]
    #[test]
    fn a_dangling_symlinked_original_refuses_nothing() {
        let d = std::env::temp_dir().join(format!("lc-originals-dangling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        let other = d.join("out/other.jpg");
        std::fs::write(&other, b"other").unwrap();
        let link = d.join("lib/IMG_1.jpg");
        std::os::unix::fs::symlink(d.join("out/missing.jpg"), &link).unwrap();
        let mut g = OriginalGuard::default();
        g.add(&link, "IMG_1.jpg");
        assert!(g.check(&other).is_ok(), "an ordinary existing file");
        assert!(g.check(&d.join("out/missing.jpg")).is_ok(), "the link's missing file is a free name");
        let links = g.links.get().expect("built by the first existing target");
        assert!(links.is_empty(), "a dangling link resolves to no file: {links:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A hard link with another name shares no name with its original, and the write check looks
    /// up only the target's own names (it never compares the target with every original), so it
    /// lets such a link through; the original itself is still refused. This guard has no
    /// identity check that scans every original.
    #[cfg(unix)]
    #[test]
    fn a_hard_link_under_another_name_is_not_scanned_for_by_the_write_check() {
        let d = std::env::temp_dir().join(format!("lc-originals-hard-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        let original = d.join("lib/IMG_1.jpg");
        std::fs::write(&original, b"original").unwrap();
        let linked = d.join("out/export.jpg");
        std::fs::hard_link(&original, &linked).unwrap();
        let mut g = OriginalGuard::default();
        g.add(&original, "IMG_1.jpg");
        assert!(g.check(&linked).is_ok(), "an export overwrite looks up only the target's own names");
        assert!(g.check(&original).unwrap_err().contains("original of IMG_1.jpg"), "the original itself is still refused");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn sidecars_the_reader_accepts_in_other_cases_are_protected() {
        let d = std::env::temp_dir().join(format!("lc-originals-case-sidecar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let orig = d.join("IMG_1.jpg");
        std::fs::write(&orig, b"original").unwrap();
        let mut g = OriginalGuard::default();
        g.add(&orig, "IMG_1.jpg");
        for name in ["IMG_1.XMP", "IMG_1.Xmp", "IMG_1.JPG.xmp", "IMG_1.jpg.XMP"] {
            std::fs::write(d.join(name), b"<x/>").unwrap();
            assert!(g.check(&d.join(name)).unwrap_err().contains("sidecar"), "{name}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_sidecar_that_isnt_there_yet_is_protected_too() {
        let d = std::env::temp_dir().join(format!("lc-originals-new-sidecar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let orig = d.join("IMG_1.jpg");
        std::fs::write(&orig, b"original").unwrap();
        let mut c = Catalog::default();
        let p = Photo::new(PhotoId(1), Source::File { path: orig.to_string_lossy().to_string() }, "IMG_1.jpg", "JPEG", 10, 10, "2026-01-01");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let g = OriginalGuard::new(&c);
        assert!(g.check(&d.join("IMG_1.xmp")).unwrap_err().contains("XMP sidecar of IMG_1.jpg"));
        assert!(g.check(&d.join("IMG_1.jpg.xmp")).is_err(), "the appended spelling");
        assert!(g.check(&d.join("sub/../IMG_1.xmp")).is_err(), "another spelling of the folder");
        assert!(g.check(&d.join("sub/IMG_1.xmp")).is_ok(), "the same name in another folder");
        assert!(g.check(&d.join("other.xmp")).is_ok(), "no photo of that name");
        assert!(g.check(&d.join("missing/IMG_1.xmp")).is_ok(), "a folder that isn't there");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `..` through a folder that does not exist yet could reach an original once the writer creates it.
    #[test]
    fn dot_dot_through_a_missing_folder_is_refused() {
        let d = std::env::temp_dir().join(format!("lc-originals-dotdot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let orig = d.join("IMG_1.jpg");
        std::fs::write(&orig, b"original").unwrap();
        let mut s = crate::Session::new();
        let p = Photo::new(PhotoId(1), Source::File { path: orig.to_string_lossy().to_string() }, "IMG_1.jpg", "JPEG", 10, 10, "2026-01-01");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let error = s.check_write_target(&d.join("missing/../IMG_1.jpg").to_string_lossy()).unwrap_err();
        // Windows resolves `..` lexically and finds the original; Unix cannot resolve it and refuses
        assert!(error.contains("cannot be resolved") || error.contains("never writes over an original"), "{error}");
        assert!(s.check_write_target(&d.join("missing/new.jpg").to_string_lossy()).is_ok(), "a free name in a missing folder");
        // #1635: the guard itself refuses it too, so every writer that checks it (exports, books, slideshows) does
        let g = s.original_guard();
        let error = g.check(&d.join("missing/../IMG_1.jpg")).unwrap_err();
        assert!(error.contains("cannot be resolved") || error.contains("never writes over an original"), "{error}");
        assert!(g.check(&d.join("missing/../IMG_1.xmp")).is_err(), "nor its sidecar");
        assert!(g.check(&d.join("missing/new.jpg")).is_ok(), "a free name in a missing folder");
        std::fs::create_dir_all(d.join("sub")).unwrap();
        assert!(g.check(&d.join("sub/../new.jpg")).is_ok(), "a `..` that resolves, to a free name");
        std::fs::remove_dir(d.join("sub")).unwrap();
        assert!(!d.join("missing").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Making a guard only lists the originals; the lookup by file name (about fifteen entries per photo) is made by
    /// the first check, wherever that runs (FX-231, FX-232): the UI thread made it, 360 ms for 100,000 photos, for
    /// every Export preview and batch.
    #[test]
    fn the_lookup_of_originals_is_made_by_the_first_check_not_by_the_guard() {
        let d = std::env::temp_dir().join(format!("lc-originals-lazy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (a, b) = (d.join("IMG_1.jpg"), d.join("IMG_2.jpg"));
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let mut c = Catalog::default();
        let p = Photo::new(PhotoId(1), Source::File { path: a.to_string_lossy().to_string() }, "IMG_1.jpg", "JPEG", 10, 10, "2026-01-01");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let mut g = OriginalGuard::new(&c);
        assert_eq!(g.originals_len(), 1);
        assert!(g.by_name.get().is_none(), "nothing indexed by making the guard");
        assert!(g.check(&a).is_err());
        assert!(g.by_name.get().is_some(), "the first check indexed it");
        assert!(g.check(&b).is_ok(), "a file that is not an original");
        // an original added later is protected too: the index is made again
        g.add(&b, "IMG_2.jpg");
        assert!(g.by_name.get().is_none());
        assert!(g.check(&b).unwrap_err().contains("original of IMG_2.jpg"));
        assert!(g.check(&a).is_err(), "and the first one still");
        // a path with no file name is not an original
        g.add(Path::new("/"), "root");
        assert_eq!(g.originals_len(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }
}
