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
