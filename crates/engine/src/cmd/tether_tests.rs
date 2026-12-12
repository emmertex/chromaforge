//! Native tethering through the commands, against the simulated PTP camera. The connected
//! camera is process-wide, so everything runs in one test.

use serde_json::json;

use super::Outcome;
use crate::Session;

#[test]
fn simulated_camera_captures_downloads_and_imports() {
    // removed when the test ends, after the session (declared after it)
    let root = lcc_testkit::TempDir::new("lcc-tether-native");
    let mut s = Session::new().with_fs();

    // no library on disk: refused before touching a camera
    assert!(s.execute("tether.connect", &json!({"device": "sim"})).is_err());
    s.open_library(root.join("lib"), false).unwrap();

    // an unknown device says to fall back to studio capture
    let e = s.execute("tether.connect", &json!({"device": "nonsense"})).unwrap_err().to_string();
    assert!(e.contains("studio capture"), "{e}");
    assert!(s.execute("tether.capture", &json!({})).is_err());

    let cam = s.execute("tether.connect", &json!({"device": "sim", "session": "Shoot", "sameAsPrevious": true})).unwrap();
    assert_eq!(cam["name"], "Simulated PTP Camera");
    assert_eq!(cam["canCapture"], true);
    assert_eq!(cam["readouts"][0]["label"], "1/250");
    // the connection holds a row in the activity stack
    let rows = s.activity.list();
    assert!(rows.iter().any(|t| t.kind == "tether" && t.label.contains("Simulated") && t.cancellable), "{rows:?}");
    let ses = s.execute("tether.status", &json!({})).unwrap();
    assert_eq!(ses["name"], "Shoot");
    assert!(ses["folder"].as_str().unwrap().contains("Tethered"));

    // settings
    let st = s.execute("tether.camera.set", &json!({"setting": "aperture", "value": "f/8"})).unwrap();
    assert_eq!(st["readouts"][1]["label"], "f/8");
    assert!(s.execute("tether.camera.set", &json!({"setting": "iso", "value": "ISO 7"})).is_err());

    // capture from the app: downloaded, imported, selected
    let r = s.execute("tether.capture", &json!({})).unwrap();
    assert_eq!(r["files"].as_array().unwrap().len(), 1, "{r}");
    let first = lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    assert_eq!(s.selection.active, Some(first));
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();

    // the camera's own shutter: picked up by the scans, same develop settings as the previous shot
    s.execute("tether.simShoot", &json!({})).unwrap();
    // another session's studio-capture scan (same process) leaves the camera's shot alone
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    assert!(lcc_tether::link::poll(&other).unwrap().is_empty());
    let mut imported = Vec::new();
    for _ in 0..3 {
        let r = s.execute("tether.scan", &json!({})).unwrap();
        imported.extend(r["imported"].as_array().unwrap().iter().filter_map(|v| v.as_u64()));
    }
    assert_eq!(imported.len(), 1);
    let second = lcc_catalog::PhotoId(imported[0]);
    assert!((s.develop_of(second).unwrap().light.exposure - 0.5).abs() < 1e-6);

    // delete from card
    s.execute("tether.camera.set", &json!({"deleteFromCard": true})).unwrap();
    s.execute("tether.capture", &json!({})).unwrap();
    assert_eq!(s.execute("tether.camera", &json!({})).unwrap()["downloaded"], 3);

    // live view: not on a generic camera, yes on the Nikon-like one
    assert!(s.execute("tether.liveView", &json!({})).is_err());
    s.execute("tether.connect", &json!({"device": "sim-nikon"})).unwrap();
    let lv = s.execute("tether.liveView", &json!({})).unwrap();
    assert_eq!((lv["width"].as_u64(), lv["height"].as_u64()), (Some(96), Some(64)));

    s.execute("tether.disconnect", &json!({})).unwrap();
    assert!(s.execute("tether.camera", &json!({})).unwrap().is_null());
    assert!(!s.activity.list().iter().any(|t| t.kind == "tether"));

    // cancelling the row disconnects at the next scan
    s.execute("tether.connect", &json!({"device": "sim"})).unwrap();
    let id = s.activity.list().iter().find(|t| t.kind == "tether").unwrap().id;
    s.activity.cancel(id).unwrap();
    let r = s.execute("tether.scan", &json!({})).unwrap();
    assert!(r["error"].as_str().unwrap_or("").contains("cancelled"), "{r}");
    assert!(s.execute("tether.camera", &json!({})).unwrap().is_null());
    assert!(!s.activity.list().iter().any(|t| t.kind == "tether"));
}

/// A session whose shots `paths` were taken and failed once (so the next failure is the second).
fn failed_once(paths: &[&str]) -> (lcc_tether::StudioSession, Vec<String>) {
    let mut ses = lcc_tether::StudioSession::new("Shoot", "/in");
    let listing: lcc_tether::Listing = paths.iter().map(|p| (p.to_string(), lcc_watch::Sig::sized(5))).collect();
    ses.fresh(&listing);
    let taken = ses.fresh(&listing);
    let paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
    assert_eq!(taken, paths);
    (ses, paths)
}

/// What the user is told of an import, and when: a whole-batch failure on its first try only, its
/// give-up, shots that failed on their own (named, at most three), and shots given up on; nothing
/// for a quiet retry or a success.
#[test]
fn what_an_import_says_to_the_user() {
    let (mut ses, shots) = failed_once(&["/in/a.cr3"]);
    // the first failure
    let o = Outcome::failed_as_a_whole("no space left", shots.clone());
    let gave_up = ses.retry(&shots);
    assert!(gave_up.is_empty());
    let m = o.message(&ses, &gave_up).expect("said on the first failure");
    assert!(m.contains("no space left") && m.contains("tried again"), "{m}");
    assert_eq!(o.fields(&gave_up)["retrying"], json!(1));
    // the second failure waits and is quiet
    let (mut ses2, shots2) = failed_once(&["/in/a.cr3"]);
    ses2.retry(&shots2);
    ses2.fresh_at(&[("/in/a.cr3".to_string(), lcc_watch::Sig::sized(5))], std::time::SystemTime::now() + std::time::Duration::from_secs(60));
    let again =
        ses2.fresh_at(&[("/in/a.cr3".to_string(), lcc_watch::Sig::sized(5))], std::time::SystemTime::now() + std::time::Duration::from_secs(61));
    assert_eq!(again, shots2);
    let g = ses2.retry(&shots2);
    assert_eq!(ses2.attempts("/in/a.cr3"), 2);
    assert_eq!(Outcome::failed_as_a_whole("no space left", shots2).message(&ses2, &g), None, "a retry in between is quiet");
    // given up on: said, with how to go on
    let (mut ses3, shots3) = failed_once(&["/in/a.cr3"]);
    let o = Outcome::failed_as_a_whole("no space left", shots3.clone());
    let m = o.message(&ses3, &shots3).expect("said when given up");
    assert!(m.contains("given up on 1 shots after") && m.contains("by hand"), "{m}");
    assert_eq!(o.fields(&shots3)["gaveUp"], json!(shots3));
    assert!(o.fields(&shots3).get("retrying").is_none(), "given up on is not retrying");
    // a failure with nothing left to try again (the shots are in): said as it is
    assert_eq!(Outcome::failed_as_a_whole("album: empty name", vec![]).message(&ses3, &[]), Some("album: empty name".into()));
    ses3.done(&shots3);

    // shots that failed on their own: named, three at most
    let report = json!({"imported": [1], "failed": [["/in/a.cr3", "unreadable"], ["/in/b.cr3", "short"], ["/in/c.cr3", "x"], ["/in/d.cr3", "y"]]});
    let o = Outcome::imported(&report, vec![]);
    let m = o.message(&ses3, &[]).unwrap();
    assert!(m.starts_with("4 shot(s) could not be imported (a.cr3: unreadable; b.cr3: short; c.cr3: x and 1 more)"), "{m}");
    assert_eq!(o.fields(&[])["failed"].as_array().map(Vec::len), Some(4), "passed on whole");
    // one a drive kept out is retried, not reported as a failure of its own
    let report = json!({"failed": [["/in/a.cr3", "drive"], ["/in/b.cr3", "unreadable"]],
        "interrupted": [{"path": "/in/a.cr3", "why": "volumeNotResponding"}], "still_copying": ["/in/c.cr3"]});
    let retry = super::super::library::retryable_files(&report);
    assert_eq!(retry, ["/in/c.cr3", "/in/a.cr3"]);
    let o = Outcome::imported(&report, retry);
    let m = o.message(&ses3, &[]).unwrap();
    assert!(m.contains("1 shot(s)") && m.contains("b.cr3") && !m.contains("a.cr3"), "{m}");
    assert_eq!(o.fields(&[])["retrying"], json!(2));
    // nothing to say for a clean import
    assert_eq!(Outcome::imported(&json!({"imported": [1], "failed": []}), vec![]).message(&ses3, &[]), None);
}
