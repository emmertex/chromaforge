//! Every question an import asks, through every way a command comes in: the app's control channel, MCP, the command line and
//! a played action. The same call is asked the same thing, and goes on with the same answer.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use lcc_engine::Session;
use lcc_engine::lightroom_import::test_support::leave_unfinished;
use serde_json::{Value, json};

#[path = "support/lightroom_fixture.rs"]
#[allow(dead_code)]
mod lightroom_fixture;

const BIN: &str = env!("CARGO_BIN_EXE_app-cli");
const IMPORT: &str = "library.importLightroom";
const TIMEOUT: Duration = Duration::from_secs(120);

/// What one way in does with a question.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// Asks it, and goes on when it is answered.
    Asks,
    /// The command is refused there, whatever it says.
    Refused,
}

struct Case {
    question: &'static str,
    /// Prepares the library in the folder, and gives the command and what it says.
    prepare: fn(&Path) -> (&'static str, Value),
    answer: Value,
    control: Way,
    mcp: Way,
    action: Way,
}

fn lib(root: &Path) -> PathBuf {
    root.join("library")
}

fn open(root: &Path) -> Session {
    let mut s = Session::new().with_fs();
    s.open_library(lib(root), false).unwrap();
    s
}

fn catalog(root: &Path) -> PathBuf {
    let path = root.join("synthetic-small.lrcat");
    if path.exists() { path } else { lightroom_fixture::write_small_catalog(root) }
}

/// A library with an import of [`catalog`] that is not finished → its id.
fn unfinished(root: &Path) -> String {
    let mut s = open(root);
    let id = leave_unfinished(&mut s, &catalog(root), false).unwrap();
    s.close_library().unwrap();
    id.to_string()
}

/// The library's folder can't be locked from now on: `catalog.lock` is no file.
fn unlock(root: &Path) {
    let lock = lib(root).join("catalog.lock");
    let _ = std::fs::remove_file(&lock);
    std::fs::create_dir(&lock).unwrap();
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            question: "unfinished",
            prepare: |root| {
                unfinished(root);
                (IMPORT, json!({"path": catalog(root)}))
            },
            answer: json!({"onInterrupted": "continue"}),
            control: Way::Asks,
            mcp: Way::Asks,
            action: Way::Asks,
        },
        Case {
            question: "sourceChanged",
            prepare: |root| {
                unfinished(root);
                let mut bytes = std::fs::read(catalog(root)).unwrap();
                bytes[60] ^= 1;
                std::fs::write(catalog(root), bytes).unwrap();
                (IMPORT, json!({"path": catalog(root), "onInterrupted": "continue"}))
            },
            answer: json!({"confirmSourceChanged": true}),
            control: Way::Asks,
            mcp: Way::Asks,
            action: Way::Asks,
        },
        Case {
            question: "import",
            prepare: |root| {
                open(root).execute(IMPORT, &json!({"path": catalog(root)})).unwrap();
                (IMPORT, json!({"path": catalog(root), "updateExisting": true}))
            },
            answer: json!({"confirmImport": true}),
            control: Way::Asks,
            mcp: Way::Asks,
            action: Way::Asks,
        },
        Case {
            question: "notLive",
            prepare: |root| {
                drop(open(root));
                unlock(root);
                (IMPORT, json!({"path": catalog(root)}))
            },
            answer: json!({"confirmNotLive": true}),
            control: Way::Asks,
            mcp: Way::Asks,
            action: Way::Asks,
        },
        Case {
            question: "notLive",
            prepare: |root| {
                let id = unfinished(root);
                unlock(root);
                ("library.forgetImport", json!({"import": id}))
            },
            answer: json!({"confirmNotLive": true}),
            control: Way::Asks,
            mcp: Way::Refused,
            action: Way::Refused,
        },
        Case {
            question: "discard",
            prepare: |root| ("library.startOverImport", json!({"import": unfinished(root)})),
            answer: json!({"confirmDiscard": true}),
            control: Way::Asks,
            mcp: Way::Refused,
            action: Way::Refused,
        },
        Case {
            question: "discard",
            prepare: |root| {
                unfinished(root);
                (IMPORT, json!({"path": catalog(root), "onInterrupted": "startOver"}))
            },
            answer: json!({"confirmDiscard": true}),
            control: Way::Asks,
            mcp: Way::Refused,
            action: Way::Refused,
        },
    ]
}

/// One frontend, on a library that is open in it.
trait Frontend {
    /// The reply as the frontend gives it, with `error`, `errorKind` and `errorData` at the top.
    fn run(&mut self, command: &str, params: &Value) -> Value;
}

struct Control(lcc_ui_egui::headless::Headless);

impl Frontend for Control {
    fn run(&mut self, command: &str, params: &Value) -> Value {
        // (the window imports while it stays usable: a script waits for the end, or the question)
        let mut params = params.clone();
        params["wait"] = json!(true);
        self.0.request("engine.execute", json!({"command": command, "params": params}), TIMEOUT)
    }
}

struct Mcp(lcc_mcp::Server);

impl Frontend for Mcp {
    fn run(&mut self, command: &str, params: &Value) -> Value {
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "command_run", "arguments": {"id": command, "params": params}}});
        let mut reply = self.0.handle(call).unwrap()["result"].take();
        if reply["isError"] != json!(true) {
            return json!({"ok": true});
        }
        let text = reply["content"][0]["text"].clone();
        let mut fields = reply["structuredContent"].take();
        if !fields.is_object() {
            fields = json!({"error": text});
        }
        fields["ok"] = json!(false);
        fields
    }
}

/// The library's folder: each call is a process.
struct Cli(PathBuf);

impl Frontend for Cli {
    fn run(&mut self, command: &str, params: &Value) -> Value {
        let said = params.as_object().unwrap().iter().map(|(k, v)| match v {
            Value::String(text) => format!("{k}={text}"),
            v => format!("{k}={v}"),
        });
        let out = Command::new(BIN)
            .env(lcc_brand::env_var("NO_PREFS"), "1")
            .env(lcc_brand::env_var("GPU"), "0")
            .args(["run", "--library"])
            .arg(&self.0)
            .arg(command)
            .args(said)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let line: Value = serde_json::from_str(stdout.lines().next().unwrap_or_default())
            .unwrap_or_else(|e| panic!("{e}: {stdout} {}", String::from_utf8_lossy(&out.stderr)));
        assert_eq!(out.status.success(), line["ok"] == json!(true), "a call that is only asked something fails: {line}");
        line
    }
}

/// An action whose one step is the command.
struct Action(Session);

impl Frontend for Action {
    fn run(&mut self, command: &str, params: &Value) -> Value {
        let action = json!({"name": "Import", "perPhoto": false, "steps": [{"command": command, "params": params}]});
        self.0.execute("actions.save", &json!({"action": action})).unwrap();
        match self.0.execute("actions.play", &json!({"name": "Import"})) {
            Ok(_) => json!({"ok": true}),
            Err(e) => json!({"ok": false, "error": e.to_string()}),
        }
    }
}

fn frontend(name: &str, root: &Path) -> Box<dyn Frontend> {
    match name {
        "control" => {
            let services = lcc_ui_egui::Services { png: None, ..Default::default() };
            let mut app = lcc_ui_egui::LccApp::new(open(root), services);
            app.ui.settings.gpu = false;
            Box::new(Control(lcc_ui_egui::headless::Headless::new(app, [1200.0, 800.0], 1.0)))
        }
        "mcp" => Box::new(Mcp(lcc_mcp::Server::new(Box::new(lcc_mcp::Headless::new(open(root)))).with_policy(lcc_mcp::Policy::permissive()))),
        "cli" => Box::new(Cli(lib(root))),
        _ => Box::new(Action(open(root))),
    }
}

/// What the library holds that a refused or unanswered call must leave alone.
fn state(root: &Path) -> (usize, usize, usize) {
    let s = open(root);
    (s.catalog.len(), s.catalog.imports().len(), s.unfinished_imports().len())
}

#[test]
fn every_question_is_asked_and_answered_through_every_way_in() {
    for (n, case) in cases().iter().enumerate() {
        for name in ["control", "mcp", "cli", "action"] {
            let way = match name {
                "control" => case.control,
                "mcp" => case.mcp,
                "action" => case.action,
                _ => Way::Asks,
            };
            let root = lcc_testkit::TempDir::new(&format!("lcc-questions-{n}-{name}"));
            let (command, params) = (case.prepare)(&root);
            let what = format!("{name}: {command} {params}");
            let before = state(&root);
            let mut answered = params.clone();
            answered.as_object_mut().unwrap().extend(case.answer.as_object().unwrap().clone());

            let mut way_in = frontend(name, &root);
            let reply = way_in.run(command, &params);
            assert_eq!(reply["ok"], json!(false), "{what}: {reply}");
            let error = reply["error"].as_str().unwrap_or_default().to_string();
            if way == Way::Refused {
                let why = if name == "action" { "which an action can't do" } else { "only a person decides" };
                for params in [&params, &answered] {
                    let reply = way_in.run(command, params);
                    assert!(reply["error"].as_str().unwrap_or_default().contains(why), "{what}: {reply}");
                }
                drop(way_in);
                assert_eq!(state(&root), before, "{what}");
                continue;
            }
            // whoever has no dialog finds in the words what to say
            let says = case.answer.as_object().unwrap().keys().next().unwrap();
            assert!(error.contains(says.as_str()), "{what}: {error}");
            if name == "action" {
                assert!(error.contains("stopped at step 1"), "{what}: {error}");
            } else {
                assert_eq!(
                    (&reply["errorKind"], &reply["errorData"]["question"]),
                    (&json!("needsConfirmation"), &json!(case.question)),
                    "{what}: {reply}"
                );
            }
            drop(way_in);
            assert_eq!(state(&root), before, "{what}: nothing ran");

            let reply = frontend(name, &root).run(command, &answered);
            assert_eq!(reply["ok"], json!(true), "{what} answered: {reply}");
            assert_eq!(state(&root).2, 0, "{what} answered: it is over");
        }
    }
}
