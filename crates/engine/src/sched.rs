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

/// The kinds of activity rows that are the user's own batch work (rank 2): rank 3 waits while one runs. The
/// background scans' own rows (`mlIndex`, `faces`, `eyes`, `previews`) are not among them.
pub const USER_BATCH_KINDS: [&str; 9] = ["export", "import", "merge", "benchmark", "lightroom", "aiMasks", "denoise", "upright", "pluginJob"];

impl Session {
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
        if crate::prep::foreground_busy() {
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
}
