//! One ranked order for the machine's time (found on a 261-photo wedding import and export):
//!
//! 1. what is on screen: the selected photo and its neighbours in the loupe, grid and filmstrip;
//! 2. the user's own batch work (an export at full speed on both cards, an import, a merge…) and the previews an
//!    import or Build Previews asked for;
//! 3. everything else (the face scan, photo indexing for search, the focus-point reader, previews of photos far from
//!    the user) only on spare capacity: it pauses the moment 1 or 2 needs the machine and picks up when they are done.
//!
//! The background preparation already gives way to 1 and 2 ([`crate::prep`], `cmd::previews::run_all`). The scans
//! of rank 3 take their pace from the app every frame (`faces.pump`, `ml.pump`, `focus.pump`); [`Session::spare_pace`]
//! turns that pace into "pause" while rank 1 or 2 holds the machine. On a 261-photo import with an export after it,
//! indexing and the face scan ran beside both on the one worker pool, the UI froze and the graphics cards sat idle
//! waiting for raw decodes.

use serde_json::Value;

use crate::Session;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static DEAF_TO_THE_SCREEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// For tests whose outcome depends on background work getting done. What is on screen is one fact for the whole process,
/// so another test with a picture on screen would pause this one's scans, for as long as such tests keep coming. After
/// this call, sessions driven from this thread don't pause for the screen; their own batch work still holds them.
#[cfg(any(test, feature = "test-support"))]
pub fn dont_wait_for_other_screens() {
    DEAF_TO_THE_SCREEN.with(|d| d.set(true));
}

#[cfg(any(test, feature = "test-support"))]
fn deaf_to_the_screen() -> bool {
    DEAF_TO_THE_SCREEN.with(std::cell::Cell::get)
}

#[cfg(not(any(test, feature = "test-support")))]
fn deaf_to_the_screen() -> bool {
    false
}

/// The kinds of activity rows that are the user's own batch work (rank 2): rank 3 waits while one runs. The
/// background scans' own rows (`mlIndex`, `faces`, `eyes`, `previews`) are not among them.
pub const USER_BATCH_KINDS: [&str; 9] = ["export", "import", "merge", "benchmark", "lightroom", "aiMasks", "denoise", "upright", "pluginJob"];

impl Session {
    /// Before a front end without a window ends (lcc-cli `run`, the MCP server), ends every scan that
    /// writes its results only when it finishes and is still running: started without `wait`, or a
    /// `wait` that passed its limit. Nothing else drives one there (in the app its pump command does,
    /// every frame), so the process would otherwise drop it with everything it measured.
    ///
    /// `to_the_end` (the user at a shell asked for it) does the rest of the work, without waiting for
    /// spare capacity. Otherwise (an agent's server going away) it is cancelled, which writes what the
    /// command's own cancel writes: the scores measured so far, and no partial burst stacks. Returns
    /// the summary of each run ended.
    pub fn finish_scans_before_exit(&mut self, to_the_end: bool) -> Vec<Value> {
        let quality = self.finish_quality_scan_before_exit(to_the_end);
        let [analyze, stacks] = self.finish_culling_before_exit(to_the_end);
        [quality, analyze, stacks].into_iter().flatten().collect()
    }

    /// Why work of rank 3 waits now (`None`: there is spare capacity): `"export"`, `"import"`… while the user's own
    /// batch work runs, `"previews"` while a preview build that was asked for runs (an import's, Build Previews),
    /// `"screen"` while the photo on screen is being made or something on screen lacks its first picture.
    pub fn spare_held(&self) -> Option<&'static str> {
        if let Some(kind) = self.activity.running_kind(&USER_BATCH_KINDS) {
            return Some(kind);
        }
        if self.preview_build.as_ref().is_some_and(|b| b.running() && !b.background && !b.cancel.load(std::sync::atomic::Ordering::Relaxed)) {
            return Some("previews");
        }
        if crate::prep::foreground_busy() && !deaf_to_the_screen() {
            return Some("screen");
        }
        None
    }

    /// The pace a background scan of rank 3 may work at: the one the app asked for in `p` (`pace`), or `"pause"`
    /// while [`Session::spare_held`] says the machine is needed for something that ranks higher.
    pub fn spare_pace<'a>(&self, p: &'a Value) -> Option<&'a str> {
        if self.spare_held().is_some() { Some("pause") } else { p.get("pace").and_then(Value::as_str) }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::Session;
    use crate::activity::Cancel;

    #[test]
    fn an_export_holds_the_spare_work() {
        let s = Session::new();
        assert_ne!(s.spare_held(), Some("export"));
        let export = s.activity.start_batch("export", "Exporting", Cancel::Yes);
        assert_eq!(s.spare_held(), Some("export"));
        assert_eq!(s.spare_pace(&json!({"pace": "full"})), Some("pause"), "the scans pause while the export runs");
        drop(export);
        assert_ne!(s.spare_held(), Some("export"));
    }

    /// A run to be finished before exit is not paced: something that holds the spare work then
    /// (and will never end, with the process leaving) must not hold the exit forever.
    #[test]
    fn a_run_finished_before_exit_does_not_wait_for_spare_capacity() {
        let (done, ended) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut s = Session::with_demo();
            let _import = s.activity.start("import", "Importing", Cancel::Yes);
            let ids: Vec<u64> = s.visible_cloned().iter().take(10).map(|i| i.0).collect();
            for command in ["photo.qualityScan", "photo.analyze", "cull.stackBursts"] {
                let r = s.execute(command, &json!({"ids": ids, "rescan": true})).unwrap();
                assert_eq!(r["started"], true, "{command}: {r}");
            }
            done.send(s.finish_scans_before_exit(true)).unwrap();
        });
        let ended = ended.recv_timeout(std::time::Duration::from_secs(120)).expect("the held runs are finished all the same");
        assert_eq!(ended.len(), 3, "{ended:?}");
        assert!(ended.iter().all(|r| r["done"] == true && r.get("error").is_none()), "{ended:?}");
    }

    #[test]
    fn an_import_holds_the_spare_work_but_the_scans_own_rows_do_not() {
        let s = Session::new();
        let index = s.activity.start_batch(crate::ml::ROW_KIND, crate::ml::ROW_LABEL, Cancel::Yes);
        let faces = s.activity.start("faces", "Finding faces", Cancel::Drop("test"));
        assert_eq!(s.activity.running_kind(&super::USER_BATCH_KINDS), None, "indexing and the face scan don't hold themselves");
        let import = s.activity.start("import", "Importing", Cancel::Yes);
        assert_eq!(s.spare_held(), Some("import"));
        drop((index, faces, import));
    }

    #[test]
    fn a_requested_preview_build_holds_the_spare_work_and_a_background_one_does_not() {
        let mut s = Session::new();
        let asked = std::sync::Arc::new(crate::cmd::previews::PreviewBuild { total: 1, ..Default::default() });
        s.preview_build = Some(asked.clone());
        assert_eq!(s.spare_held().filter(|w| *w != "screen"), Some("previews"));
        asked.finished.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(s.spare_held().filter(|w| *w != "screen"), None);
        s.preview_build = Some(std::sync::Arc::new(crate::cmd::previews::PreviewBuild { total: 1, background: true, ..Default::default() }));
        assert_eq!(s.spare_held().filter(|w| *w != "screen"), None, "the background preparation is rank 3 itself");
    }

    #[test]
    fn photo_indexing_pauses_while_an_export_runs() {
        let mut s = Session::new();
        let export = s.activity.start_batch("export", "Exporting", Cancel::Yes);
        s.execute("ml.pump", &json!({"pace": "full"})).unwrap();
        assert_eq!(s.ml_pace_name(), "pause");
        drop(export);
        // (the photo on screen may be held by another test running beside this one)
        if s.spare_held().is_none() {
            s.execute("ml.pump", &json!({"pace": "full"})).unwrap();
            assert_eq!(s.ml_pace_name(), "full", "it picks up once the export is done");
        }
    }

    #[test]
    fn a_thread_that_asked_not_to_wait_for_the_screen_still_waits_for_its_own_batch_work() {
        let _screen = crate::prep::TestHold::new();
        let s = Session::new();
        assert_eq!(s.spare_held(), Some("screen"));
        // (on a thread of its own: the choice is the thread's, and the test threads are reused)
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let s = Session::new();
                crate::sched::dont_wait_for_other_screens();
                assert_eq!(s.spare_held(), None);
                let _export = s.activity.start_batch("export", "Exporting", Cancel::Yes);
                assert_eq!(s.spare_held(), Some("export"));
            });
        });
        assert_eq!(s.spare_held(), Some("screen"), "other threads still wait");
    }
}
