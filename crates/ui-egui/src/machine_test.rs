use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, channel};

use lcc_engine::activity::{Cancel, TaskGuard};
use lcc_engine::machine_test::{MachineReport, TestOptions};

use crate::LccApp;
use crate::state::AppSettings;

pub struct MachineTask {
    rx: Receiver<Result<MachineReport, String>>,

    _guard: TaskGuard,
}

pub fn apply(st: &AppSettings) {
    lcc_engine::export::set_export_lanes(lanes(st));
    lcc_engine::export::set_export_gpu(!st.export_cpu_only);
    lcc_engine::export::set_export_cards(st.export_cards);

    lcc_engine::export::set_export_mix(!st.export_cpu_only && st.machine_test.as_ref().is_some_and(|m| m.mix));
    lcc_engine::gpu::set_batch_limits(Some(u64::from(st.gpu_export_mb) << 20).filter(|b| *b > 0), gpu_jobs(st));
}

pub fn lanes(st: &AppSettings) -> Option<usize> {
    let tested = st.machine_test.as_ref().map(|m| m.lanes).filter(|n| *n > 0);
    Some(st.export_lanes as usize).filter(|n| *n > 0).or(tested)
}

fn gpu_jobs(st: &AppSettings) -> Option<usize> {
    let tested = st.machine_test.as_ref().map(|m| m.gpu_jobs).filter(|n| *n > 0);
    Some(st.gpu_export_jobs as usize).filter(|j| *j > 0).or(tested)
}

pub fn adopt(st: &mut AppSettings, r: &MachineReport) {
    st.export_lanes = 0;
    st.export_cpu_only = !r.use_gpu && r.gpu.is_some();
    st.gpu_export_jobs = 0;
    st.gpu_export_mb = 0;
    st.machine_test = Some(r.clone());
}

fn sample_paths(app: &LccApp, n: usize) -> Vec<String> {
    let mut v: Vec<String> = app
        .session
        .catalog
        .photos()
        .filter(|p| p.kind == lcc_engine::catalog::MediaKind::Raw)
        .filter_map(|p| match &p.source {
            lcc_engine::catalog::Source::File { path } if std::path::Path::new(path).is_file() => Some(path.clone()),
            _ => None,
        })
        .collect();
    let keep = v.len().saturating_sub(n);
    v.drain(..keep);
    v
}

pub fn running(app: &LccApp) -> bool {
    app.machine.is_some()
}

pub fn start(app: &mut LccApp) -> Result<(), String> {
    if app.machine.is_some() {
        return Err(crate::i18n::tr("The test is already running").to_string());
    }
    if app.export.is_some() {
        return Err(crate::i18n::tr("Wait for the export to finish, then test this computer").to_string());
    }
    let paths = sample_paths(app, 4);
    let guard = app.session.activity.start("benchmark", "Testing this computer", Cancel::Yes);
    let cancel = guard.cancel_flag();
    let row = guard.handle();
    let (tx, rx) = channel();
    let work = move || {
        let r = run(paths, &mut |done, total, what| {
            row.progress(done as u64, total as u64);
            row.detail(what);
            !cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed))
        });
        let _ = tx.send(r);
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new().name("machine-test".into()).spawn(work).map_err(|e| e.to_string())?;
    #[cfg(target_arch = "wasm32")]
    work();
    app.machine = Some(MachineTask { rx, _guard: guard });
    Ok(())
}

fn run(paths: Vec<String>, progress: &mut dyn FnMut(usize, usize, &str) -> bool) -> Result<MachineReport, String> {
    let what = || "the test".to_string();
    lcc_engine::guard::catch(&what(), || lcc_engine::machine_test::run_test(&TestOptions { paths, ..Default::default() }, progress)).and_then(|r| r)
}

pub fn poll(app: &mut LccApp, ctx: &egui::Context) {
    let Some(task) = &app.machine else { return };
    let r = match task.rx.try_recv() {
        Ok(r) => r,
        Err(std::sync::mpsc::TryRecvError::Empty) => {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
            return;
        }
        Err(std::sync::mpsc::TryRecvError::Disconnected) => Err("the test stopped unexpectedly".into()),
    };
    app.machine = None;
    match r {
        Ok(report) => {
            adopt(&mut app.ui.settings, &report);
            apply(&app.ui.settings);
            app.toast(ctx, crate::i18n::tr(&report.summary).to_string());
        }
        Err(e) if e == "cancelled" => app.toast(ctx, crate::i18n::tr("Test stopped: the settings are as they were.").to_string()),
        Err(e) => app.toast_error(ctx, format!("{}: {e}", crate::i18n::tr("Test my machine failed"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_becomes_the_install_settings() {
        let mut st = AppSettings::default();
        let r = MachineReport {
            lanes: 8,
            use_gpu: false,
            gpu: Some("Card".into()),
            gpu_jobs: 2,
            summary: "Exports about 9 photos a minute".into(),
            ..Default::default()
        };
        st.export_lanes = 16;
        adopt(&mut st, &r);

        assert_eq!((st.export_lanes, st.export_cpu_only, st.gpu_export_jobs, st.gpu_export_mb), (0, true, 0, 0));
        assert_eq!((lanes(&st), gpu_jobs(&st)), (Some(8), Some(2)));

        st.export_lanes = 6;
        assert_eq!(lanes(&st), Some(6));
        st.export_lanes = 0;
        assert_eq!(st.machine_test.as_ref().map(|m| m.summary.as_str()), Some("Exports about 9 photos a minute"));

        adopt(&mut st, &MachineReport { lanes: 4, use_gpu: false, gpu: None, ..Default::default() });
        assert!(!st.export_cpu_only);

        let json = serde_json::to_value(&st).unwrap();
        let back: AppSettings = serde_json::from_value(json).unwrap();
        assert_eq!(lanes(&back), Some(4));
        let old: AppSettings = serde_json::from_value(serde_json::json!({"gpu": true, "machineTest": "garbage", "exportLanes": "x"})).unwrap();
        assert_eq!((old.export_lanes, old.machine_test.is_none()), (0, true));

        st.export_cards = lcc_engine::export::ExportCards::Second;
        let back: AppSettings = serde_json::from_value(serde_json::to_value(&st).unwrap()).unwrap();
        assert_eq!(back.export_cards, lcc_engine::export::ExportCards::Second);
        let old: AppSettings = serde_json::from_value(serde_json::json!({"exportCards": "nonsense"})).unwrap();
        assert_eq!(old.export_cards, lcc_engine::export::ExportCards::Both);
        apply(&back);
        assert_eq!(lcc_engine::export::export_cards(), lcc_engine::export::ExportCards::Second);
        apply(&AppSettings::default());
        assert_eq!(lcc_engine::export::export_cards(), lcc_engine::export::ExportCards::Both);
    }
}
