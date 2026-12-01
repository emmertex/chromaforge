//! A plug-in's `folder` setting is chosen only by the user, in the folder picker: a `path` sent to
//! `plugins.chooseFolder` from anywhere else (an agent on the control channel) grants nothing,
//! before the picker opens, while it is up, or after it was cancelled.

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(10);
const ID: &str = "test.uichoose";

type Answers = Arc<Mutex<Vec<mpsc::Sender<crate::pick::PickResult>>>>;

/// A plug-in with a writable `folder` setting `out`, answering every command with null.
fn module() -> Vec<u8> {
    let manifest = format!(
        r#"{{"id":"{ID}","name":"Choose Test","version":"1.0.0","requires":["folderSettings"],"settings":[{{"key":"out","label":"Out","type":"folder","write":true}}]}}"#
    );
    let reply = "null";
    let esc = |s: &str| s.replace('"', "\\\"");
    let src = format!(
        r#"(module (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 4096) "{reply}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const {rl}) (i64.const 32)) (i64.const 4096))))"#,
        m = esc(&manifest),
        ml = manifest.len(),
        rl = reply.len()
    );
    wat::parse_str(&src).unwrap()
}

/// The folders granted to the test plug-in now.
fn granted() -> Vec<String> {
    let g = lcc_engine::cmd::plugins::manager();
    let p = g.as_ref().and_then(|m| m.get(ID));
    p.map(|p| p.effective().fs.into_iter().map(|r| r.path).collect()).unwrap_or_default()
}

fn choose(h: &mut Headless, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": "plugins.chooseFolder", "params": params}), T);
    for _ in 0..3 {
        h.step();
    }
    r
}

#[test]
fn only_the_pickers_answer_chooses_a_folder() {
    lcc_engine::cmd::plugins::use_in_memory_manager();
    {
        let mut g = lcc_engine::cmd::plugins::manager();
        let m = g.as_mut().unwrap();
        let _ = m.uninstall(ID);
        m.install_bytes(&module(), None, false).unwrap();
    }
    let dir = std::env::temp_dir().join(format!("lcc-ui-choose-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let path = dir.display().to_string();
    let other = std::env::temp_dir().canonicalize().unwrap().display().to_string();

    let mut h = Headless::new(LccApp::new(lcc_engine::Session::new(), Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    let answers: Answers = Default::default();
    let a = answers.clone();
    h.app.services.picker = Some(Box::new(move |_req| {
        let (tx, rx) = mpsc::channel();
        a.lock().unwrap().push(tx);
        Ok(rx)
    }));
    h.settle(T);

    // a path out of nowhere
    let r = choose(&mut h, json!({"id": ID, "key": "out", "path": other}));
    assert_ne!(r["ok"], true, "{r}");
    assert!(granted().is_empty());

    // the picker is up: a path sent meanwhile (even with a made-up token) is refused
    let r = choose(&mut h, json!({"id": ID, "key": "out", "label": "Out", "write": true}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(answers.lock().unwrap().len(), 1, "the folder picker is up");
    for p in [json!({"id": ID, "key": "out", "path": other}), json!({"id": ID, "key": "out", "path": other, "pick": "0".repeat(32)})] {
        let r = choose(&mut h, p);
        assert_ne!(r["ok"], true, "{r}");
    }
    assert!(granted().is_empty(), "nothing granted but the user's pick");

    // the user's answer is taken
    answers.lock().unwrap()[0].send(Ok(vec![path.clone()])).unwrap();
    h.settle(T);
    assert_eq!(granted(), vec![path.clone()]);

    // and only once: after it, a path sent again is refused
    let r = choose(&mut h, json!({"id": ID, "key": "out", "path": other}));
    assert_ne!(r["ok"], true, "{r}");
    assert_eq!(granted(), vec![path]);

    let _ = lcc_engine::cmd::plugins::manager().as_mut().unwrap().uninstall(ID);
    let _ = std::fs::remove_dir_all(&dir);
}
