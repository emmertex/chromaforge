//! `fs.copy` for plug-ins: the host's verified copy ([`crate::import_move::copy_verified`]), run
//! as an I/O job of the scheduler ([`crate::io_sched`]) so it queues on its volumes with the app's
//! own copies, and a volume that stops answering fails it instead of hanging the app.
//!
//! The copy runs on a thread of its own; the plug-in's thread waits for it, telling the plug-in's
//! host (`tick`) how many bytes are done every [`lcc_plugins::COPY_TICK`] and stopping the copy
//! when `tick` says so (a cancelled job). Without `overwrite` the copy is made at the target
//! itself (created new, so nothing there is replaced); with it, beside the target and then renamed
//! over it, so the old file stays whole until the new one is verified. A failed or cancelled copy
//! leaves nothing behind.
//!
//! The paths were checked by the plug-in's permissions, but a link may be swapped in after that:
//! the source is opened with [`lcc_plugins::open_checked`] (the very regular file at its path, not
//! reached through a link) and copied and verified from that open file, and the file the copy
//! creates (the copy itself, or the temp file renamed over the target) must be in the target's
//! very folder before anything is written to it, and again before the rename. So nothing outside
//! the plug-in's roots is read, created or replaced, and only a file this copy made is removed.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use lcc_plugins::CopyRequest;

use crate::import_move::{CopyWatch, copy_verified_open, sync_dir};

/// A temp name beside `to` for an overwriting copy.
fn temp_beside(to: &Path) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    to.with_file_name(format!(".{name}.{}.{}.copy", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}

/// `PermissionDenied` unless the file at `made` is in `folder` itself (not reached through a link
/// swapped in for the folder).
fn in_folder(made: &Path, folder: Option<&Path>) -> std::io::Result<()> {
    if made.canonicalize()?.parent() != folder {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "the folder changed while copying (a symbolic link?)"));
    }
    Ok(())
}

/// The copy itself, on the I/O job's thread.
fn copy(req: &CopyRequest, expect: Option<lcc_preview::Hash128>, watch: &CopyWatch) -> std::io::Result<u64> {
    let (src, _) = lcc_plugins::open_checked(&req.from)?;
    let folder = req.to.parent();
    let check = |made: &Path| in_folder(made, folder);
    let n = if !req.overwrite {
        copy_verified_open(&src, &req.to, &check, expect, Some(watch))?
    } else {
        let tmp = temp_beside(&req.to);
        let n = copy_verified_open(&src, &tmp, &check, expect, Some(watch))?;
        // the folder may have been swapped since the temp file was made: never rename over a file
        // elsewhere
        if let Err(e) = check(&tmp).and_then(|()| std::fs::rename(&tmp, &req.to)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        n
    };
    if let Some(dir) = folder {
        sync_dir(dir)?;
    }
    Ok(n)
}

/// `fs.copy`: see the module docs. → the bytes copied.
pub(crate) fn copy_file(req: &CopyRequest, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
    let expect = match &req.expect_hash {
        None => None,
        Some(h) => Some(lcc_preview::Hash128::parse(h).ok_or("`expectHash` is not a content hash")?),
    };
    let watch = CopyWatch::default();
    let (tx, rx) = std::sync::mpsc::channel();
    let job_req = req.clone();
    let job_watch = watch.clone();
    let source = req.from.to_string_lossy().into_owned();
    let dest = req.to.parent().map(|d| d.to_string_lossy().into_owned());
    let cancel = watch.cancel.clone();
    let worker = std::thread::Builder::new()
        .name("plugin-fs-copy".into())
        .spawn(move || {
            let run: Box<dyn FnOnce() -> std::io::Result<u64> + Send> = Box::new(move || copy(&job_req, expect, &job_watch));
            let job = crate::io_sched::IoJob { source, dest, skippable: false, run };
            let done = AtomicUsize::new(0);
            let r = crate::io_sched::run_jobs(crate::io_sched::IoContext::global(), vec![job], 1, Result::is_ok, &cancel, &done);
            let _ = tx.send(r.map(|mut r| r.outcomes.pop()));
        })
        .map_err(|e| format!("can't start the copy: {e}"))?;
    let outcome = loop {
        match rx.recv_timeout(lcc_plugins::COPY_TICK) {
            Ok(r) => break r,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if !tick(watch.bytes.load(Ordering::Relaxed)) {
                    watch.cancel.store(true, Ordering::Relaxed);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break Ok(None),
        }
    };
    let _ = worker.join();
    let cancelled = watch.cancel.load(Ordering::Relaxed);
    use crate::io_sched::JobOutcome;
    match outcome {
        Ok(Some(JobOutcome::Done(Ok(n)))) => {
            tick(n);
            Ok(n)
        }
        _ if cancelled => Err("cancelled".into()),
        Ok(Some(JobOutcome::Done(Err(e)))) => Err(e.to_string()),
        Ok(Some(JobOutcome::VolumeNotResponding { volume, .. })) => Err(format!("the drive {volume} is not responding")),
        Ok(Some(JobOutcome::Panicked(m))) => Err(format!("the copy stopped on an internal error ({m})")),
        Ok(Some(o)) => Err(format!("the copy didn't run ({o:?})")),
        Ok(None) => Err("the copy stopped on an internal error".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// How long `convert.toDng` on the session's thread waits for room under the memory work gate.
pub(crate) const SESSION_GATE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// `convert.toDng`: raw file `req.from` written as a lossless DNG at `req.out` by the app's own
/// converter ([`crate::cmd::convert::write_dng_to`]: checked to decode to the same raw data, written
/// beside `out` and renamed into place, never over a file), under the memory work gate as an
/// import's Copy as DNG is. The raw is read from the very file at its path (not through a link
/// swapped in after the check), and `out`'s folder must still be the one checked. → the DNG's size.
/// `gate_wait`: how long to wait for room under the gate (`None`: as long as it takes, on a
/// worker; the session's thread passes [`SESSION_GATE_WAIT`], so imports holding the gate can't
/// freeze the window).
pub(crate) fn to_dng(req: &lcc_plugins::DngRequest, gate_wait: Option<std::time::Duration>) -> Result<u64, String> {
    let at = |e: std::io::Error| format!("{}: {e}", req.from.display());
    let (file, size) = lcc_plugins::open_checked(&req.from).map_err(at)?;
    if size > crate::bounded_read::MAX_MEDIA_BYTES {
        return Err(format!("{}: larger than a raw file can be", req.from.display()));
    }
    let folder = req.out.parent().ok_or_else(|| format!("{}: no folder", req.out.display()))?;
    if folder.canonicalize().map_err(|e| format!("{}: {e}", folder.display()))? != folder {
        return Err(format!("{}: the folder changed (a symbolic link?)", folder.display()));
    }
    // the raw is read once, from the file opened above
    let opened = std::sync::Mutex::new(Some(file));
    let reader: crate::merge::ByteReader = std::sync::Arc::new(move |path: &str| {
        let f = opened.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take().ok_or_else(|| format!("{path}: already read"))?;
        let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0).min(1 << 30));
        std::io::Read::read_to_end(&mut std::io::Read::take(f, crate::bounded_read::MAX_MEDIA_BYTES), &mut bytes)
            .map_err(|e| format!("{path}: {e}"))?;
        Ok(bytes)
    });
    // decoding the raw twice and encoding it takes several times the file's size in memory
    let weight = usize::try_from(size).unwrap_or(usize::MAX).saturating_mul(6);
    let gate = crate::memory::work_gate();
    let _permit = match gate_wait {
        None => gate.acquire(weight),
        Some(limit) => gate.acquire_within(weight, limit).ok_or_else(|| {
            format!(
                "{}: the app is busy with other large files (an import, an export); try again later, or convert from queued work (job.spawn), which waits its turn",
                req.from.display()
            )
        })?,
    };
    let from = req.from.to_string_lossy().into_owned();
    let written = crate::memory::in_background(|| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::cmd::convert::write_dng_to(Some(&reader), &from, String::new(), &mut std::iter::once(req.out.clone()))
        }))
    })
    .map_err(|_| format!("{from}: the converter stopped on an internal error"))??;
    std::fs::metadata(&written).map(|m| m.len()).map_err(|e| format!("{written}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import_move::copy_verified_watched;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lcc-plugin-fs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        // as a permission check resolves it
        d.canonicalize().unwrap()
    }

    #[test]
    fn copies_verified_and_never_overwrites_unasked() {
        let d = dir("copy");
        let (a, b) = (d.join("a.bin"), d.join("b.bin"));
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&a, &data).unwrap();
        let req = |overwrite, expect_hash: Option<String>| CopyRequest { from: a.clone(), to: b.clone(), expect_hash, overwrite };
        let mut ticks = Vec::new();
        assert_eq!(
            copy_file(&req(false, None), &mut |n| {
                ticks.push(n);
                true
            })
            .unwrap(),
            data.len() as u64
        );
        assert_eq!(std::fs::read(&b).unwrap(), data);
        assert_eq!(ticks.last(), Some(&(data.len() as u64)), "the end is reported");
        // taken: refused, the file untouched
        assert!(copy_file(&req(false, None), &mut |_| true).is_err());
        // with the right hash, over it; with a wrong one, refused and the old copy kept
        let good = lcc_preview::hash_bytes(&data).to_string();
        std::fs::write(&b, b"old").unwrap();
        copy_file(&req(true, Some(good)), &mut |_| true).unwrap();
        assert_eq!(std::fs::read(&b).unwrap(), data);
        std::fs::write(&b, b"old").unwrap();
        assert!(copy_file(&req(true, Some("0".repeat(32))), &mut |_| true).is_err());
        assert_eq!(std::fs::read(&b).unwrap(), b"old");
        assert!(copy_file(&req(true, Some("not a hash".into())), &mut |_| true).is_err());
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2, "no temp file left");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `convert.toDng` writes a DNG that decodes to the raw's data, never over a file; a file that
    /// isn't a raw, or is cut short, is an error and leaves nothing behind.
    #[test]
    fn to_dng_writes_a_checked_dng_and_refuses_what_isnt_a_raw() {
        let d = dir("todng");
        let raw = d.join("a.dng");
        let bytes = crate::tests_xmp::synthetic_dng_with(None, Default::default());
        std::fs::write(&raw, &bytes).unwrap();
        let req = |from: &str, out: &str| lcc_plugins::DngRequest { from: d.join(from), out: d.join(out) };
        let size = to_dng(&req("a.dng", "b.dng"), None).unwrap();
        let made = std::fs::read(d.join("b.dng")).unwrap();
        assert_eq!(made.len() as u64, size);
        let (a, b) = (lcc_raw::decode(&bytes).unwrap(), lcc_raw::decode(&made).unwrap());
        assert_eq!((a.width, a.height), (b.width, b.height));
        // taken: refused, the file untouched
        std::fs::write(d.join("taken.dng"), b"old").unwrap();
        assert!(to_dng(&req("a.dng", "taken.dng"), None).is_err());
        assert_eq!(std::fs::read(d.join("taken.dng")).unwrap(), b"old");
        // hostile inputs: not a raw, cut short, empty, missing, a folder
        std::fs::write(d.join("text.cr2"), b"not a raw at all").unwrap();
        std::fs::write(d.join("short.dng"), &bytes[..bytes.len() / 3]).unwrap();
        std::fs::write(d.join("empty.nef"), b"").unwrap();
        std::fs::create_dir_all(d.join("folder.dng")).unwrap();
        for bad in ["text.cr2", "short.dng", "empty.nef", "missing.cr2", "folder.dng"] {
            assert!(to_dng(&req(bad, "out.dng"), Some(SESSION_GATE_WAIT)).is_err(), "{bad}");
            assert!(!d.join("out.dng").exists(), "{bad}: nothing left behind");
        }
        let left: Vec<_> = std::fs::read_dir(&d).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 7, "no temp file left: {left:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The raw reached through a link swapped in after the check is refused.
    #[cfg(unix)]
    #[test]
    fn to_dng_refuses_a_linked_source() {
        let d = dir("todng-link");
        let real = d.join("real.dng");
        std::fs::write(&real, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        std::os::unix::fs::symlink(&real, d.join("link.dng")).unwrap();
        let req = lcc_plugins::DngRequest { from: d.join("link.dng"), out: d.join("out.dng") };
        assert!(to_dng(&req, None).is_err());
        assert!(!d.join("out.dng").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_cancelled_copy_leaves_nothing() {
        let d = dir("cancel");
        let (a, b) = (d.join("a.bin"), d.join("b.bin"));
        std::fs::write(&a, vec![7u8; 1 << 20]).unwrap();
        // cancelled before it starts: nothing runs
        let watch = CopyWatch::default();
        watch.cancel.store(true, Ordering::Relaxed);
        assert!(copy_verified_watched(&a, &b, None, Some(&watch)).is_err());
        assert!(!b.exists());
        let missing = CopyRequest { from: d.join("missing"), to: b.clone(), expect_hash: None, overwrite: false };
        assert!(copy_file(&missing, &mut |_| true).is_err());
        assert!(!b.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A link swapped in after the permission check, for the source or for the target's folder:
    /// nothing outside the root is read, created or replaced.
    #[cfg(unix)]
    #[test]
    fn links_swapped_in_after_the_check_are_refused() {
        let d = dir("links");
        let (root, outside) = (d.join("root"), d.join("outside"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let secret = outside.join("id_rsa");
        std::fs::write(&secret, b"secret key").unwrap();
        // the source checked as a file, then swapped for a link to a file outside the root
        let from = root.join("a.bin");
        std::os::unix::fs::symlink(&secret, &from).unwrap();
        for overwrite in [false, true] {
            let req = CopyRequest { from: from.clone(), to: root.join("b.bin"), expect_hash: None, overwrite };
            assert!(copy_file(&req, &mut |_| true).is_err(), "a source reached through a link is refused");
            assert!(!root.join("b.bin").exists(), "nothing copied out of the root");
        }
        std::fs::remove_file(&from).unwrap();
        std::fs::write(&from, b"photo").unwrap();
        // the target's folder checked, then swapped for a link to a folder outside the root
        let sub = root.join("sub");
        std::os::unix::fs::symlink(&outside, &sub).unwrap();
        let precious = outside.join("b.bin");
        let req = CopyRequest { from: from.clone(), to: sub.join("b.bin"), expect_hash: None, overwrite: false };
        assert!(copy_file(&req, &mut |_| true).is_err());
        assert!(!precious.exists(), "no file made outside the root");
        std::fs::write(&precious, b"precious").unwrap();
        let req = CopyRequest { overwrite: true, ..req };
        assert!(copy_file(&req, &mut |_| true).is_err());
        assert_eq!(std::fs::read(&precious).unwrap(), b"precious", "a file outside the root is never replaced");
        assert_eq!(
            std::fs::read_dir(&outside).unwrap().count(),
            2,
            "no temp file left outside: {:?}",
            std::fs::read_dir(&outside).unwrap().collect::<Vec<_>>()
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
