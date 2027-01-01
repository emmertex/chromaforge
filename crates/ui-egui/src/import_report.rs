//! What an import couldn't carry over from other editors' XMP sidecars, and the raws Copy as DNG
//! didn't convert (and the files a plug-in's replacement for failed to import), in a window
//! instead of a toast: a large folder from Lightroom gave one toast
//! line per photo, thousands of them, gone in eight seconds. The window groups the warnings by reason with counts, selects the photos of a
//! group, and copies or saves the full list; File ▸ More Imports ▸ Import Report… opens it again. An import
//! from the review also lists here what it skipped as duplicates and restored (the window titled Import Report).
//! Fork-owned.

use crate::dialog_window::HoldWidth as _;
use crate::widgets::FollowFocus as _;
use std::collections::{BTreeMap, BTreeSet};

use egui::{RichText, vec2};
use lcc_engine::import::{ImportUprightMode, ImportWarning, ImportWarningCode};
use serde_json::{Value, json};

use crate::LccApp;
use crate::i18n::tr;
use crate::menus::UiCommand;
use crate::pick::{PickRequest, Picked};
use crate::theme::Tokens;
use crate::widgets::register;

pub const OPEN: &str = "dialog.importWarnings";
pub const SAVE: &str = "file.saveImportWarnings";

pub const COMMANDS: &[UiCommand] = &[(OPEN, "Import Report…", None, "File>More Imports"), (SAVE, "Save Import Warnings…", None, "")];

/// The last import's warnings, kept until the next import that has any.
#[derive(Default)]
pub struct Report {
    pub open: bool,
    /// photos the import added or restored
    pub imported: usize,
    /// `imported` is the whole count of photos added, as a synchronize run's is: its warnings may
    /// be about photos that were already there (a sidecar read), so the report must not raise the
    /// count to the number of photos with warnings, as it does for an import's.
    pub imported_is_exact: bool,
    pub groups: Vec<Group>,
}

/// The warnings that share one reason.
pub struct Group {
    pub title: String,
    pub note: String,
    /// (path, photo), one per photo, in import order
    pub photos: Vec<(String, Option<u64>)>,
    pub kind: Kind,
}

/// What a group's warnings are about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// XMP settings that didn't carry over.
    Xmp,
    /// A Copy as DNG that wasn't made.
    Dng,
    /// A plug-in's replacement that couldn't be imported: the file itself was.
    Replacement,
    /// The app's own saved settings in a sidecar that could not be read whole.
    Settings,
    /// Files the review's import skipped as duplicates.
    Duplicate,
    /// Photos it brought back from Recently Deleted.
    Restored,
}

impl Report {
    pub fn new(imported: usize, warnings: &[ImportWarning]) -> Self {
        // (kind, detail) keeps the groups of one kind together; BTreeMap gives a stable order
        let mut by: BTreeMap<(u8, String), (Vec<(String, Option<u64>)>, BTreeMap<String, usize>, Option<ImportUprightMode>)> = BTreeMap::new();
        for w in warnings {
            let key = match w.code {
                ImportWarningCode::CameraProfile => (0, w.profile.clone().unwrap_or_default()),
                ImportWarningCode::UprightGeometry => (1, format!("{:?}", w.mode.unwrap_or(ImportUprightMode::Unknown))),
                ImportWarningCode::UnmappedXmp => (2, String::new()),
                ImportWarningCode::DngCancelled => (3, "cancelled".into()),
                ImportWarningCode::DngMemoryHeld => (3, "memory".into()),
                ImportWarningCode::DngFailed => (3, "failed".into()),
                ImportWarningCode::ReplacementFailed => (4, String::new()),
                ImportWarningCode::SettingsUnreadable => (5, String::new()),
            };
            let entry = by.entry(key).or_default();
            if !entry.0.iter().any(|(p, _)| *p == w.path) {
                entry.0.push((w.path.clone(), w.photo));
            }
            for f in &w.fields {
                *entry.1.entry(f.clone()).or_default() += 1;
            }
            entry.2 = w.mode;
        }
        let mut groups: Vec<Group> = by
            .into_iter()
            .map(|((kind, detail), (photos, fields, mode))| {
                let (title, note) = match kind {
                    0 => (
                        format!("{}: {detail}", tr("Profile not applied")),
                        tr("These photos start from the camera's own look instead, so colours may differ from the other editor.").to_string(),
                    ),
                    1 => upright_text(mode.unwrap_or(ImportUprightMode::Unknown)),
                    2 | 5 => {
                        let mut fields: Vec<(String, usize)> = fields.into_iter().collect();
                        fields.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                        let list = fields.iter().map(|(f, n)| format!("{f} ({n})")).collect::<Vec<_>>().join(", ");
                        let title = if kind == 5 { tr("Saved settings not fully read") } else { tr("Settings with no equivalent here") };
                        (title.to_string(), format!("{}: {list}.", tr("Left out")))
                    }
                    3 => (tr("Copy as DNG: not converted").to_string(), dng_note(&detail).to_string()),
                    _ => (tr("Plug-in's replacement not imported").to_string(), replacement_note().to_string()),
                };
                let kind = match kind {
                    3 => Kind::Dng,
                    4 => Kind::Replacement,
                    5 => Kind::Settings,
                    _ => Kind::Xmp,
                };
                Group { title, note, photos, kind }
            })
            .collect();
        groups.sort_by_key(|g| std::cmp::Reverse(g.photos.len()));
        Report { open: false, imported, imported_is_exact: false, groups }
    }

    /// A synchronize run's report: `imported` is exactly the photos it added.
    pub fn for_sync(imported: usize, warnings: &[ImportWarning]) -> Self {
        Report { imported_is_exact: true, ..Report::new(imported, warnings) }
    }

    /// The photos this report says were imported.
    fn imported_shown(&self) -> usize {
        if self.imported_is_exact { self.imported } else { self.imported.max(self.photos()) }
    }

    /// Fold a synchronize run's `other` into this report (an import's, kept until the next import
    /// that has warnings): the imported counts add, groups with the same title and kind gain
    /// the photos they lack (this report's note stays), and the others are appended.
    fn absorb(&mut self, other: Report) {
        self.imported = self.imported_shown().saturating_add(other.imported);
        self.imported_is_exact = true;
        for g in other.groups {
            match self.groups.iter_mut().find(|m| m.kind == g.kind && m.title == g.title) {
                Some(m) => {
                    for ph in g.photos {
                        if !m.photos.iter().any(|(p, _)| *p == ph.0) {
                            m.photos.push(ph);
                        }
                    }
                }
                None => self.groups.push(g),
            }
        }
        self.groups.sort_by_key(|g| std::cmp::Reverse(g.photos.len()));
    }

    /// Photos with at least one warning.
    pub fn photos(&self) -> usize {
        let warned = self.groups.iter().filter(|g| !matches!(g.kind, Kind::Duplicate | Kind::Restored));
        warned.flat_map(|g| g.photos.iter().map(|(p, _)| p.as_str())).collect::<BTreeSet<_>>().len()
    }

    /// Photos with a warning of the groups of `kind`.
    fn photos_of(&self, kind: Kind) -> usize {
        self.groups.iter().filter(|g| g.kind == kind).flat_map(|g| g.photos.iter().map(|(p, _)| p.as_str())).collect::<BTreeSet<_>>().len()
    }

    /// One line for a toast.
    pub fn summary(&self) -> String {
        let (xmp, dng, replaced, saved) =
            (self.photos_of(Kind::Xmp), self.photos_of(Kind::Dng), self.photos_of(Kind::Replacement), self.photos_of(Kind::Settings));
        let mut parts = Vec::new();
        if xmp > 0 || self.photos() > 0 && dng == 0 && replaced == 0 && saved == 0 {
            parts.push(format!("{}: {xmp}", tr("Photos with settings that didn't carry over")));
        }
        if saved > 0 {
            parts.push(format!("{}: {saved}", tr("Photos whose saved settings were not fully read")));
        }
        if dng > 0 {
            parts.push(format!("{}: {dng}", tr("Raws imported without their DNG")));
        }
        if replaced > 0 {
            parts.push(format!("{}: {replaced}", tr("Photos imported without a plug-in's replacement")));
        }
        parts.join(" · ")
    }

    /// The whole report as plain text (Copy, Save, the log).
    pub fn text(&self) -> String {
        let mut out = format!("{}\n", self.intro());
        for g in &self.groups {
            out.push_str(&format!("\n{} ({})\n{}\n", g.title, g.photos.len(), g.note));
            for (path, _) in &g.photos {
                out.push_str(&format!("  {path}\n"));
            }
        }
        out
    }

    fn intro(&self) -> String {
        let (xmp, dng, replaced, saved) =
            (self.photos_of(Kind::Xmp), self.photos_of(Kind::Dng), self.photos_of(Kind::Replacement), self.photos_of(Kind::Settings));
        let mut out = format!("{}: {}", tr("Photos imported"), self.imported_shown());
        if xmp > 0 || self.photos() > 0 && dng == 0 && replaced == 0 && saved == 0 {
            out.push_str(&format!(
                "\n{}: {xmp}\n{}",
                tr("With settings that didn't carry over"),
                tr(
                    "These photos have develop settings in an XMP sidecar from another editor that can't be applied here. The photos were imported and the sidecars are unchanged; only these settings were left out."
                ),
            ));
        }
        if saved > 0 {
            out.push_str(&format!(
                "\n{}: {saved}\n{}",
                tr("Photos whose saved settings were not fully read"),
                tr(
                    "These photos' own saved develop settings in an XMP sidecar could not be read in full. What could be read was used and the rest was left as it was; the sidecars are unchanged."
                ),
            ));
        }
        if dng > 0 {
            out.push_str(&format!(
                "\n{}: {dng}\n{}",
                tr("Raws imported without their DNG"),
                tr("Copy as DNG was on, but these raws were imported as raw files: Convert Photo to DNG… converts them later."),
            ));
        }
        if replaced > 0 {
            out.push_str(&format!("\n{}: {replaced}\n{}", tr("Photos imported without a plug-in's replacement"), replacement_note()));
        }
        out
    }
}

/// Why a plug-in's replacement group's photos are the files as found.
fn replacement_note() -> &'static str {
    tr(
        "A plug-in gave a file to import in place of each of these, but that file couldn't be imported (the log says why): the photo was imported as the import found it.",
    )
}

/// Why Copy as DNG didn't convert a group's raws (the group's detail).
fn dng_note(detail: &str) -> &'static str {
    match detail {
        "cancelled" => tr("The import was cancelled before these raws were converted: each was imported as its raw copy."),
        "memory" => tr(
            "Memory is held by a read that is not returning (a drive that stopped responding), so these raws weren't converted: each was imported as its raw copy.",
        ),
        _ => tr("The conversion or the DNG's write failed (the log says why): each was imported as its raw copy."),
    }
}

/// The end of a path, which tells photos apart: its file and two folders above it (`…/2026/10-09/DSC_0675.NEF`).
fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    match parts.len() {
        0..=3 => path.to_string(),
        n => format!("…/{}", parts.get(n - 3..).unwrap_or_default().join("/")),
    }
}

fn upright_text(mode: ImportUprightMode) -> (String, String) {
    let name = match mode {
        ImportUprightMode::Auto => Some("Auto"),
        ImportUprightMode::Level => Some("Level"),
        ImportUprightMode::Vertical => Some("Vertical"),
        ImportUprightMode::Full => Some("Full"),
        _ => None,
    };
    match (mode, name) {
        (_, Some(name)) => (
            format!("{} ({})", tr("Upright transform not kept"), tr(name)),
            tr("Upright is worked out again here, so the correction may differ slightly.").to_string(),
        ),
        (ImportUprightMode::Guided, _) => {
            (tr("Guided Upright not kept").to_string(), tr("Guided Upright isn't supported; straighten these photos again in Transform.").to_string())
        }
        _ => (
            tr("Upright transform not kept").to_string(),
            tr("The saved Upright transform isn't supported; straighten these photos again in Transform.").to_string(),
        ),
    }
}

/// An import finished with `warnings`: keep them, say so in the log, and open the window unless
/// the import ran unasked (Auto Import, browsing a folder), which only gets the toast.
/// Returns the toast's line.
pub fn record(app: &mut LccApp, imported: usize, warnings: &[ImportWarning], show: bool) -> String {
    let mut report = Report::new(imported, warnings);
    log::warn!("import: {}", report.summary());
    log::info!("import warnings:\n{}", report.text());
    report.open = show;
    let line = report.summary();
    app.import_report = Some(report);
    line
}

/// [`record`] for an import started from the review, which also lists the files it skipped as
/// duplicates and the photos it restored from Recently Deleted. Opens the window.
pub fn record_import(
    app: &mut LccApp,
    imported: usize,
    warnings: &[ImportWarning],
    skipped: &[(String, Option<u64>)],
    restored: &[(String, Option<u64>)],
) -> String {
    let mut report = Report::new(imported, warnings);
    for (title, kind, photos) in
        [(tr("Skipped as duplicates"), Kind::Duplicate, skipped), (tr("Restored from Recently Deleted"), Kind::Restored, restored)]
    {
        if !photos.is_empty() {
            report.groups.push(Group { title: title.to_string(), note: String::new(), photos: photos.to_vec(), kind });
        }
    }
    let line = if warnings.is_empty() { String::new() } else { report.summary() };
    if !warnings.is_empty() {
        log::warn!("import: {line}");
    }
    log::info!("import report:\n{}", report.text());
    report.open = true;
    match app.import_report.as_mut() {
        // an import without warnings keeps the earlier ones in reach: they stay in the report
        // and it joins them, as a synchronize run's does
        Some(last) if warnings.is_empty() && last.photos() > 0 => {
            last.groups.retain(|g| !matches!(g.kind, Kind::Duplicate | Kind::Restored));
            last.absorb(report);
            last.open = true;
        }
        _ => app.import_report = Some(report),
    }
    line
}

/// A synchronize run finished with `warnings` (what a new file's import, or a sidecar read of a photo already in the
/// catalog, could not carry over whole). `imported` is the photos the run added. The warnings join the last report
/// if there is one (an earlier import's is not replaced) and otherwise start one. Returns the toast's line.
pub fn record_sync(app: &mut LccApp, imported: usize, warnings: &[ImportWarning]) -> String {
    let report = Report::for_sync(imported, warnings);
    log::warn!("synchronize: {}", report.summary());
    log::info!("synchronize warnings:\n{}", report.text());
    let line = report.summary();
    match app.import_report.as_mut() {
        Some(last) => last.absorb(report),
        None => app.import_report = Some(report),
    }
    line
}

pub fn enabled(app: &LccApp, id: &str) -> Option<bool> {
    matches!(id, OPEN | SAVE).then(|| app.import_report.is_some())
}

pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    match id {
        OPEN => Some(match app.import_report.as_mut() {
            Some(r) => {
                r.open = true;
                Ok(
                    json!({"photos": r.photos(), "groups": r.groups.iter().map(|g| json!({"title": g.title, "photos": g.photos.len()})).collect::<Vec<_>>()}),
                )
            }
            None => Err(tr("No import warnings to show").to_string()),
        }),
        SAVE => Some(save(app, p)),
        _ => None,
    }
}

fn save(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let Some(text) = app.import_report.as_ref().map(Report::text) else { return Err(tr("No import warnings to save").to_string()) };
    let path = match p.get("path").and_then(Value::as_str) {
        Some(x) => x.to_string(),
        None => {
            let req = PickRequest::save(tr("Save Import Warnings"), tr("Text"), &["txt"], "Import Warnings.txt");
            match crate::pick::ask(app, SAVE, p, "path", req, |_| None) {
                Picked::Now(v) => match v.into_iter().next() {
                    Some(x) => x,
                    None => return Ok(Value::Null),
                },
                Picked::Later => return Ok(Value::Null),
                Picked::Unavailable => return Err("no file dialog on this platform: pass {path}".into()),
            }
        }
    };
    std::fs::write(&path, text).map_err(|e| format!("{path}: {e}"))?;
    Ok(json!({"path": path}))
}

/// Select a group's photos in All Photos (they may be anywhere in the library).
fn select(app: &mut LccApp, ids: Vec<u64>) {
    let ids: Vec<u64> = ids.into_iter().filter(|&id| app.session.catalog.photo(lcc_catalog::PhotoId(id)).is_some()).collect();
    if ids.is_empty() || app.run("library.source", json!({"kind": "all"})).is_err() {
        return;
    }
    let _ = app.run("library.select", json!({"ids": ids}));
}

pub fn show(app: &mut LccApp, ctx: &egui::Context) {
    let Some(report) = app.import_report.as_mut().filter(|r| r.open) else { return };
    let t = Tokens::get(ctx);
    let id = egui::Id::new("import-warnings");
    let mut open = !crate::dialog_frame::esc_closes_in(false, app.text_focus, ctx, id);
    let mut chosen: Option<Vec<u64>> = None;
    let (mut copy, mut save, mut close) = (false, false, false);
    let mut closed = false;
    let shown = egui::Window::new(tr("Import Report"))
        .title_bar(false)
        .frame(crate::dialog_frame::card_frame(ctx))
        .collapsible(false)
        .held(crate::dialog_window::Kind::Content, id, 560.0)
        .show(ctx, |ui| {
            closed = crate::dialog_frame::card_header(ui, tr("Import Report"), Some("import-warnings:close"));
            let mut layout = crate::dialog_frame::ModalLayout::begin(ui, id);
            ui.add(egui::Label::new(RichText::new(report.intro()).color(t.text_label)).wrap());
            ui.add_space(6.0);
            layout.body(ui, |ui| {
                for (i, g) in report.groups.iter().enumerate() {
                    let header = format!("{} · {}", g.title, g.photos.len());
                    egui::CollapsingHeader::new(RichText::new(header).strong()).id_salt(("import-warning-group", i)).default_open(i == 0).show(
                        ui,
                        |ui| {
                            if !g.note.is_empty() {
                                ui.add(egui::Label::new(RichText::new(&g.note).color(t.text_dim)).wrap());
                            }
                            let ids: Vec<u64> = g.photos.iter().filter_map(|(_, id)| *id).collect();
                            let r = ui.add_enabled(!ids.is_empty(), egui::Button::new(tr("Select These Photos")));
                            register(ui.ctx(), format!("button:importWarnings.select.{i}"), r.rect);
                            if r.clicked() {
                                chosen = Some(ids);
                            }
                            let row = ui.text_style_height(&egui::TextStyle::Body);
                            egui::ScrollArea::vertical()
                                .id_salt(("import-warning-paths", i))
                                .max_height(180.0)
                                .auto_shrink([false, true])
                                .show_rows_following(ui, row, g.photos.len(), |ui, range| {
                                    for (path, _) in g.photos.get(range).unwrap_or_default() {
                                        ui.add(egui::Label::new(RichText::new(short_path(path)).color(t.text_dim).small()).truncate())
                                            .on_hover_text(path);
                                    }
                                });
                        },
                    );
                }
            });
            layout.footer(ui, |ui| {
                ui.add_space(4.0);
                if crate::look::dense(ui).is_some() {
                    match crate::dialog_look::foot_keys(
                        ui,
                        &[
                            (lcc_brand::msgid("Copy Report"), "button:importWarnings.copy", true),
                            (lcc_brand::msgid("Save Report…"), "button:importWarnings.save", true),
                            ("Close", "button:importWarnings.close", true),
                        ],
                    ) {
                        Some(0) => copy = true,
                        Some(1) => save = true,
                        Some(_) => close = true,
                        None => {}
                    }
                    return;
                }
                ui.horizontal(|ui| {
                    for (bid, label, flag) in [
                        ("importWarnings.copy", "Copy Report", &mut copy),
                        ("importWarnings.save", "Save Report…", &mut save),
                        ("importWarnings.close", "Close", &mut close),
                    ] {
                        let r = ui.add(egui::Button::new(tr(label)).min_size(vec2(0.0, 26.0)));
                        register(ui.ctx(), format!("button:{bid}"), r.rect);
                        *flag |= r.clicked();
                    }
                });
            });
        });
    crate::dialog_frame::ModalLayout::finish(ctx, id, shown.as_ref().map(|w| w.response.rect));
    // a modal: nothing behind it takes the pointer either (`keyboard::modal_open`)
    if let Some(w) = &shown {
        ctx.memory_mut(|m| m.set_modal_layer(w.response.layer_id));
    }
    if closed {
        open = false;
    }
    if copy {
        ctx.copy_text(report.text());
    }
    if !open || close {
        report.open = false;
    }
    if let Some(ids) = chosen {
        select(app, ids);
    }
    if save {
        let _ = app.run(SAVE, json!({}));
    }
}

#[cfg(test)]
mod tests {
    use lcc_engine::import::{ImportWarning, ImportWarningCode};

    fn warning(path: &str, code: ImportWarningCode) -> ImportWarning {
        ImportWarning { path: path.into(), code, profile: None, mode: None, fields: Vec::new(), photo: Some(1) }
    }

    /// A raw Copy as DNG didn't convert gets its own group by reason, and the summary and intro say
    /// so; an import with XMP warnings only reads as before.
    #[test]
    fn a_dng_not_made_is_its_own_group() {
        let xmp = vec![warning("/a/1.nef", ImportWarningCode::UnmappedXmp)];
        let r = super::Report::new(3, &xmp);
        assert!(r.groups.iter().all(|g| g.kind == super::Kind::Xmp));
        assert_eq!(r.summary(), format!("{}: 1", super::tr("Photos with settings that didn't carry over")));
        assert!(!r.intro().contains(super::tr("Raws imported without their DNG")));

        let mut both = xmp;
        both.push(warning("/a/2.nef", ImportWarningCode::DngCancelled));
        both.push(warning("/a/3.nef", ImportWarningCode::DngMemoryHeld));
        both.push(warning("/a/4.nef", ImportWarningCode::DngMemoryHeld));
        let r = super::Report::new(4, &both);
        let dng: Vec<(usize, &str)> = r.groups.iter().filter(|g| g.kind == super::Kind::Dng).map(|g| (g.photos.len(), g.note.as_str())).collect();
        assert_eq!(dng.len(), 2, "one group per reason");
        assert!(dng.iter().any(|(n, note)| *n == 2 && note.contains("not returning")));
        assert_eq!(r.photos(), 4);
        assert!(r.summary().ends_with(&format!("{}: 3", super::tr("Raws imported without their DNG"))), "{}", r.summary());
        assert!(r.intro().contains(super::tr("With settings that didn't carry over")) && r.intro().contains("Convert Photo to DNG"));

        let only = super::Report::new(1, &[warning("/a/5.nef", ImportWarningCode::DngFailed)]);
        assert_eq!(only.summary(), format!("{}: 1", super::tr("Raws imported without their DNG")));
        assert!(!only.intro().contains(super::tr("With settings that didn't carry over")));
    }

    /// A synchronize run that added nothing but read sidecars with unreadable settings says no photo was imported (an import's
    /// report counts at least the photos with warnings; a sync's warnings can be about photos that were already there), and
    /// its warnings join an earlier import's report instead of replacing it.
    #[test]
    fn a_sync_report_counts_what_it_imported_and_keeps_the_last_imports_report() {
        let unreadable = |p: &str| warning(p, ImportWarningCode::SettingsUnreadable);
        let sync = super::Report::for_sync(0, &[unreadable("/a/1.nef"), unreadable("/a/2.nef"), unreadable("/a/3.nef")]);
        assert_eq!(sync.photos(), 3);
        assert!(sync.intro().starts_with(&format!("{}: 0", super::tr("Photos imported"))), "{}", sync.intro());
        // the same warnings from an import are for photos it added, so the count is at least 3
        let import = super::Report::new(0, &[unreadable("/a/1.nef"), unreadable("/a/2.nef"), unreadable("/a/3.nef")]);
        assert!(import.intro().starts_with(&format!("{}: 3", super::tr("Photos imported"))), "{}", import.intro());

        // an import's report with 5 photos, 2 with unmapped XMP; then a sync that added 1 and read sidecars of 2 others
        // (one of them already listed) with unreadable settings
        let mut last =
            super::Report::new(5, &[warning("/a/x.nef", ImportWarningCode::UnmappedXmp), warning("/a/y.nef", ImportWarningCode::UnmappedXmp)]);
        last.absorb(super::Report::for_sync(1, &[unreadable("/a/y.nef"), unreadable("/a/z.nef")]));
        assert!(last.intro().starts_with(&format!("{}: 6", super::tr("Photos imported"))), "{}", last.intro());
        assert_eq!(last.photos(), 3, "x, y, z: the import's warnings are still there");
        assert!(last.groups.iter().any(|g| g.kind == super::Kind::Xmp && g.photos.len() == 2));
        assert!(last.groups.iter().any(|g| g.kind == super::Kind::Settings && g.photos.len() == 2));
        // the same sync read again adds no photo to a group and no import
        last.absorb(super::Report::for_sync(0, &[unreadable("/a/y.nef"), unreadable("/a/z.nef")]));
        assert_eq!((last.imported, last.photos()), (6, 3));
    }

    /// A file imported in place of a plug-in's replacement that failed has its own group, and the
    /// summary says so without counting it as settings that didn't carry over.
    #[test]
    fn a_failed_replacement_is_its_own_group() {
        let r = super::Report::new(2, &[warning("/a/1.nef", ImportWarningCode::ReplacementFailed)]);
        assert!(r.groups.iter().all(|g| g.kind == super::Kind::Replacement));
        assert_eq!(r.summary(), format!("{}: 1", super::tr("Photos imported without a plug-in's replacement")));
        assert!(!r.intro().contains(super::tr("With settings that didn't carry over")));
        let mut both = vec![warning("/a/2.nef", ImportWarningCode::UnmappedXmp)];
        both.push(warning("/a/1.nef", ImportWarningCode::ReplacementFailed));
        let r = super::Report::new(2, &both);
        assert!(r.summary().starts_with(super::tr("Photos with settings that didn't carry over")), "{}", r.summary());
        assert_eq!(r.photos(), 2);
    }

    /// The app's own saved settings that could not be read whole are their own group, titled and explained as that (not as
    /// "settings from another editor"), the dropped keys are listed, and the summary and intro say so without counting it as
    /// settings that didn't carry over.
    #[test]
    fn unreadable_saved_settings_are_their_own_group() {
        let mut w = warning("/a/1.nef", ImportWarningCode::SettingsUnreadable);
        w.fields = vec!["lc:settings.light".into()];
        let r = super::Report::new(2, std::slice::from_ref(&w));
        assert_eq!(r.groups.len(), 1);
        let g = &r.groups[0];
        assert_eq!(g.kind, super::Kind::Settings);
        assert_eq!(g.title, super::tr("Saved settings not fully read"));
        assert!(g.note.contains("lc:settings.light (1)"), "{}", g.note);
        assert_ne!(g.title, super::tr("Settings with no equivalent here"), "not the other editors' group");
        assert_eq!(r.summary(), format!("{}: 1", super::tr("Photos whose saved settings were not fully read")));
        assert!(!r.intro().contains(super::tr("With settings that didn't carry over")), "{}", r.intro());
        assert!(r.intro().contains(super::tr("Photos whose saved settings were not fully read")));
        // beside another editor's unmapped settings: two groups, each photo counted in its own
        let mut both = vec![warning("/a/2.nef", ImportWarningCode::UnmappedXmp)];
        both.push(w);
        let r = super::Report::new(2, &both);
        assert_eq!(r.groups.len(), 2);
        assert_eq!(
            r.summary(),
            format!(
                "{}: 1 · {}: 1",
                super::tr("Photos with settings that didn't carry over"),
                super::tr("Photos whose saved settings were not fully read")
            )
        );
    }

    /// An import that only skipped duplicates keeps an earlier import's warnings in the report it
    /// opens, with this import's files and not those of the skipping import before it.
    #[test]
    fn skipped_duplicates_keep_the_earlier_warnings_in_reach() {
        let mut app = crate::LccApp::new(lcc_engine::Session::new(), crate::Services::default());
        super::record(&mut app, 2, &[warning("/a/1.nef", ImportWarningCode::UnmappedXmp)], false);
        for path in ["/card/x.nef", "/card/y.nef"] {
            super::record_import(&mut app, 0, &[], &[(path.to_string(), None)], &[]);
        }
        let r = app.import_report.as_ref().expect("a report");
        let of = |kind| r.groups.iter().filter(|g| g.kind == kind).flat_map(|g| g.photos.iter().map(|p| p.0.as_str())).collect::<Vec<_>>();
        assert!(r.open);
        assert_eq!(of(super::Kind::Xmp), ["/a/1.nef"]);
        assert_eq!(of(super::Kind::Duplicate), ["/card/y.nef"]);
        assert!(r.intro().starts_with(&format!("{}: 2", super::tr("Photos imported"))), "{}", r.intro());
    }

    #[test]
    fn short_paths_keep_the_file_and_its_folders() {
        assert_eq!(super::short_path("/Volumes/Photography/Photo Container/2026/10-09 - Duluth/DSC_0675.NEF"), "…/2026/10-09 - Duluth/DSC_0675.NEF");
        assert_eq!(super::short_path(r"D:\Photos\2026\a.nef"), "…/Photos/2026/a.nef");
        assert_eq!(super::short_path("/a/b.png"), "/a/b.png");
    }
}
