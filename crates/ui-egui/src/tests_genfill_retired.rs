//! A generative fill choice saved by an older version can name a service that is no longer offered. Fill Edges then
//! sends nothing until the person has been told which service it would use instead.

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::ViewMode;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

/// A stand-in for every service: it counts who calls, and hangs up.
fn service() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            count.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });
    (base, calls)
}

fn run(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.settle(T);
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
}

#[test]
fn fill_edges_names_the_service_it_would_use_before_sending_for_a_retired_saved_one() {
    let dir = lcc_testkit::TempDir::new("genfill-retired");
    let (base, calls) = service();
    let services = Services { png: None, ..Default::default() };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1400.0, 900.0], 1.0);
    h.app.session.genfill.keys = lcc_engine::genfill::key_store(Some(dir.join("genfill-keys.json")));
    h.app.session.genfill.mock = Some(base);
    lcc_engine::genfill_send::set_key_by_user(&mut h.app.session, "openai", Some("test-genfill-key-0123456789")).unwrap();
    h.app.session.genfill_consent("openai", true).unwrap();
    h.app.ui.view = ViewMode::Detail;
    run(&mut h, "panel.crop", json!({}));
    click(&mut h, "check:cropExtend");
    run(&mut h, "crop.set", json!({"rect": [-0.2, 0.0, 1.0, 1.0]}));
    // as saved by a version that offered it
    h.app.ui.genfill_provider = "stability".into();

    click(&mut h, "button:fillEdgesGenerative");
    // read now: a message goes after a while
    let said: Vec<String> = h.app.ui.toasts.iter().map(|t| t.text.clone()).collect();
    assert!(!h.step_until(Duration::from_secs(2), |_| calls.load(Ordering::SeqCst) > 0), "the first press sends nothing");
    assert!(!h.app.session.edge_fill.running());
    assert!(said.iter().any(|t| t.contains("Stability AI") && t.contains("OpenAI")), "{said:?}");

    click(&mut h, "button:fillEdgesGenerative");
    assert!(
        h.step_until(T, |h| matches!(h.app.ui.dialog, Some(crate::state::Dialog::GenfillSend { .. }))),
        "the second press shows what would be sent"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0, "and sends nothing itself");
}

/// Someone whose only service was the retired one is told so, not only that none is set up.
#[test]
fn with_only_a_retired_service_each_way_in_says_it_is_no_longer_offered() {
    let dir = lcc_testkit::TempDir::new("genfill-retired-only");
    let services = Services { png: None, ..Default::default() };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1400.0, 900.0], 1.0);
    h.app.session.genfill.keys = lcc_engine::genfill::key_store(Some(dir.join("genfill-keys.json")));
    h.app.ui.view = ViewMode::Detail;
    run(&mut h, "panel.crop", json!({}));
    click(&mut h, "check:cropExtend");
    run(&mut h, "crop.set", json!({"rect": [-0.2, 0.0, 1.0, 1.0]}));
    let notice = "Stability AI is no longer offered";
    let shown = |h: &mut Headless| {
        h.settle(T);
        h.painted_text().iter().any(|t| t.contains(notice))
    };
    let settings = |h: &mut Headless| h.app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "genfill".into() });

    // never chosen: nothing is said about it
    settings(&mut h);
    assert!(!shown(&mut h), "settings, never chosen");

    h.app.ui.genfill_provider = "stability".into();
    h.app.ui.dialog = None;
    h.settle(T);
    click(&mut h, "button:fillEdgesGenerative");
    assert!(h.app.ui.toasts.iter().any(|t| t.text.contains(notice)), "Fill Edges says so");
    h.app.ui.toasts.clear();
    assert!(shown(&mut h), "the settings it opens say so");

    h.app.ui.dialog = None;
    h.app.ui.right = crate::state::RightPanel::Remove;
    h.app.ui.tool = "generate".into();
    h.app.ui.remove_tool = "generate".into();
    assert!(shown(&mut h), "the Remove panel says so");
}

/// The price line is for what Generate would send now, not for what it would have sent before an edit that leaves the
/// selected area as it was.
#[test]
fn the_estimate_follows_an_edit_elsewhere_on_the_photo() {
    let dir = lcc_testkit::TempDir::new("genfill-estimate");
    let services = Services { png: None, ..Default::default() };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1400.0, 900.0], 1.0);
    h.app.session.genfill.keys = lcc_engine::genfill::key_store(Some(dir.join("genfill-keys.json")));
    h.app.session.genfill.mock = Some(service().0);
    lcc_engine::genfill_send::set_key_by_user(&mut h.app.session, "openai", Some("test-genfill-key-0123456789")).unwrap();
    h.app.session.genfill_consent("openai", true).unwrap();
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.genfill_provider = "openai".into();
    h.app.ui.right = crate::state::RightPanel::Remove;
    h.app.ui.tool = "generate".into();
    h.app.ui.remove_tool = "generate".into();
    for at in [0.3, 0.7] {
        run(&mut h, "spot.add", json!({"mode": "generate", "points": [[at, at]], "size": 0.02}));
    }
    run(&mut h, "spot.select", json!({"index": 0}));
    let requests = |h: &mut Headless, n: &str| {
        h.settle(T);
        let text = h.painted_text();
        assert!(text.iter().any(|t| t.contains(n)), "want {n:?} in {text:?}");
    };
    requests(&mut h, "2 request(s)");
    run(&mut h, "spot.delete", json!({"index": 1}));
    run(&mut h, "spot.select", json!({"index": 0}));
    requests(&mut h, "1 request(s)");
}
