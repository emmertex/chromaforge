//! Worker threads that a person waits for hold an activity row while they run and none once they end
//! (`docs/background-tasks.md`). Each test holds the worker still, so the row is seen while it runs.
#![cfg(not(target_arch = "wasm32"))]

use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::Session;
use crate::tests_immich::{Fake, KEY, pump_until, scratch, serve, session};

/// A TCP front for a server that takes each connection but forwards nothing until the gate opens: a server that
/// is slow to answer, for as long as the test says.
fn gated(target: &str, gate: Arc<AtomicBool>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let target = target.trim_start_matches("http://").to_string();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let (target, gate) = (target.clone(), gate.clone());
            std::thread::spawn(move || {
                while !gate.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let Ok(server) = TcpStream::connect(&target) else { return };
                let (mut c2, s2) = (client.try_clone().unwrap(), server.try_clone().unwrap());
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut c2, &mut s2.try_clone().unwrap());
                    let _ = s2.shutdown(std::net::Shutdown::Write);
                });
                let (mut s3, mut c3) = (server, client);
                let _ = std::io::copy(&mut s3, &mut c3);
            });
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn rows(s: &Session) -> Vec<(&'static str, String)> {
    s.activity.list().into_iter().map(|t| (t.kind, t.label)).collect()
}

/// Wait (at most 10 s) until no row is left.
fn rows_end(s: &Session) {
    let t = Instant::now();
    while !s.activity.list().is_empty() {
        assert!(t.elapsed() < Duration::from_secs(10), "the row never ended: {:?}", rows(s));
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn connecting_to_immich_holds_a_row_until_the_answer_arrives() {
    let (url, _) = serve(Fake::default());
    let gate = Arc::new(AtomicBool::new(false));
    let front = gated(&url, gate.clone());
    let mut s = session();
    let r = s.execute("immich.connect", &json!({"url": front, "apiKey": KEY, "background": true})).unwrap();
    assert_eq!(r["started"], true, "{r}");
    assert_eq!(rows(&s), [("immich", "Connecting to Immich".to_string())], "the row is there while the server hasn't answered");
    gate.store(true, Ordering::Relaxed);
    pump_until(&mut s, |_, v| v["connecting"] == false);
    rows_end(&s);
}

#[test]
fn checking_an_immich_server_holds_a_row_until_the_answer_arrives() {
    let (url, _) = serve(Fake::default());
    let gate = Arc::new(AtomicBool::new(true));
    let front = gated(&url, gate.clone());
    let mut s = session();
    assert_eq!(s.execute("immich.connect", &json!({"url": front, "apiKey": KEY})).unwrap()["ok"], true);
    assert!(rows(&s).is_empty());
    gate.store(false, Ordering::Relaxed);
    s.execute("immich.status", &json!({"check": true, "background": true})).unwrap();
    assert_eq!(rows(&s), [("immich", "Checking the Immich server".to_string())], "the row is there while the server hasn't answered");
    gate.store(true, Ordering::Relaxed);
    pump_until(&mut s, |_, v| v["checking"].as_array().is_some_and(Vec::is_empty));
    rows_end(&s);
}

#[test]
fn unlocking_the_key_file_holds_a_row_while_the_key_is_derived() {
    let dir = scratch("rows-keyfile");
    let mut s = Session::new().with_fs();
    s.remote.secrets_file = Some(dir.join("credentials.enc"));
    s.remote.credentials_prefs = Some(dir.join("credentials.json"));
    s.execute("credentials.useStore", &json!({"store": "file"})).unwrap();
    let r = s.execute("credentials.unlock", &json!({"passphrase": "correct horse battery", "background": true})).unwrap();
    assert_eq!(r["started"], true, "{r}");
    // (the key derivation is deliberately slow, so the worker is still at it when the call returns: the one timing
    // assumption in this file)
    assert_eq!(rows(&s), [("credentials", "Unlocking the key file".to_string())]);
    pump_until(&mut s, |_, v| v["unlocking"] == false);
    rows_end(&s);
}

/// The Quit side of both rows is `Cancel::Drop`: nothing to ask, and the log still names the task.
#[test]
fn the_rows_lose_nothing_when_cut_off() {
    let (url, _) = serve(Fake::default());
    let gate = Arc::new(AtomicBool::new(false));
    let front = gated(&url, gate.clone());
    let mut s = session();
    s.execute("immich.connect", &json!({"url": front, "apiKey": KEY, "background": true})).unwrap();
    assert!(s.activity.running_must_finish().is_empty(), "a probe loses nothing: Quit doesn't ask");
    assert_eq!(s.activity.list().len(), 1, "but it is still listed, so the log names it");
    gate.store(true, Ordering::Relaxed);
}
