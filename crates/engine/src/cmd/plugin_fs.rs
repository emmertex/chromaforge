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

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use lcc_plugins::CopyRequest;

use crate::import_move::{CopyWatch, copy_verified_watched, sync_dir};

/// A temp name beside `to` for an overwriting copy.
fn temp_beside(to: &Path) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    to.with_file_name(format!(".{name}.{}.{}.copy", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}

/// The copy itself, on the I/O job's thread.
fn copy(req: &CopyRequest, expect: Option<lcc_preview::Hash128>, watch: &CopyWatch) -> std::io::Result<u64> {
    let size = std::fs::metadata(&req.from)?.len();
    if !req.overwrite {
        copy_verified_watched(&req.from, &req.to, expect, Some(watch))?;
    } else {
        let tmp = temp_beside(&req.to);
        copy_verified_watched(&req.from, &tmp, expect, Some(watch))?;
        if let Err(e) = std::fs::rename(&tmp, &req.to) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }
    if let Some(dir) = req.to.parent() {
        sync_dir(dir)?;
    }
    Ok(size)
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

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lcc-plugin-fs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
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
}
