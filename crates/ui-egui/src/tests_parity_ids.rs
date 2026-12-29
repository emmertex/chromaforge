//! The command and control ids `cargo xtask parity` checks the tracker against. When the gate's test step
//! has built this binary, parity runs [`parity_ids`] instead of building the CLI to print them: with
//! `{env}_PARITY_IDS` set to a file, it writes them there. lcc-engine has the same test, for a change
//! that doesn't build this one.

use lcc_engine::Session;
use serde_json::{Value, json};

#[test]
fn parity_ids() {
    let mut session = Session::new();
    let commands: Vec<&str> = session.commands().iter().map(|c| c.id).collect();
    let listed = session.execute("develop.controls", &json!({})).unwrap();
    let controls: Vec<&str> = listed.as_array().into_iter().flatten().filter_map(|c: &Value| c["id"].as_str()).collect();
    assert!(commands.contains(&"library.select"), "{commands:?}");
    assert!(controls.contains(&"light.exposure"), "{controls:?}");
    if let Some(file) = lcc_brand::env_os("PARITY_IDS") {
        std::fs::write(file, json!({"commands": commands, "controls": controls}).to_string()).unwrap();
    }
}
