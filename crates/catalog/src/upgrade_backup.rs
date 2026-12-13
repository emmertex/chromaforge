//! Pre-upgrade byte-verified backup to `backups/before-v<N> <time>/` via `.partial` staging dir.
//!
//! Sources: own design (after OneSlips' "upgraded copy" of an older library).

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::library::{BACKUPS_DIR, BEFORE_UPGRADE_PREFIX, SETTINGS_FILE, find_entry, now_secs};
use crate::{CatalogError, Result};

pub const README: &str = "README.txt";
const CHUNK: usize = 1 << 20;
const MAX_SCAN: usize = 10_000;

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Fault {
    DiskFull {
        after: u64,
    },
    Crash,
    FlushFails,
    /// The copy reads back different from what was written (a failing drive).
    Spoiled,
    /// An `Interrupted` error (a real EINTR that got past the read retry, or a signal during a write) ends the copy.
    Interrupted,
}

/// What [`Fault::Crash`] fails with: told apart by its type, never by its error kind (a real `Interrupted` is an
/// ordinary failure whose partial copy is cleaned up).
#[cfg(test)]
#[derive(Debug)]
struct SimulatedCrash;

#[cfg(test)]
impl std::fmt::Display for SimulatedCrash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("simulated crash")
    }
}

#[cfg(test)]
impl std::error::Error for SimulatedCrash {}

#[cfg(test)]
fn is_simulated_crash(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<SimulatedCrash>())
}

// (tests) The `(bytes so far, total)` every copied chunk reported, whether or not a progress bar is listening.
#[cfg(test)]
thread_local! {
    pub(crate) static REPORTED: std::cell::RefCell<Vec<(u64, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
thread_local! {
    pub(crate) static FAULT: std::cell::Cell<Option<Fault>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn fault() -> Option<Fault> {
    FAULT.with(std::cell::Cell::get)
}

pub(crate) fn keep_copy(dir: &Path, from: u32, to: u32, files: &[&str]) -> Result<PathBuf> {
    keep_copy_inner(dir, from, to, files).map_err(|e| {
        let full = e.kind() == io::ErrorKind::StorageFull || e.raw_os_error() == Some(28);
        let fix = if full { "free some disk space" } else { "make sure the library's folder can be written to and has free space" };
        CatalogError::Io(format!(
            "can't keep a copy of the library before upgrading its catalog from format v{from} to v{to} ({e}). The library was left \
             unchanged and still opens in the version that made it: {fix}, then open it again"
        ))
    })
}

fn keep_copy_inner(dir: &Path, from: u32, to: u32, files: &[&str]) -> io::Result<PathBuf> {
    let root = dir.join(BACKUPS_DIR);
    std::fs::create_dir_all(&root)?;
    remove_partials(&root);
    let stamp = crate::library::stamp(now_secs());
    let mut name = format!("{BEFORE_UPGRADE_PREFIX}{to} {stamp}");
    for n in 2..1000 {
        if !root.join(&name).exists() && !root.join(format!(".{name}.partial")).exists() {
            break;
        }
        name = format!("{BEFORE_UPGRADE_PREFIX}{to} {stamp}-{n}");
    }
    let partial = root.join(format!(".{name}.partial"));
    let done = root.join(&name);
    std::fs::create_dir(&partial)?;
    match fill(dir, &partial, from, to, files) {
        Ok(()) => {}
        // (tests) a simulated crash leaves `.partial` behind, as a real one would; any other error, an
        // `Interrupted` one included, is a failure that cleans up
        #[cfg(test)]
        Err(e) if is_simulated_crash(&e) => return Err(e),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&partial);
            return Err(e);
        }
    }
    if let Err(e) = std::fs::rename(&partial, &done) {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(e);
    }
    crate::safe_file::sync_dir(&root);
    log::info!("catalog: kept a copy of {} (format v{from}) in {} before upgrading it to v{to}", dir.display(), done.display());
    Ok(done)
}

fn fill(dir: &Path, to_dir: &Path, from: u32, to: u32, files: &[&str]) -> io::Result<()> {
    let mut names: Vec<String> = files.iter().map(|f| (*f).to_string()).collect();
    if let Some(entry) = find_entry(dir).and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())) {
        names.push(entry);
    }
    names.push(SETTINGS_FILE.to_string());
    let mut written = 0u64;
    let total = names.iter().map(|n| dir.join(n)).filter(|p| p.is_file()).map(|p| p.metadata().map(|m| m.len()).unwrap_or(0)).sum();
    for (i, name) in names.iter().enumerate() {
        let src = dir.join(name);
        if !src.is_file() {
            continue;
        }
        copy_verified(&src, &to_dir.join(name), total, &mut written)?;
        #[cfg(test)]
        if i == 0 && fault() == Some(Fault::Crash) {
            return Err(io::Error::other(SimulatedCrash));
        }
        let _ = i;
    }
    let text = format!(
        "This folder keeps the library's catalog as it was before it was upgraded from format v{from} to v{to}.\n\
         The version of the app that made the library can open this folder as a library.\n\
         To go back: quit the app, then copy these files over the ones in the library's folder\n\
         (or open this folder in the older version). Edits made after the upgrade are not in it.\n"
    );
    let mut f = File::create(to_dir.join(README))?;
    f.write_all(text.as_bytes())?;
    crate::safe_file::sync_file(&f, false)?;
    crate::safe_file::sync_dir(to_dir);
    Ok(())
}

pub(crate) fn copy_synced(dir: &Path, to_dir: &Path, names: &[String]) -> io::Result<()> {
    let sources: Vec<(&String, PathBuf)> = names.iter().map(|n| (n, dir.join(n))).filter(|(_, p)| p.is_file()).collect();
    let total = sources.iter().map(|(_, p)| p.metadata().map(|m| m.len()).unwrap_or(0)).sum();
    let mut written = 0u64;
    for (name, src) in sources {
        copy_verified(&src, &to_dir.join(name), total, &mut written).map_err(|e| io::Error::new(e.kind(), format!("backup of {name}: {e}")))?;
    }
    crate::safe_file::sync_dir(to_dir);
    Ok(())
}

/// Copy `src` to a NEW file `dst` (never over one that is there), sync it and read it back. `written` is the running
/// total over all the files of this backup (it is also what progress reports, out of `total`).
fn copy_verified(src: &Path, dst: &Path, total: u64, written: &mut u64) -> io::Result<()> {
    let report = crate::progress::active();
    let mut input = File::open(src)?;
    let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(dst)?;
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = read_retrying(&mut input, &mut buf)?;
        if n == 0 {
            break;
        }
        let chunk = buf.get(..n).unwrap_or_default();
        #[cfg(test)]
        if let Some(Fault::DiskFull { after }) = fault()
            && written.saturating_add(n as u64) > after
        {
            let room = usize::try_from(after.saturating_sub(*written)).unwrap_or(0).min(n);
            out.write_all(chunk.get(..room).unwrap_or_default())?;
            return Err(io::Error::new(io::ErrorKind::StorageFull, "No space left on device (simulated)"));
        }
        out.write_all(chunk)?;
        *written = written.saturating_add(n as u64);
        #[cfg(test)]
        REPORTED.with(|r| r.borrow_mut().push((*written, total)));
        if report {
            crate::progress::bytes(*written, total);
        }
        #[cfg(test)]
        if fault() == Some(Fault::Interrupted) {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
    }
    #[cfg(test)]
    if fault() == Some(Fault::FlushFails) {
        return Err(io::Error::other("the copy could not be flushed to disk (simulated)"));
    }
    crate::safe_file::sync_file(&out, false)?;
    drop(out);
    #[cfg(test)]
    if fault() == Some(Fault::Spoiled) {
        let mut bytes = std::fs::read(dst)?;
        if let Some(b) = bytes.first_mut() {
            *b ^= 0xff;
        }
        std::fs::write(dst, bytes)?;
    }
    if !same_bytes(src, dst)? {
        return Err(io::Error::other(format!("the copy of {} doesn't match it (was it changed meanwhile?)", src.display())));
    }
    Ok(())
}

fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut fa, mut fb) = (File::open(a)?, File::open(b)?);
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let (mut ba, mut bb) = (vec![0u8; CHUNK], vec![0u8; CHUNK]);
    loop {
        let n = read_full(&mut fa, &mut ba)?;
        let m = read_full(&mut fb, &mut bb)?;
        if n != m || ba.get(..n) != bb.get(..m) {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

/// One `read` that is tried again when a signal interrupted it (`EINTR` is not an end of file and not a failure).
fn read_retrying(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match r.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            r => return r,
        }
    }
}

fn read_full(f: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        let Some(rest) = buf.get_mut(n..) else { break };
        let k = read_retrying(f, rest)?;
        if k == 0 {
            break;
        }
        n += k;
    }
    Ok(n)
}

fn remove_partials(root: &Path) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    for e in rd.take(MAX_SCAN).flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.strip_prefix('.').is_some_and(|n| n.starts_with(BEFORE_UPGRADE_PREFIX)) && name.ends_with(".partial") && e.path().is_dir() {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that fails with `Interrupted` `times` times, then reads `data` (a signal arriving mid-copy).
    struct Flaky {
        times: u32,
        data: &'static [u8],
    }

    impl Read for Flaky {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.times > 0 {
                self.times -= 1;
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let n = self.data.len().min(buf.len());
            buf[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    /// An interrupted read is tried again, as many times as it takes, and end of file is still end of file; any other
    /// error is passed on.
    #[test]
    fn an_interrupted_read_is_retried_not_taken_for_a_failure() {
        let mut buf = [0u8; 8];
        let n = read_retrying(&mut Flaky { times: 3, data: b"abc" }, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"abc");
        assert_eq!(read_retrying(&mut Flaky { times: 2, data: b"" }, &mut buf).unwrap(), 0, "end of file after the interruptions");
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            }
        }
        assert_eq!(read_retrying(&mut Broken, &mut buf).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }
}
