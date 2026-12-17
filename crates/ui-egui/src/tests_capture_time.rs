use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(60);

fn set_captured(h: &mut Headless, id: lcc_catalog::PhotoId, t: &str) {
    h.app.session.catalog.apply(lcc_catalog::Op::SetCaptured { id, captured: Some(t.into()) }).unwrap();
}

fn painted(h: &Headless, part: &str) -> bool {
    h.painted_text().iter().any(|t| t.contains(part))
}

fn toast(h: &Headless) -> String {
    h.app.ui.toast().map(|t| t.text.clone()).unwrap_or_default()
}

fn open(h: &mut Headless, ids: &[lcc_catalog::PhotoId], active: lcc_catalog::PhotoId) {
    let ids: Vec<u64> = ids.iter().map(|id| id.0).collect();
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": ids, "active": active.0}}), T);
    let r = h.request("ui.menu.invoke", json!({"id": "dialog.captureTime"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

fn demo() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    Headless::new(app, [1300.0, 900.0], 1.0)
}

fn fresh(h: &mut Headless) {
    h.app.ui.dialog = None;
    h.app.ui.toasts.clear();
    h.step();
    h.step();
}

#[test]
fn edit_capture_time_handles_unreadable_and_partial_capture_times() {
    let mut h = demo();

    {
        let id = h.app.session.visible_cloned()[0];
        set_captured(&mut h, id, "2026-01-01T10:00:00");
        open(&mut h, &[id], id);
        match &mut h.app.ui.dialog {
            Some(Dialog::CaptureTime { mode, hours, .. }) => {
                *mode = "shift".into();
                *hours = 1;
            }
            other => panic!("Edit Capture Time is not open: {other:?}"),
        }
        h.settle(SETTLE);
        assert!(painted(&h, "2026-01-01 10:00:00 → 2026-01-01 11:00:00"), "a readable time previews its shift: {:?}", h.painted_text());

        let bad = "2026-01-01T10:00:00 and more";
        set_captured(&mut h, id, bad);
        h.settle(SETTLE);
        assert!(painted(&h, "can't be read"), "the preview says the photo's time can't be read: {:?}", h.painted_text());
        assert!(!painted(&h, "Enter a date"), "no date was typed, so the preview doesn't ask for one: {:?}", h.painted_text());

        let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
        assert_eq!(r["ok"], true, "{r}");

        h.step_until(SETTLE, |h| !toast(h).is_empty());
        assert!(h.app.ui.dialog.is_none(), "OK closes the dialog");
        let toast = toast(&h);
        assert!(toast.contains("can't be read"), "OK says the photo was left as it was: {toast:?}");
        assert_eq!(h.app.session.catalog.photo(id).unwrap().captured.as_deref(), Some(bad), "the unreadable time is left as it was");
    }

    {
        fresh(&mut h);
        let ids = h.app.session.visible_cloned();
        let (bad, other) = (ids[0], ids[1]);
        let broken = "2026-01-01T10:00:00 and more";
        set_captured(&mut h, bad, broken);
        set_captured(&mut h, other, "2026-01-01T12:00:00");
        let open_set = |h: &mut Headless, select: &[lcc_catalog::PhotoId]| {
            open(h, select, bad);
            match &mut h.app.ui.dialog {
                Some(Dialog::CaptureTime { mode, time, .. }) => {
                    *mode = "set".into();
                    *time = "2026-01-01 11:00:00".into();
                }
                other => panic!("Edit Capture Time is not open: {other:?}"),
            }
            h.settle(SETTLE);
        };

        open_set(&mut h, &[bad, other]);
        let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
        assert_eq!(r["ok"], true, "{r}");

        h.step_until(SETTLE, |h| !toast(h).is_empty());
        let toast = toast(&h);
        assert!(toast.contains("can't be read"), "OK says why nothing changed: {toast:?}");
        assert!(matches!(h.app.ui.dialog, Some(Dialog::CaptureTime { .. })), "the dialog stays open after the refusal");
        let captured = |h: &Headless, id| h.app.session.catalog.photo(id).unwrap().captured.clone();
        assert_eq!(captured(&h, bad).as_deref(), Some(broken));
        assert_eq!(captured(&h, other).as_deref(), Some("2026-01-01T12:00:00"), "the other photo doesn't move");
        h.request("ui.dialog.cancel", json!({}), T);

        open_set(&mut h, &[bad]);
        let preview = h.painted_text().into_iter().find(|t| t.contains(" → ")).unwrap_or_default();
        assert!(preview.ends_with(" → 2026-01-01 11:00:00"), "the preview shows the time it will get, nothing after: {preview:?}");
        let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        assert!(h.app.ui.dialog.is_none(), "OK closes the dialog");
        assert_eq!(captured(&h, bad).as_deref(), Some("2026-01-01T11:00:00"), "alone, it gets the time typed");
    }

    {
        fresh(&mut h);
        let id = h.app.session.visible_cloned()[0];
        set_captured(&mut h, id, "9999-12-31T12:00:00");
        open(&mut h, &[id], id);
        match &mut h.app.ui.dialog {
            Some(Dialog::CaptureTime { time, .. }) => *time = "yesterday".into(),
            other => panic!("Edit Capture Time is not open: {other:?}"),
        }
        h.settle(SETTLE);
        assert_eq!(h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T)["ok"], true);
        h.settle(SETTLE);
        assert!(toast(&h).contains("not a date"), "OK says the typed time isn't a date: {:?}", toast(&h));
        assert!(
            matches!(&h.app.ui.dialog, Some(Dialog::CaptureTime { time, .. }) if time == "yesterday"),
            "the dialog stays open with what was typed"
        );

        match &mut h.app.ui.dialog {
            Some(Dialog::CaptureTime { mode, days, .. }) => {
                *mode = "shift".into();
                *days = 1;
            }
            other => panic!("Edit Capture Time is not open: {other:?}"),
        }
        h.settle(SETTLE);
        let r = h.request("ui.dialog.confirm", json!({}), T);
        assert_ne!(r["ok"], true, "the shift is refused: {r}");
        assert!(r.to_string().contains("9999"), "{r}");
        assert!(matches!(h.app.ui.dialog, Some(Dialog::CaptureTime { .. })), "ui.dialog.confirm keeps it open too, as the button does");
        assert_eq!(h.app.session.catalog.photo(id).unwrap().captured.as_deref(), Some("9999-12-31T12:00:00"));
    }

    {
        fresh(&mut h);
        let id = h.app.session.visible_cloned()[0];
        set_captured(&mut h, id, "2026-01-01T10:00:00");
        open(&mut h, &[id], id);
        assert!(
            matches!(&h.app.ui.dialog, Some(Dialog::CaptureTime { time, .. }) if time == "2026-01-01 10:00:00"),
            "a readable time is offered: {:?}",
            h.app.ui.dialog
        );
        h.request("ui.dialog.cancel", json!({}), T);

        set_captured(&mut h, id, "2026-01-01T10:0");
        open(&mut h, &[id], id);
        assert!(
            matches!(&h.app.ui.dialog, Some(Dialog::CaptureTime { time, .. }) if time.is_empty()),
            "an unreadable time isn't offered: {:?}",
            h.app.ui.dialog
        );
        assert!(painted(&h, "Enter a date"), "alone, the photo will get the time typed, so the preview asks for one: {:?}", h.painted_text());
    }

    {
        fresh(&mut h);
        let id = h.app.session.visible_cloned()[0];
        set_captured(&mut h, id, "1983-04");
        open(&mut h, &[id], id);
        match &mut h.app.ui.dialog {
            Some(Dialog::CaptureTime { mode, time, .. }) => {
                *mode = "set".into();
                *time = "1983".into();
            }
            other => panic!("Edit Capture Time is not open: {other:?}"),
        }
        h.settle(SETTLE);
        assert!(painted(&h, "April 1983 → 1983"), "the preview shows both at their precision: {:?}", h.painted_text());
        let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(h.app.session.catalog.photo(id).unwrap().captured.as_deref(), Some("1983"));
    }

    {
        fresh(&mut h);
        let ids = h.app.session.visible_cloned();
        let (a, b) = (ids[0], ids[1]);
        set_captured(&mut h, a, "1983-04");
        set_captured(&mut h, b, "2026-01-01T10:00:00");
        open(&mut h, &[a], a);
        match &h.app.ui.dialog {
            Some(Dialog::CaptureTime { time, .. }) => assert_eq!(time, "1983-04", "starts from the date as stated"),
            other => panic!("Edit Capture Time is not open: {other:?}"),
        }
        h.app.ui.dialog = None;
        open(&mut h, &[a, b], a);
        match &mut h.app.ui.dialog {
            Some(Dialog::CaptureTime { mode, time, .. }) => {
                *mode = "set".into();
                *time = "1983".into();
            }
            other => panic!("Edit Capture Time is not open: {other:?}"),
        }
        h.settle(SETTLE);
        assert!(painted(&h, "All 2 selected photos get this date."), "{:?}", h.painted_text());
        assert!(painted(&h, "April 1983 → 1983"), "{:?}", h.painted_text());
        let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
        assert_eq!(r["ok"], true, "{r}");
        for id in [a, b] {
            assert_eq!(h.app.session.catalog.photo(id).unwrap().captured.as_deref(), Some("1983"));
        }
    }

    {
        fresh(&mut h);
        let ids = h.app.session.visible_cloned();
        let (a, b) = (ids[0], ids[1]);
        set_captured(&mut h, a, "1983-04");
        set_captured(&mut h, b, "2026-01-01T10:00:00");
        let broken = "2026-01-01T10:00:00 and more";
        set_captured(&mut h, ids[2], broken);
        open(&mut h, &[a, b, ids[2]], a);
        match &mut h.app.ui.dialog {
            Some(Dialog::CaptureTime { mode, hours, .. }) => {
                *mode = "shift".into();
                *hours = 1;
            }
            other => panic!("Edit Capture Time is not open: {other:?}"),
        }
        h.settle(SETTLE);
        assert!(painted(&h, "year or month alone, with no time to shift"), "{:?}", h.painted_text());
        assert!(!painted(&h, "can't be read"), "{:?}", h.painted_text());
        let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
        assert_eq!(r["ok"], true, "{r}");
        let toast = toast(&h);
        assert!(toast.contains("no time to shift") && toast.contains("can't be read"), "both are named: {toast:?}");
        assert_eq!(h.app.session.catalog.photo(ids[2]).unwrap().captured.as_deref(), Some(broken));
        assert_eq!(h.app.session.catalog.photo(a).unwrap().captured.as_deref(), Some("1983-04"));
        assert_eq!(h.app.session.catalog.photo(b).unwrap().captured.as_deref(), Some("2026-01-01T11:00:00"));
    }

    {
        fresh(&mut h);
        let ids: Vec<_> = h.app.session.visible_cloned().into_iter().take(3).collect();
        let times = ["2026-01-01T10:00:00", "2026-01-02T08:30:00", "2026-02-10T18:45:00"];
        let run = |h: &mut Headless, each: bool| {
            for (id, t) in ids.iter().zip(times) {
                set_captured(h, *id, t);
            }
            open(h, &ids, ids[0]);
            match &mut h.app.ui.dialog {
                Some(Dialog::CaptureTime { mode, time, .. }) => {
                    *mode = "set".into();
                    *time = "2026-05-05 12:00:00".into();
                }
                other => panic!("Edit Capture Time is not open: {other:?}"),
            }
            h.settle(SETTLE);
            assert!(painted(h, "All 3 selected photos move by the same amount."), "{:?}", h.painted_text());
            if each {
                let r = h.request("ui.clickWidget", json!({"id": "captureTimeEach"}), T);
                assert_eq!(r["ok"], true, "the option is offered with several photos: {r}");
                h.settle(SETTLE);
                assert!(painted(h, "All 3 selected photos get this time."), "{:?}", h.painted_text());
            }
            let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
            assert_eq!(r["ok"], true, "{r}");
            h.settle(SETTLE);
            ids.iter().map(|id| h.app.session.catalog.photo(*id).and_then(|p| p.captured.clone()).unwrap_or_default()).collect::<Vec<_>>()
        };
        assert_eq!(run(&mut h, false), ["2026-05-05T12:00:00", "2026-05-06T10:30:00", "2026-06-14T20:45:00"]);
        assert_eq!(run(&mut h, true), ["2026-05-05T12:00:00"; 3]);
    }
}
