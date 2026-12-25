//! The ABI against hand-written modules: hostile ones (infinite loops, memory bombs, forbidden
//! imports, bad manifests, lying pointers) must fail with an error, quickly; host calls are
//! checked against the grant.

use std::time::{Duration, Instant};

use lcc_plugins::{Error, Limits, LogLine, LogSource, Manager, NoHost, Permissions, Plugin};
use serde_json::{Value, json};

/// A module implementing the ABI. `handle` is the body of `lcc_handle(ptr, len) -> i64`;
/// `request` (a host request, JSON) is placed at offset 8192 for it to send.
fn module(manifest: &str, version: i32, handle: &str, extra: &str, request: &str) -> Vec<u8> {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let src = format!(
        r#"(module
  (import "host" "call" (func $call (param i32 i32) (result i32)))
  (import "host" "response" (func $response (param i32)))
  (import "host" "log" (func $log (param i32 i32)))
  {extra}
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}")
  (data (i32.const 8192) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const {version}))
  (func (export "lcc_manifest") (result i64)
    (i64.or (i64.shl (i64.const {mlen}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param $n i32) (result i32) (local $old i32)
    (local.set $old (memory.grow (i32.shr_u (i32.add (local.get $n) (i32.const 65535)) (i32.const 16))))
    (if (result i32) (i32.eq (local.get $old) (i32.const -1))
      (then (i32.const 0)) (else (i32.mul (local.get $old) (i32.const 65536)))))
  (func (export "lcc_handle") (param $ptr i32) (param $len i32) (result i64) (local $n i32)
    {handle})
)"#,
        m = esc(manifest),
        r = esc(request),
        mlen = manifest.len()
    );
    wat::parse_str(&src).unwrap_or_else(|e| panic!("bad test WAT: {e}\n{src}"))
}

const MANIFEST: &str = r#"{"id":"test.plugin","name":"Test","version":"1.0.0","permissions":{"catalog":true},"commands":[{"id":"go","label":"Go"}]}"#;

/// Sends the request at 8192, copies the reply to 16384 and returns it.
fn forward(request: &str) -> Vec<u8> {
    let handle = format!(
        "(local.set $n (call $call (i32.const 8192) (i32.const {len})))
         (call $response (i32.const 16384))
         (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 16384))",
        len = request.len()
    );
    module(MANIFEST, 1, &handle, "", request)
}

/// Returns a constant reply placed at 8192.
fn reply(json: &str) -> Vec<u8> {
    module(MANIFEST, 1, &format!("(i64.or (i64.shl (i64.const {}) (i64.const 32)) (i64.const 8192))", json.len()), "", json)
}

fn run(bytes: &[u8], limits: Limits) -> (lcc_plugins::Result<Value>, Duration) {
    let t = Instant::now();
    let mut m = Manager::in_memory();
    m.set_limits(limits.clone());
    let r = Plugin::load(bytes, limits).and_then(|_| {
        m.install_bytes_by_user(bytes, Some(all()), false)?;
        m.run_command("test.plugin", "go", &json!({}), &[], &mut NoHost)
    });
    (r, t.elapsed())
}

#[test]
fn a_plain_reply_round_trips() {
    let (r, _) = run(&reply(r#"{"ok":{"x":1}}"#), Limits::default());
    assert_eq!(r.unwrap(), json!({"x": 1}));
    let (r, _) = run(&reply(r#"{"error":"nope"}"#), Limits::default());
    assert_eq!(r.unwrap_err(), Error::Failed("nope".into()));
}

#[test]
fn host_calls_follow_the_grant() {
    struct Cat;
    impl lcc_plugins::HostApi for Cat {
        fn catalog(&mut self, _: &str, _: &Value) -> Result<Value, String> {
            Ok(json!({"photos": 3}))
        }
    }
    let bytes = forward(r#"{"method":"catalog.stats","params":{}}"#);
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&bytes, Some(all()), false).unwrap();
    // the plug-in returns the host's reply envelope as its own
    assert_eq!(m.run_command("test.plugin", "go", &json!({}), &[], &mut Cat).unwrap(), json!({"photos": 3}));
    m.set_grant("test.plugin", Permissions::default()).unwrap();
    let e = m.run_command("test.plugin", "go", &json!({}), &[], &mut Cat).unwrap_err();
    assert!(e.to_string().contains("`catalog`"), "{e}");
    // a grant beyond the request is cut back to it
    let g = m
        .set_grant_by_user(
            "test.plugin",
            Permissions { catalog: true, metadata_write: true, network: vec!["x.com".into()], fs: vec![], programs: vec![], ..Default::default() },
        )
        .unwrap();
    assert_eq!(g, Permissions { catalog: true, ..Default::default() });
}

#[test]
fn unrequested_capabilities_are_refused() {
    // absolute on this platform, so they are refused for being outside every granted folder
    let (secret, scratch) = if cfg!(windows) { (r"C:\Windows\win.ini", r"C:\Windows\Temp\x") } else { ("/etc/passwd", "/tmp/x") };
    let read = serde_json::json!({"method": "fs.readText", "params": {"path": secret}}).to_string();
    let write = serde_json::json!({"method": "fs.writeText", "params": {"path": scratch, "text": "y"}}).to_string();
    for (req, needle) in [
        (r#"{"method":"metadata.setStandard","params":{}}"#, "metadataWrite"),
        (r#"{"method":"library.add","params":{"path":"/x/a.tif","from":"1"}}"#, "libraryAdd"),
        (r#"{"method":"photo.pixels","params":{"photo":"1"}}"#, "`pixels`"),
        (r#"{"method":"develop.setCrop","params":{"photo":"1","rect":[0.1,0.1,0.9,0.9]}}"#, "`crop`"),
        (r#"{"method":"photo.virtualCopy","params":{"photo":"1"}}"#, "`virtualCopy`"),
        (r#"{"method":"http.request","params":{"url":"https://example.com/"}}"#, "network"),
        (read.as_str(), "not inside a folder"),
        (write.as_str(), "not inside a folder"),
        (r#"{"method":"no.such","params":{}}"#, "unknown host method"),
        ("not json", "not JSON"),
    ] {
        let (r, _) = run(&forward(req), Limits::default());
        let e = r.unwrap_err().to_string();
        assert!(e.contains(needle), "{req}: {e}");
    }
}

#[test]
fn hostile_modules_fail_fast() {
    let limits = Limits { fuel: 50_000_000, wall_time_ms: 5_000, max_memory_bytes: 8 << 20, ..Limits::default() };
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("infinite loop", module(MANIFEST, 1, "(loop $l (br $l)) (i64.const 0)", "", "")),
        ("memory bomb", module(MANIFEST, 1, "(drop (memory.grow (i32.const 60000))) (drop (memory.grow (i32.const 60000))) (i64.const 0)", "", "")),
        ("reply out of bounds", module(MANIFEST, 1, "(i64.or (i64.shl (i64.const 100) (i64.const 32)) (i64.const 0x7ffffff0))", "", "")),
        ("reply not json", reply("garbage")),
        ("unreachable", module(MANIFEST, 1, "unreachable", "", "")),
        ("deep recursion", module(MANIFEST, 1, "(call $rec) (i64.const 0)", "(func $rec (call $rec))", "")),
        ("host.call with a lying pointer", module(MANIFEST, 1, "(drop (call $call (i32.const 0x7ffffff0) (i32.const 100))) (i64.const 0)", "", "")),
        ("host.call flood", module(MANIFEST, 1, "(loop $l (drop (call $call (i32.const 8192) (i32.const 2))) (br $l)) (i64.const 0)", "", "{}")),
    ];
    for (name, bytes) in cases {
        let (r, t) = run(&bytes, limits.clone());
        assert!(r.is_err(), "{name} must fail");
        assert!(t < Duration::from_secs(10), "{name} took {t:?}");
    }
}

#[test]
fn bad_modules_are_rejected_on_load() {
    let wasi =
        module(MANIFEST, 1, "(i64.const 0)", r#"(import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32)))"#, "");
    assert!(matches!(Plugin::load(&wasi, Limits::default()), Err(Error::Abi(_))));
    assert!(matches!(Plugin::load(&module(MANIFEST, 2, "(i64.const 0)", "", ""), Limits::default()), Err(Error::Abi(_))));
    assert!(matches!(Plugin::load(&module(r#"{"id":"bad id","name":"x"}"#, 1, "(i64.const 0)", "", ""), Limits::default()), Err(Error::Manifest(_))));
    assert!(matches!(Plugin::load(b"\0asm garbage", Limits::default()), Err(Error::Module(_))));
    assert!(matches!(Plugin::load(b"MZ", Limits::default()), Err(Error::Module(_))));
    let big = Limits { max_module_bytes: 10, ..Limits::default() };
    assert!(matches!(Plugin::load(&reply("{}"), big), Err(Error::Module(_))));
}

#[test]
fn dialog_arguments_are_checked() {
    let manifest = r#"{"id":"test.plugin","name":"Test","version":"1.0.0","commands":[{"id":"go","label":"Go","dialog":[{"key":"n","label":"N","type":"number","min":0,"max":1,"default":0.5}]}]}"#;
    let bytes = module(manifest, 1, "(i64.or (i64.shl (i64.const 2) (i64.const 32)) (i64.const 8192))", "", "{}");
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&bytes, Some(all()), false).unwrap();
    assert!(m.run_command("test.plugin", "go", &json!({"n": "x"}), &[], &mut NoHost).is_err());
    assert!(m.run_command("test.plugin", "nope", &json!({}), &[], &mut NoHost).is_err());
    assert!(m.run_command("test.plugin", "go", &json!({"n": 7}), &[], &mut NoHost).is_ok());
}

fn all() -> Permissions {
    Permissions { catalog: true, metadata_write: true, ..Default::default() }
}

#[test]
fn install_grants_only_what_was_approved_and_updates_gain_nothing() {
    let bytes = forward(r#"{"method":"catalog.stats","params":{}}"#);
    let mut m = Manager::in_memory();
    assert!(m.install_bytes(&bytes, None, false).unwrap().effective().is_empty(), "nothing approved, nothing granted");
    m.set_grant_by_user("test.plugin", all()).unwrap();
    // an update without a new approval keeps the old grant, never more
    let v2 = module(&MANIFEST.replace(r#""catalog":true"#, r#""catalog":true,"metadataWrite":true"#), 1, "(i64.const 0)", "", "");
    let g = m.install_bytes_by_user(&v2, None, false).unwrap().effective();
    assert_eq!(g, Permissions { catalog: true, ..Default::default() });
    // the same update from a command is different code: nothing kept (until the user allows it again)
    let v3 = module(&MANIFEST.replace(r#""catalog":true"#, r#""catalog":true,"metadataWrite":true"#), 1, "(nop) (i64.const 0)", "", "");
    let g = m.install_bytes(&v3, None, false).unwrap().effective();
    assert!(g.is_empty(), "{g:?}");
}

const PROGRAMS: &str = concat!(
    r#"{"id":"test.plugin","name":"Test","version":"1.0.0","requires":["programs"],"permissions":{"catalog":true,"programs":["#,
    r#"{"id":"conv","name":"Converter","macBundleIds":["org.example.conv","org.example.conv2"],"windowsExe":"conv.exe","linuxExe":"conv"},"#,
    r#"{"id":"other","name":"Other","linuxExe":"other"}]},"commands":[{"id":"go","label":"Go"}]}"#
);

/// [`forward`] for a plug-in with [`PROGRAMS`].
fn forward_programs(request: &Value) -> Vec<u8> {
    let request = request.to_string();
    let handle = format!(
        "(local.set $n (call $call (i32.const 8192) (i32.const {len})))
         (call $response (i32.const 16384))
         (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 16384))",
        len = request.len()
    );
    module(PROGRAMS, 1, &handle, "", &request)
}

/// The programs a plug-in asks for, as a grant.
fn programs_grant(ids: &[&str]) -> Permissions {
    let requested = lcc_plugins::Manifest::parse(PROGRAMS.as_bytes()).unwrap().permissions;
    Permissions { catalog: true, programs: requested.programs.into_iter().filter(|p| ids.contains(&p.id.as_str())).collect(), ..Default::default() }
}

/// The app's side of programs: installs at `/opt/<id>`, starts recorded (and kept, so their runs
/// stay active).
#[derive(Default)]
struct Programs {
    installed: bool,
    refuse_start: bool,
    started: Vec<lcc_plugins::StartRequest>,
    /// The folders of the starts refused.
    refused: Vec<std::path::PathBuf>,
}

impl lcc_plugins::HostApi for Programs {
    fn catalog(&mut self, _: &str, _: &Value) -> Result<Value, String> {
        Ok(json!({}))
    }

    fn find_program(&mut self, decl: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
        if !self.installed {
            return vec![];
        }
        let found = |bundle_id: Option<&String>| lcc_plugins::Found {
            bundle_id: bundle_id.cloned(),
            path: format!("/opt/{}", decl.id),
            version: Some("2.0".into()),
        };
        if cfg!(target_os = "macos") { decl.mac_bundle_ids.iter().rev().map(|b| found(Some(b))).collect() } else { vec![found(None)] }
    }

    fn start_program(&mut self, run: lcc_plugins::StartRequest) -> Result<(), String> {
        if self.refuse_start {
            self.refused.push(run.dir.path().to_path_buf());
            return Err("it could not be started".into());
        }
        self.started.push(run);
        Ok(())
    }
}

#[test]
fn programs_are_granted_only_by_the_user() {
    let bytes = forward_programs(&json!({"method": "program.list", "params": {}}));
    let mut m = Manager::in_memory();
    let e = m.install_bytes(&bytes, Some(programs_grant(&["conv"])), false).unwrap_err().to_string();
    assert!(e.contains("Plug-in Manager"), "an install that grants a program points to the Plug-in Manager: {e}");
    assert!(m.get("test.plugin").is_none(), "nothing is installed");
    m.install_bytes_by_user(&bytes, Some(all()), false).unwrap();
    let e = m.set_grant("test.plugin", programs_grant(&["conv"])).unwrap_err().to_string();
    assert!(e.contains("Plug-in Manager"), "{e}");
    assert_eq!(m.get("test.plugin").unwrap().effective(), Permissions { catalog: true, ..Default::default() }, "the other permissions are unchanged");
    // the Plug-in Manager's own paths can
    let g = m.set_grant_by_user("test.plugin", programs_grant(&["conv"])).unwrap();
    assert_eq!(g.programs.len(), 1);
    // a command may repeat what the user granted, and leave it out to revoke it, never add or widen
    let granted = m.get("test.plugin").unwrap().effective();
    assert_eq!(m.set_grant("test.plugin", granted.clone()).unwrap(), granted, "repeating the grant keeps the program");
    assert!(m.install_bytes(&bytes, Some(granted.clone()), false).is_ok(), "an update may repeat it too");
    assert_eq!(m.get("test.plugin").unwrap().effective(), granted);
    let mut wider = granted.clone();
    wider.programs[0].mac_bundle_ids.push("com.example.other".into());
    assert!(m.set_grant("test.plugin", wider.clone()).unwrap_err().to_string().contains("Plug-in Manager"), "a wider entry is refused");
    assert!(m.install_bytes(&bytes, Some(wider), false).is_err());
    assert!(m.set_grant("test.plugin", programs_grant(&["conv", "other"])).is_err(), "another program is refused");
    assert_eq!(m.get("test.plugin").unwrap().effective(), granted, "a refused grant changes nothing");
    assert!(m.set_grant("test.plugin", all()).unwrap().programs.is_empty(), "leaving it out revokes it");
    assert!(m.set_grant("test.plugin", granted).is_err(), "and once revoked, a command can't give it back");
    let mut m = Manager::in_memory();
    assert_eq!(m.install_bytes_by_user(&bytes, Some(programs_grant(&["conv", "other"])), false).unwrap().effective().programs.len(), 2);
    // a grant can't change what a declared program is
    let mut changed = programs_grant(&["conv"]);
    changed.programs[0].linux_exe = Some("sh".into());
    assert!(m.set_grant_by_user("test.plugin", changed).unwrap().programs.is_empty(), "an entry that differs from the manifest's is not granted");
}

#[test]
fn program_list_shows_every_declared_program_before_and_after_a_grant() {
    let bytes = forward_programs(&json!({"method": "program.list", "params": {}}));
    let mut m = Manager::in_memory();
    m.install_bytes(&bytes, None, false).unwrap();
    let mut host = Programs { installed: true, ..Default::default() };
    let before = m.run_command("test.plugin", "go", &json!({}), &[], &mut host).unwrap();
    let ids: Vec<&str> = before.as_array().unwrap().iter().map(|p| p["program"].as_str().unwrap()).collect();
    assert_eq!(ids, ["conv", "other"], "in manifest order");
    assert_eq!(before[0]["granted"], false);
    assert_eq!(before[0]["name"], "Converter");
    assert_eq!(before[0]["installed"][0]["version"], "2.0");
    assert!(before[0]["installed"][0].get("path").is_none(), "where it is installed is told only once it's granted");
    m.set_grant_by_user("test.plugin", programs_grant(&["conv"])).unwrap();
    let after = m.run_command("test.plugin", "go", &json!({}), &[], &mut host).unwrap();
    assert_eq!(after[0]["granted"], true);
    assert_eq!(after[1]["granted"], false);
    assert_eq!(after[0]["installed"][0]["path"], "/opt/conv");
    assert!(after[1]["installed"][0].get("path").is_none());
    let without_path = |l: &Value| -> Vec<Value> {
        l["installed"].as_array().unwrap().iter().map(|f| json!({"bundleId": f.get("bundleId"), "version": f["version"]})).collect()
    };
    assert_eq!(without_path(&after[0]), without_path(&before[0]), "the same installs before and after the grant");
    let none = m.run_command("test.plugin", "go", &json!({}), &[], &mut Programs::default()).unwrap();
    assert_eq!(none[0]["installed"], json!([]));
    assert!(host.started.is_empty());
}

/// Held by tests that start `conv` runs: runs are one per program per plug-in, process-wide.
static CONV_RUNS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// `program.start` with `params` for a plug-in granted `conv` only.
fn start(m: &mut Manager, host: &mut Programs, params: Value) -> lcc_plugins::Result<Value> {
    let bytes = forward_programs(&json!({"method": "program.start", "params": params}));
    m.install_bytes_by_user(&bytes, Some(programs_grant(&["conv"])), false).unwrap();
    m.run_command("test.plugin", "go", &json!({}), &[], host)
}

#[test]
fn program_start_writes_the_files_then_starts_one_run_at_a_time() {
    let _one = CONV_RUNS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut m = Manager::in_memory();
    let mut host = Programs { installed: true, ..Default::default() };
    let params = json!({"program": "conv", "args": ["-i", "{tmpDir}/job.txt"], "files": {"job.txt": "a\nb\n"}});
    let r = start(&mut m, &mut host, params.clone()).unwrap();
    let run = host.started.pop().unwrap();
    assert_eq!(r["run"], run.run());
    assert_eq!(r["tmpDir"], json!(run.dir.path()));
    assert_eq!(run.found.path, "/opt/conv");
    if cfg!(target_os = "macos") {
        assert_eq!(run.found.bundle_id.as_deref(), Some("org.example.conv"), "the first installed bundle id in the entry's order");
    }
    let job = run.dir.path().join("job.txt");
    // `{tmpDir}` is replaced as written: on Windows a plain path (never a verbatim one), so
    // `{tmpDir}/job.txt` names a file the program can open
    assert!(!run.dir.path().to_string_lossy().starts_with(r"\\?\"), "lent plain: {}", run.dir.path().display());
    assert_eq!(run.args, vec!["-i".to_string(), format!("{}/job.txt", run.dir.path().display())]);
    assert_eq!(std::fs::read_to_string(&job).unwrap(), "a\nb\n");

    // the run is active: a second start fails and starts nothing
    let e = start(&mut m, &mut host, params.clone()).unwrap_err().to_string();
    assert!(e.contains("already running"), "{e}");
    assert!(host.started.is_empty());

    // once it has ended, a new start works
    let lcc_plugins::StartRequest { dir, reservation, .. } = run;
    dir.remove();
    drop(reservation);
    start(&mut m, &mut host, params.clone()).unwrap();
    let again = host.started.pop().unwrap();
    again.dir.remove();
    drop(again.reservation);

    // a start the app refuses leaves no run and no folder behind
    host.refuse_start = true;
    let e = start(&mut m, &mut host, params.clone()).unwrap_err().to_string();
    assert!(e.contains("could not be started"), "{e}");
    assert!(host.refused.iter().all(|d| !d.exists()) && !host.refused.is_empty(), "the refused run's folder is gone");
    host.refuse_start = false;
    start(&mut m, &mut host, params).unwrap();
    let last = host.started.pop().unwrap();
    last.dir.remove();
}

#[test]
fn program_start_refuses_bad_requests_and_starts_nothing() {
    let mut m = Manager::in_memory();
    let other_os_bundle = if cfg!(target_os = "macos") { "org.example.unknown" } else { "org.example.conv" };
    let many: serde_json::Map<String, Value> = (0..65).map(|i| (format!("f{i}.txt"), json!(""))).collect();
    for (params, needle) in [
        (json!({"program": "nope"}), "not one of this plug-in's programs"),
        (json!({"program": "other"}), "`programs other`"),
        (json!({"program": "conv", "files": {"../escape.txt": "x"}}), "plain file name"),
        (json!({"program": "conv", "files": {"a/b.txt": "x"}}), "plain file name"),
        (json!({"program": "conv", "files": {"..": "x"}}), "plain file name"),
        (json!({"program": "conv", "files": {"CON.txt": "x"}}), "plain file name"),
        (json!({"program": "conv", "files": {"job?.txt": "x"}}), "plain file name"),
        (json!({"program": "conv", "files": many}), "at most 64 files"),
        (json!({"program": "conv", "files": {"n.txt": 3}}), "must be text"),
        (json!({"program": "conv", "files": "job.txt"}), "must be an object"),
        (json!({"program": "conv", "args": "-i"}), "list of strings"),
        (json!({"program": "conv", "args": ["a\u{0}b"]}), "NUL"),
        (json!({"program": "conv", "bundleId": other_os_bundle}), "bundleId"),
        (json!({"program": "conv", "bundleId": 7}), "must be a string"),
    ] {
        let mut host = Programs { installed: true, ..Default::default() };
        let e = start(&mut m, &mut host, params.clone()).unwrap_err().to_string();
        assert!(e.contains(needle), "{params}: {e}");
        assert!(host.started.is_empty(), "{params} started something");
        let logged = m.get("test.plugin").unwrap().log.iter().any(|l| l.text.contains("program.start failed") && l.text.contains(needle));
        assert!(logged, "{params}: the error is in the log");
    }
    // not installed on this system
    let mut host = Programs::default();
    let e = start(&mut m, &mut host, json!({"program": "conv"})).unwrap_err().to_string();
    assert!(e.contains("Converter is not installed"), "{e}");
    // revoked
    m.set_grant_by_user("test.plugin", Permissions::default()).unwrap();
    let bytes = forward_programs(&json!({"method": "program.start", "params": {"program": "conv"}}));
    m.install_bytes(&bytes, None, false).unwrap();
    let mut host = Programs { installed: true, ..Default::default() };
    let e = m.run_command("test.plugin", "go", &json!({}), &[], &mut host).unwrap_err().to_string();
    assert!(e.contains("`programs conv`"), "{e}");
    assert!(host.started.is_empty());
}

#[test]
fn program_end_reads_the_run_folder_and_a_failing_hook_is_logged() {
    let dir = std::env::temp_dir().join(format!("lcc-abi-program-end-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let made = dir.join("result.txt");
    std::fs::write(&made, "done").unwrap();
    let read = forward_programs(&json!({"method": "fs.readText", "params": {"path": made}}));
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&read, Some(programs_grant(&["conv"])), false).unwrap();
    let mut call = m.program_end_call("test.plugin", "run-1", "conv", lcc_plugins::EndStatus::Exited, Some(0), &dir).unwrap();
    let outcome = call.run(&mut NoHost);
    assert_eq!(m.end(call, Some(outcome)).unwrap(), json!("done"), "the run's folder is readable in program.end");
    // outside program.end the folder is not lent
    let e = m.run_command("test.plugin", "go", &json!({}), &[], &mut NoHost).unwrap_err().to_string();
    assert!(e.contains("not inside a folder"), "{e}");
    // a hook that traps: an error in the log, and the plug-in takes calls again
    let trap = module(PROGRAMS, 1, "unreachable", "", "");
    m.install_bytes(&trap, None, false).unwrap();
    let mut call = m.program_end_call("test.plugin", "run-2", "conv", lcc_plugins::EndStatus::Cancelled, None, &dir).unwrap();
    let outcome = call.run(&mut NoHost);
    assert!(m.end(call, Some(outcome)).is_err());
    assert!(m.get("test.plugin").unwrap().log.iter().any(|l| l.text.contains("program.end failed")));
    assert!(m.program_end_call("test.plugin", "run-3", "conv", lcc_plugins::EndStatus::Exited, None, &dir).is_ok(), "not left busy");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_program_end_hook_out_of_budget_is_stopped_and_logged() {
    let dir = std::env::temp_dir().join(format!("lcc-abi-program-end-budget-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut m = Manager::in_memory();
    m.set_limits(Limits { fuel: 5_000_000, wall_time_ms: 2_000, ..Limits::default() });
    let spin = module(PROGRAMS, 1, "(loop $l (br $l)) (i64.const 0)", "", "");
    m.install_bytes_by_user(&spin, Some(programs_grant(&["conv"])), false).unwrap();
    let t = Instant::now();
    let mut call = m.program_end_call("test.plugin", "run-1", "conv", lcc_plugins::EndStatus::Exited, Some(0), &dir).unwrap();
    let outcome = call.run(&mut NoHost);
    assert!(m.end(call, Some(outcome)).is_err(), "a hook that never returns is stopped");
    assert!(t.elapsed() < Duration::from_secs(10), "within its budget: {:?}", t.elapsed());
    assert!(m.get("test.plugin").unwrap().log.iter().any(|l| l.text.contains("program.end failed")), "and the log says so");
    assert!(m.program_end_call("test.plugin", "run-2", "conv", lcc_plugins::EndStatus::Exited, None, &dir).is_ok(), "not left busy");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_run_folder_that_cant_be_made_starts_nothing() {
    let _one = CONV_RUNS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let base = std::env::temp_dir().join(format!("lcc-abi-runs-root-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("a-file"), "x").unwrap();
    let mut m = Manager::in_memory();
    m.set_runs_root(Some(base.join("a-file")));
    let mut host = Programs { installed: true, ..Default::default() };
    let e = start(&mut m, &mut host, json!({"program": "conv"})).unwrap_err().to_string();
    assert!(e.contains("run folder"), "{e}");
    assert!(host.started.is_empty(), "nothing started");
    assert!(m.get("test.plugin").unwrap().log.iter().any(|l| l.text.contains("program.start failed")));
    // the failed start held nothing: with a usable folder it starts
    m.set_runs_root(Some(base.join("runs")));
    start(&mut m, &mut host, json!({"program": "conv"})).unwrap();
    let run = host.started.pop().unwrap();
    // the canonical folder, in the plain form plug-ins are lent
    assert!(run.dir.path().starts_with(lcc_plugins::paths::plain(&std::fs::canonicalize(base.join("runs")).unwrap())));
    run.dir.remove();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_plugin_failing_in_a_loop_cant_flood_its_log() {
    let req = json!({"method": "program.start", "params": {"program": "nope"}}).to_string();
    let handle = format!(
        "(local.set $n (i32.const 200))
         (loop $l (drop (call $call (i32.const 8192) (i32.const {len})))
           (local.set $n (i32.sub (local.get $n) (i32.const 1))) (br_if $l (local.get $n)))
         (i64.const 0)",
        len = req.len()
    );
    let mut m = Manager::in_memory();
    m.install_bytes(&module(PROGRAMS, 1, &handle, "", &req), None, false).unwrap();
    let _ = m.run_command("test.plugin", "go", &json!({}), &[], &mut NoHost);
    let log = &m.get("test.plugin").unwrap().log;
    let failures = log.iter().filter(|l| l.text.contains("program.start failed")).count();
    assert!((1..50).contains(&failures), "a few failures are logged, not 200: {failures}");
    assert!(log.iter().any(|l| l.text.contains("left out")), "and the log says the rest were left out");
}

#[test]
fn an_update_from_a_command_keeps_programs_only_for_the_same_code() {
    let version = |handle: &str| module(PROGRAMS, 1, handle, "", "");
    let granted = |m: &Manager| m.get("test.plugin").unwrap().effective().programs.len();
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&version("(i64.const 0)"), Some(programs_grant(&["conv", "other"])), false).unwrap();
    // the same module again (a repair) keeps them, with or without a grant
    m.install_bytes(&version("(i64.const 0)"), None, false).unwrap();
    assert_eq!(granted(&m), 2, "the same code keeps its programs");
    let kept = m.get("test.plugin").unwrap().effective();
    m.install_bytes(&version("(i64.const 0)"), Some(kept.clone()), false).unwrap();
    assert_eq!(granted(&m), 2);
    // other code, the same manifest: none kept, and the log says why
    m.install_bytes(&version("(nop) (i64.const 0)"), None, false).unwrap();
    assert_eq!(granted(&m), 0, "different code keeps no programs");
    let log = &m.get("test.plugin").unwrap().log;
    assert_eq!(log.iter().filter(|l| l.text.contains("may no longer start it")).count(), 2, "one line per program: {log:?}");
    assert_eq!(
        log.iter().filter(|l| l.text.starts_with("catalog: ") && l.text.contains("code is different")).count(),
        1,
        "and one for catalog: {log:?}"
    );
    assert!(
        !m.get("test.plugin").unwrap().effective().catalog,
        "every grant goes with the programs: {:?}",
        m.get("test.plugin").unwrap().effective()
    );
    // and a command can't name them again for other code
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&version("(i64.const 0)"), Some(programs_grant(&["conv"])), false).unwrap();
    let kept = m.get("test.plugin").unwrap().effective();
    let e = m.install_bytes(&version("(nop) (i64.const 0)"), Some(kept), false).unwrap_err().to_string();
    assert!(e.contains("Plug-in Manager"), "{e}");
    assert_eq!(granted(&m), 1, "a refused install changes nothing");
    // the user may install other code and keep them
    m.install_bytes_by_user(&version("(nop) (i64.const 0)"), None, false).unwrap();
    assert_eq!(granted(&m), 1);
}

#[test]
fn an_update_keeps_a_narrowed_program_grant_and_unticks_a_widened_one() {
    let version = |manifest: &str| module(manifest, 1, "(i64.const 0)", "", "");
    let granted = |m: &Manager| m.get("test.plugin").unwrap().effective().programs.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
    let widened_logged = |m: &Manager| m.get("test.plugin").unwrap().log.iter().filter(|l| l.text.contains("more places than you allowed")).count();
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&version(PROGRAMS), Some(programs_grant(&["conv", "other"])), false).unwrap();
    assert_eq!(granted(&m), ["conv", "other"]);

    // renamed, bundle ids reordered and one removed, the Windows executable dropped: still granted
    let narrowed = PROGRAMS
        .replace(r#""name":"Converter""#, r#""name":"Converter 2""#)
        .replace(r#"["org.example.conv","org.example.conv2"]"#, r#"["org.example.conv2"]"#)
        .replace(r#""windowsExe":"conv.exe","#, "");
    m.install_bytes_by_user(&version(&narrowed), None, false).unwrap();
    assert_eq!(granted(&m), ["conv", "other"]);
    assert_eq!(m.get("test.plugin").unwrap().effective().programs[0].name, "Converter 2", "the grant follows the new entry");
    assert_eq!(widened_logged(&m), 0);

    // the removed bundle id comes back: that widens the narrowed grant, so it's unticked and logged
    m.install_bytes_by_user(&version(PROGRAMS), None, false).unwrap();
    assert_eq!(granted(&m), ["other"]);
    assert_eq!(widened_logged(&m), 1);

    // another executable widens too
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&version(PROGRAMS), Some(programs_grant(&["conv", "other"])), false).unwrap();
    m.install_bytes_by_user(&version(&PROGRAMS.replace(r#""linuxExe":"other""#, r#""linuxExe":"other2""#)), None, false).unwrap();
    assert_eq!(granted(&m), ["conv"]);
    assert_eq!(widened_logged(&m), 1);
    // and a program the old grant never had is not granted by an update
    m.install_bytes_by_user(&version(&PROGRAMS.replace(r#""linuxExe":"other2""#, r#""linuxExe":"other""#)), None, false).unwrap();
    assert_eq!(granted(&m), ["conv"]);
}

/// Sends its whole request to the host as `catalog.query`'s params (`{"method":"catalog.query",
/// "params":<request>}`, built in front of and behind the request) and answers `{"message":"seen"}`:
/// the host sees what each call was given.
fn request_echo(manifest: &str) -> Vec<u8> {
    let prefix = r#"{"method":"catalog.query","params":"#;
    let reply = r#"{"ok":{"message":"seen"}}"#;
    let handle = format!(
        r#"(local.set $n (i32.const 0))
    (block $done (loop $copy
      (br_if $done (i32.ge_u (local.get $n) (i32.const {pl})))
      (i32.store8 (i32.add (i32.sub (local.get $ptr) (i32.const {pl})) (local.get $n)) (i32.load8_u (i32.add (i32.const 4096) (local.get $n))))
      (local.set $n (i32.add (local.get $n) (i32.const 1)))
      (br $copy)))
    (i32.store8 (i32.add (local.get $ptr) (local.get $len)) (i32.const 125))
    (drop (call $call (i32.sub (local.get $ptr) (i32.const {pl})) (i32.add (local.get $len) (i32.const {pl1}))))
    (i64.or (i64.shl (i64.const {rl}) (i64.const 32)) (i64.const 8192))"#,
        pl = prefix.len(),
        pl1 = prefix.len() + 1,
        rl = reply.len()
    );
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    module(manifest, 1, &handle, &format!(r#"(data (i32.const 4096) "{}")"#, esc(prefix)), reply)
}

/// Records the params of every catalog read.
#[derive(Default)]
struct Seen(Vec<Value>);

impl lcc_plugins::HostApi for Seen {
    fn catalog(&mut self, _: &str, params: &Value) -> Result<Value, String> {
        self.0.push(params.clone());
        Ok(json!([]))
    }
}

/// A command and its prepare step get the Library source the command was started from; without
/// one (an older caller), the request has no `source`.
#[test]
fn commands_and_prepare_steps_get_their_source() {
    let manifest = r#"{"id":"test.plugin","name":"Test","version":"1.0.0","requires":["libraryAdd"],"permissions":{"catalog":true},"commands":[{"id":"go","label":"Go"},{"id":"ask","label":"Ask","prepare":true}]}"#;
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&request_echo(manifest), Some(all()), false).unwrap();
    let album = json!({"kind": "album", "id": "7", "name": "Trip"});
    let mut host = Seen::default();
    m.run_command_from("test.plugin", "go", &json!({}), &["1".into()], &album, &mut host).unwrap();
    assert_eq!(host.0.len(), 1);
    assert_eq!((host.0[0]["hook"].as_str(), &host.0[0]["source"]), (Some("command"), &album), "the command gets its source");
    m.prepare_command_from("test.plugin", "ask", &["1".into()], &album, &mut host).unwrap();
    assert_eq!((host.0[1]["hook"].as_str(), &host.0[1]["source"]), (Some("command.prepare"), &album), "the prepare step gets it too");
    m.run_command("test.plugin", "go", &json!({}), &[], &mut host).unwrap();
    assert!(host.0[2].get("source").is_none(), "no source given, none sent: {}", host.0[2]);
}

/// A batch publish service hears `publish.begin` with the run's counts (and no context yet), and
/// every upload, delete and end of the run carries the context; `publish.end` gets the results
/// and whether the run was cancelled. A service without `batch` is never asked either.
#[test]
fn publish_runs_carry_counts_results_and_context() {
    use lcc_plugins::publish::{PluginPublisher, PublishItem, PublishProvider, RunCounts, RunResult};
    let manifest = r#"{"id":"test.plugin","name":"Test","version":"1.0.0","requires":["publishBatch"],"permissions":{"catalog":true},"publish":{"id":"svc","name":"Svc","batch":true}}"#;
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&request_echo(manifest), Some(all()), false).unwrap();
    let mut host = Seen::default();
    let mut p = PluginPublisher::new(&mut m, "test.plugin").unwrap();
    assert!(p.has_batch());
    // the echo answers {message}: no context
    assert_eq!(p.begin(&mut host, &RunCounts { new: 2, update: 1, remove: 0 }).unwrap(), None);
    assert_eq!(host.0[0]["hook"], "publish.begin");
    assert_eq!(host.0[0]["counts"], json!({"new": 2, "update": 1, "remove": 0}));
    assert!(host.0[0].get("context").is_none());

    let ctx = json!({"album": "a1"});
    let mut p = p.with_context(Some(ctx.clone()));
    let item = PublishItem { path: "/tmp/x.jpg".into(), photo: "1".into(), ..Default::default() };
    assert!(p.upload(&mut host, &item).is_err(), "{{message}} is no remote id");
    let _ = p.delete(&mut host, "r1");
    let results = [RunResult { photo: "1".into(), error: Some("offline".into()), ..Default::default() }];
    assert_eq!(p.end(&mut host, &results, true).unwrap(), None);
    let hooks: Vec<&str> = host.0.iter().map(|r| r["hook"].as_str().unwrap_or_default()).collect();
    assert_eq!(hooks, ["publish.begin", "publish.upload", "publish.delete", "publish.end"]);
    assert!(host.0[1..].iter().all(|r| r["context"] == ctx), "every call of the run carries the context");
    assert_eq!(host.0[3]["results"], json!([{"photo": "1", "error": "offline"}]));
    assert_eq!(host.0[3]["cancelled"], true);

    // without `batch`, runs are not told
    let plain = manifest.replace(r#","batch":true"#, "").replace(r#""requires":["publishBatch"],"#, "");
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&request_echo(&plain), Some(all()), false).unwrap();
    let mut host = Seen::default();
    let mut p = PluginPublisher::new(&mut m, "test.plugin").unwrap();
    assert!(!p.has_batch());
    assert_eq!(p.begin(&mut host, &RunCounts::default()).unwrap(), None);
    assert_eq!(p.end(&mut host, &[], false).unwrap(), None);
    assert!(host.0.is_empty(), "{:?}", host.0);
}

const LOOKS: &str = r#"{"id":"test.plugin","name":"Test","version":"1.0.0","requires":["pixels","crop"],"permissions":{"pixels":true,"crop":true},"commands":[{"id":"go","label":"Go"}]}"#;

/// The app's side of `photo.pixels` and `develop.setCrop`: what reached it.
#[derive(Default)]
struct Looks(Vec<Value>);

impl lcc_plugins::HostApi for Looks {
    fn photo_pixels(&mut self, photo: &str, long_edge: u32) -> Result<Value, String> {
        self.0.push(json!({"photo": photo, "longEdge": long_edge}));
        Ok(json!({"width": 1, "height": 1, "channels": 3, "encoding": "srgb8", "data": "AAAA"}))
    }

    fn set_crop(&mut self, photo: &str, rect: [f64; 4], angle: Option<f64>) -> Result<Value, String> {
        self.0.push(json!({"photo": photo, "rect": rect, "angle": angle}));
        Ok(json!({"rect": rect, "angle": angle.unwrap_or(0.0)}))
    }
}

/// `photo.pixels` and `develop.setCrop` reach the host only with their permission and well-formed
/// arguments: the long edge clamped, the rect four ordered numbers in 0..1, the angle a number.
#[test]
fn pixels_and_crop_requests_are_checked_before_the_host_sees_them() {
    let call = |req: &str, grant: Permissions| -> (lcc_plugins::Result<Value>, Vec<Value>) {
        let handle = format!(
            "(local.set $n (call $call (i32.const 8192) (i32.const {len})))
             (call $response (i32.const 16384))
             (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 16384))",
            len = req.len()
        );
        let mut m = Manager::in_memory();
        m.install_bytes_by_user(&module(LOOKS, 1, &handle, "", req), Some(grant), false).unwrap();
        let mut host = Looks::default();
        let r = m.run_command("test.plugin", "go", &json!({}), &[], &mut host);
        (r, host.0)
    };
    let both = Permissions { pixels: true, crop: true, ..Default::default() };
    for (req, edge) in [
        (r#"{"method":"photo.pixels","params":{"photo":"7"}}"#, 1024),
        (r#"{"method":"photo.pixels","params":{"photo":"7","longEdge":99999}}"#, 1536),
        (r#"{"method":"photo.pixels","params":{"photo":"7","longEdge":3}}"#, 64),
        (r#"{"method":"photo.pixels","params":{"photo":"7","longEdge":500.4}}"#, 500),
    ] {
        let (r, seen) = call(req, both.clone());
        assert_eq!(r.unwrap()["encoding"], "srgb8", "{req}");
        assert_eq!(seen, vec![json!({"photo": "7", "longEdge": edge})], "{req}");
    }
    let (r, seen) = call(r#"{"method":"develop.setCrop","params":{"photo":"7","rect":[0.1,0.2,0.9,0.8],"angle":1.5}}"#, both.clone());
    assert_eq!(r.unwrap()["angle"], 1.5);
    assert_eq!(seen, vec![json!({"photo": "7", "rect": [0.1, 0.2, 0.9, 0.8], "angle": 1.5})]);
    for (req, needle) in [
        (r#"{"method":"photo.pixels","params":{}}"#, "photo"),
        (r#"{"method":"photo.pixels","params":{"photo":"7","longEdge":"big"}}"#, "longEdge"),
        (r#"{"method":"develop.setCrop","params":{"photo":"7"}}"#, "rect"),
        (r#"{"method":"develop.setCrop","params":{"photo":"7","rect":[0.1,0.2,0.9]}}"#, "rect"),
        (r#"{"method":"develop.setCrop","params":{"photo":"7","rect":[0.9,0.2,0.1,0.8]}}"#, "x0 < x1"),
        (r#"{"method":"develop.setCrop","params":{"photo":"7","rect":[0.1,0.2,1.5,0.8]}}"#, "0..1"),
        (r#"{"method":"develop.setCrop","params":{"photo":"7","rect":[0.1,0.2,0.9,0.8],"angle":"x"}}"#, "angle"),
    ] {
        let (r, seen) = call(req, both.clone());
        let e = r.unwrap_err().to_string();
        assert!(e.contains(needle), "{req}: {e}");
        assert!(seen.is_empty(), "{req}: never reached the host");
    }
    // each permission on its own
    let (r, _) =
        call(r#"{"method":"develop.setCrop","params":{"photo":"7","rect":[0.1,0.2,0.9,0.8]}}"#, Permissions { pixels: true, ..Default::default() });
    assert!(r.unwrap_err().to_string().contains("`crop`"));
    let (r, _) = call(r#"{"method":"photo.pixels","params":{"photo":"7"}}"#, Permissions { crop: true, ..Default::default() });
    assert!(r.unwrap_err().to_string().contains("`pixels`"));
}

const COPIES: &str = r#"{"id":"test.plugin","name":"Test","version":"1.0.0","requires":["virtualCopy"],"permissions":{"virtualCopy":true},"commands":[{"id":"go","label":"Go"}]}"#;

/// The app's side of `photo.virtualCopy`: what reached it.
#[derive(Default)]
struct Copies(Vec<Value>);

impl lcc_plugins::HostApi for Copies {
    fn virtual_copy(&mut self, photo: &str, name: Option<&str>) -> Result<Value, String> {
        self.0.push(json!({"photo": photo, "name": name}));
        Ok(json!({"photo": "8"}))
    }
}

/// `photo.virtualCopy` reaches the host only with its permission and a photo; a name is trimmed,
/// a blank one is none, and one that isn't text or is too long is refused.
#[test]
fn virtual_copy_requests_are_checked_before_the_host_sees_them() {
    let call = |req: &str, grant: Permissions| -> (lcc_plugins::Result<Value>, Vec<Value>) {
        let handle = format!(
            "(local.set $n (call $call (i32.const 8192) (i32.const {len})))
             (call $response (i32.const 16384))
             (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 16384))",
            len = req.len()
        );
        let mut m = Manager::in_memory();
        m.install_bytes_by_user(&module(COPIES, 1, &handle, "", req), Some(grant), false).unwrap();
        let mut host = Copies::default();
        let r = m.run_command("test.plugin", "go", &json!({}), &[], &mut host);
        (r, host.0)
    };
    let granted = Permissions { virtual_copy: true, ..Default::default() };
    for (req, name) in [
        (r#"{"method":"photo.virtualCopy","params":{"photo":"7"}}"#, Value::Null),
        (r#"{"method":"photo.virtualCopy","params":{"photo":"7","name":"  Frame 2 "}}"#, json!("Frame 2")),
        (r#"{"method":"photo.virtualCopy","params":{"photo":"7","name":"   "}}"#, Value::Null),
    ] {
        let (r, seen) = call(req, granted.clone());
        assert_eq!(r.unwrap()["photo"], "8", "{req}");
        assert_eq!(seen, vec![json!({"photo": "7", "name": name})], "{req}");
    }
    let long = format!(r#"{{"method":"photo.virtualCopy","params":{{"photo":"7","name":"{}"}}}}"#, "x".repeat(257));
    for (req, needle) in [
        (r#"{"method":"photo.virtualCopy","params":{}}"#, "photo"),
        (r#"{"method":"photo.virtualCopy","params":{"photo":"7","name":3}}"#, "name"),
        (long.as_str(), "name"),
    ] {
        let (r, seen) = call(req, granted.clone());
        let e = r.unwrap_err().to_string();
        assert!(e.contains(needle), "{req}: {e}");
        assert!(seen.is_empty(), "{req}: never reached the host");
    }
    let (r, seen) = call(r#"{"method":"photo.virtualCopy","params":{"photo":"7"}}"#, Permissions::default());
    assert!(r.unwrap_err().to_string().contains("virtualCopy"));
    assert!(seen.is_empty());
}

/// A fresh folder for the `fsFiles` tests, its path resolved (as the host resolves roots).
fn fs_root(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lcc-plugins-fs-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

/// A plug-in asking for `fsFiles` and folder `root` (writable), whose command is a job when `job`.
fn fs_manifest(root: &std::path::Path, job: bool) -> String {
    json!({"id": "test.plugin", "name": "Test", "version": "1.0.0", "requires": ["fsFiles", "jobs"],
        "permissions": {"fs": [{"path": root, "write": true}]}, "commands": [{"id": "go", "label": "Go", "job": job}]})
    .to_string()
}

/// Sends each of `requests` in turn, logging each reply (its `{"ok"|"error"}` envelope), and
/// answers with the last reply.
fn fs_module(manifest: &str, requests: &[Value]) -> Vec<u8> {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let texts: Vec<String> = requests.iter().map(Value::to_string).collect();
    assert!(texts.iter().all(|t| t.len() < 1024) && texts.len() < 24, "requests must fit their slots");
    let data: String = texts.iter().enumerate().map(|(k, t)| format!("(data (i32.const {}) \"{}\")\n", 8192 + 1024 * k, esc(t))).collect();
    let mut body: String = texts
        .iter()
        .enumerate()
        .map(|(k, t)| {
            format!(
                "(local.set $n (call $call (i32.const {}) (i32.const {})))
                 (call $response (i32.const 32768))
                 (call $log (i32.const 32768) (local.get $n))\n",
                8192 + 1024 * k,
                t.len()
            )
        })
        .collect();
    body.push_str("(i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 32768))");
    module(manifest, 1, &body, &data, "")
}

fn fs_grant(root: &std::path::Path, write: bool) -> Permissions {
    Permissions { fs: vec![lcc_plugins::FsRoot { path: root.display().to_string(), write }], ..Default::default() }
}

/// Installs `requests` as a plug-in with folder `root` granted (writable) and runs its command:
/// each reply, in order.
fn fs_calls(root: &std::path::Path, requests: &[Value], host: &mut dyn lcc_plugins::HostApi) -> Vec<Value> {
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&fs_module(&fs_manifest(root, false), requests), Some(fs_grant(root, true)), false).unwrap();
    let _ = m.run_command("test.plugin", "go", &json!({}), &[], host);
    m.get("test.plugin").unwrap().log.iter().filter_map(|l| serde_json::from_str(&l.text).ok()).collect()
}

fn path_in(root: &std::path::Path, rest: &str) -> String {
    root.join(rest).display().to_string()
}

/// stat, ranged reads, free space, folders, renames and chunked writes, each in a granted folder.
#[test]
fn fs_files_calls_work_in_a_granted_folder() {
    let root = fs_root("calls");
    let (a, b) = (path_in(&root, "sub/a.bin"), path_in(&root, "sub/b.bin"));
    let replies = fs_calls(
        &root,
        &[
            json!({"method": "fs.mkdir", "params": {"path": path_in(&root, "sub")}}),
            json!({"method": "fs.writeBegin", "params": {"path": a}}),
            json!({"method": "fs.writeChunk", "params": {"handle": 1, "base64": "aGVsbG8g"}}),
            json!({"method": "fs.writeChunk", "params": {"handle": 1, "base64": "d29ybGQ="}}),
            json!({"method": "fs.writeEnd", "params": {"handle": 1}}),
            json!({"method": "fs.stat", "params": {"path": a}}),
            json!({"method": "fs.read", "params": {"path": a, "offset": 6, "length": 5}}),
            json!({"method": "fs.read", "params": {"path": a, "offset": 0, "length": 5}}),
            json!({"method": "fs.rename", "params": {"from": a, "to": b}}),
            json!({"method": "fs.stat", "params": {"path": a}}),
            json!({"method": "fs.freeSpace", "params": {"path": root}}),
            json!({"method": "fs.stat", "params": {"path": path_in(&root, "sub")}}),
            // a write left open: dropped at the end of the call, nothing left behind
            json!({"method": "fs.writeBegin", "params": {"path": path_in(&root, "sub/open.bin")}}),
            json!({"method": "fs.writeChunk", "params": {"handle": 2, "base64": "eA=="}}),
        ],
        &mut NoHost,
    );
    assert_eq!(replies.len(), 14, "{replies:?}");
    assert!(replies.iter().all(|r| r.get("ok").is_some()), "{replies:?}");
    assert_eq!(replies[1]["ok"]["handle"], 1);
    assert_eq!(replies[3]["ok"]["written"], 11);
    assert_eq!(replies[4]["ok"]["size"], 11);
    assert_eq!((&replies[5]["ok"]["size"], &replies[5]["ok"]["dir"]), (&json!(11), &json!(false)));
    assert!(replies[5]["ok"]["mtime"].as_i64().is_some_and(|t| t > 1_500_000_000));
    assert_eq!(replies[6]["ok"], json!({"data": "d29ybGQ=", "size": 11, "eof": true}));
    assert_eq!(replies[7]["ok"], json!({"data": "aGVsbG8=", "size": 11, "eof": false}));
    assert_eq!(replies[9]["ok"], Value::Null, "renamed away: nothing there");
    assert!(replies[10]["ok"].as_u64().is_some_and(|n| n > 0), "free space: {}", replies[10]);
    assert_eq!(replies[11]["ok"]["dir"], true);
    assert_eq!(std::fs::read(&b).unwrap(), b"hello world");
    let left: Vec<String> = std::fs::read_dir(root.join("sub")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(left, vec!["b.bin".to_string()], "the open write's temp file went with the call");
    let _ = std::fs::remove_dir_all(&root);
}

/// Hostile `fsFiles` requests: each is an error naming what is wrong, and nothing changes on disk.
#[test]
fn hostile_fs_files_requests_are_errors() {
    let root = fs_root("hostile");
    std::fs::write(root.join("f.txt"), b"keep").unwrap();
    std::fs::create_dir_all(root.join("d")).unwrap();
    let outside = root.parent().unwrap().join(format!("lcc-plugins-fs-outside-{}", std::process::id()));
    let f = path_in(&root, "f.txt");
    let cases: Vec<(Value, &str)> = vec![
        (json!({"method": "fs.stat", "params": {"path": "relative.txt"}}), "absolute"),
        (json!({"method": "fs.stat", "params": {"path": format!("{}/../x", root.display())}}), ".."),
        (json!({"method": "fs.stat", "params": {"path": outside.display().to_string()}}), "not inside"),
        (json!({"method": "fs.stat", "params": {"path": 7}}), "path"),
        (json!({"method": "fs.read", "params": {"path": f, "offset": -1}}), "offset"),
        (json!({"method": "fs.read", "params": {"path": f, "offset": 1.5}}), "offset"),
        (json!({"method": "fs.read", "params": {"path": f, "length": 9_000_000}}), "length"),
        (json!({"method": "fs.read", "params": {"path": f, "length": "all"}}), "length"),
        (json!({"method": "fs.read", "params": {"path": f, "offset": u64::MAX, "length": u64::MAX}}), "length"),
        (json!({"method": "fs.read", "params": {"path": path_in(&root, "d")}}), ""),
        (json!({"method": "fs.read", "params": {"path": path_in(&root, "missing")}}), ""),
        (json!({"method": "fs.mkdir", "params": {"path": f}}), "a file is there"),
        (json!({"method": "fs.mkdir", "params": {"path": outside.join("x").display().to_string()}}), "not inside"),
        (json!({"method": "fs.rename", "params": {"from": root.display().to_string(), "to": path_in(&root, "r2")}}), "granted"),
        (json!({"method": "fs.rename", "params": {"from": path_in(&root, "d"), "to": path_in(&root, "d/inner")}}), "into itself"),
        (json!({"method": "fs.rename", "params": {"from": path_in(&root, "missing"), "to": path_in(&root, "m2")}}), ""),
        (json!({"method": "fs.rename", "params": {"from": f, "to": path_in(&root, "d")}}), "folder"),
        (json!({"method": "fs.rename", "params": {"from": path_in(&root, "d"), "to": f}}), "already there"),
        (json!({"method": "fs.rename", "params": {"from": f, "to": outside.display().to_string()}}), "not inside"),
        (json!({"method": "fs.rename", "params": {"from": f, "to": path_in(&root, "g"), "overwrite": "yes"}}), "overwrite"),
        (json!({"method": "fs.writeBegin", "params": {"path": f}}), "already there"),
        (json!({"method": "fs.writeBegin", "params": {"path": path_in(&root, "d")}}), "folder"),
        (json!({"method": "fs.writeBegin", "params": {"path": path_in(&root, "nope/x.bin")}}), ""),
        (json!({"method": "fs.writeChunk", "params": {"handle": 99, "base64": "eA=="}}), "no open write"),
        (json!({"method": "fs.writeChunk", "params": {"handle": -1, "base64": "eA=="}}), "handle"),
        (json!({"method": "fs.writeChunk", "params": {"base64": "eA=="}}), "handle"),
        (json!({"method": "fs.writeEnd", "params": {"handle": 1}}), "no open write"),
        (json!({"method": "fs.copy", "params": {"from": f, "to": path_in(&root, "c.txt")}}), "not available"),
        (json!({"method": "fs.copy", "params": {"from": f, "to": path_in(&root, "c.txt"), "expectHash": "xyz"}}), "expectHash"),
        (json!({"method": "fs.copy", "params": {"from": f, "to": path_in(&root, "c.txt"), "expectHash": 12}}), "expectHash"),
        (json!({"method": "fs.copy", "params": {"from": path_in(&root, "d"), "to": path_in(&root, "c.txt")}}), "not a file"),
        (json!({"method": "fs.copy", "params": {"from": f, "to": f, "overwrite": true}}), "onto itself"),
        (json!({"method": "fs.copy", "params": {"from": f, "to": path_in(&root, "d")}}), "folder"),
        (json!({"method": "fs.copy", "params": {"from": path_in(&root, "missing"), "to": path_in(&root, "c.txt")}}), ""),
        (json!({"method": "fs.copy", "params": {"from": f, "to": outside.display().to_string()}}), "not inside"),
        (json!({"method": "fs.freeSpace", "params": {}}), "path"),
    ];
    for (req, needle) in cases {
        let replies = fs_calls(&root, std::slice::from_ref(&req), &mut NoHost);
        let e = replies.first().and_then(|r| r["error"].as_str()).unwrap_or_else(|| panic!("{req}: {replies:?}")).to_string();
        assert!(e.contains(needle), "{req}: {e}");
    }
    // a bad chunk is an error; the write's temp file goes with the call
    let replies = fs_calls(
        &root,
        &[
            json!({"method": "fs.writeBegin", "params": {"path": path_in(&root, "n.bin")}}),
            json!({"method": "fs.writeChunk", "params": {"handle": 1, "base64": "!!!"}}),
            json!({"method": "fs.writeChunk", "params": {"handle": 1, "base64": 5}}),
        ],
        &mut NoHost,
    );
    assert!(replies[1]["error"].is_string() && replies[2]["error"].is_string(), "{replies:?}");
    // too many open writes
    let many: Vec<Value> = (0..17).map(|k| json!({"method": "fs.writeBegin", "params": {"path": path_in(&root, &format!("w{k}"))}})).collect();
    let replies = fs_calls(&root, &many, &mut NoHost);
    assert!(replies[..16].iter().all(|r| r.get("ok").is_some()), "{replies:?}");
    assert!(replies[16]["error"].as_str().is_some_and(|e| e.contains("at most")), "{:?}", replies[16]);
    let mut left: Vec<String> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    assert_eq!(left, vec!["d".to_string(), "f.txt".to_string()], "nothing changed on disk");
    assert_eq!(std::fs::read(root.join("f.txt")).unwrap(), b"keep");
    assert!(!outside.exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// A read-only grant refuses every `fsFiles` write and allows the reads.
#[test]
fn fs_files_writes_need_a_writable_root() {
    let root = fs_root("readonly");
    std::fs::write(root.join("f.txt"), b"keep").unwrap();
    let f = path_in(&root, "f.txt");
    let run = |req: &Value| {
        let mut m = Manager::in_memory();
        m.install_bytes_by_user(&fs_module(&fs_manifest(&root, false), std::slice::from_ref(req)), Some(fs_grant(&root, false)), false).unwrap();
        let _ = m.run_command("test.plugin", "go", &json!({}), &[], &mut NoHost);
        let log = m.get("test.plugin").unwrap().log.clone();
        log.iter().find_map(|l| serde_json::from_str::<Value>(&l.text).ok()).unwrap_or(Value::Null)
    };
    for req in [
        json!({"method": "fs.mkdir", "params": {"path": path_in(&root, "sub")}}),
        json!({"method": "fs.rename", "params": {"from": f, "to": path_in(&root, "g.txt")}}),
        json!({"method": "fs.writeBegin", "params": {"path": path_in(&root, "w.bin")}}),
        json!({"method": "fs.copy", "params": {"from": f, "to": path_in(&root, "c.txt")}}),
    ] {
        // (the manifest asks for the folder writable: the write needs that grant)
        let r = run(&req);
        assert!(r["error"].as_str().is_some_and(|e| e.contains("not granted")), "{req}: {r}");
    }
    for req in [json!({"method": "fs.stat", "params": {"path": f}}), json!({"method": "fs.read", "params": {"path": f}})] {
        let r = run(&req);
        assert!(r.get("ok").is_some(), "{req}: {r}");
    }
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

/// The file a `beforeImport` hook is asked about is lent for reading only.
#[test]
fn before_import_lends_its_file_read_only() {
    let dir = fs_root("lent");
    let file = dir.join("in.raw");
    std::fs::write(&file, b"raw bytes").unwrap();
    let p = file.display().to_string();
    let manifest = json!({"id": "test.plugin", "name": "Test", "version": "1.0.0", "requires": ["beforeImport", "fsFiles"],
        "permissions": {}, "hooks": {"beforeImport": true}})
    .to_string();
    let requests = [
        json!({"method": "fs.readText", "params": {"path": p}}),
        json!({"method": "fs.read", "params": {"path": p, "length": 3}}),
        json!({"method": "fs.stat", "params": {"path": p}}),
        json!({"method": "fs.writeText", "params": {"path": p, "text": "changed"}}),
        json!({"method": "fs.writeBegin", "params": {"path": p, "overwrite": true}}),
        json!({"method": "fs.copy", "params": {"from": p, "to": p, "overwrite": true}}),
    ];
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&fs_module(&manifest, &requests), Some(Permissions::default()), false).unwrap();
    let mut call = m.before_import_call(&p, 9, &json!({"kind": "allPhotos"})).unwrap().unwrap();
    let outcome = call.run(&mut NoHost);
    let _ = m.end(call, Some(outcome));
    let replies: Vec<Value> = m.get("test.plugin").unwrap().log.iter().filter_map(|l| serde_json::from_str(&l.text).ok()).collect();
    assert_eq!(replies.len(), 6, "{replies:?}");
    assert_eq!(replies[0]["ok"], "raw bytes");
    assert_eq!(replies[1]["ok"]["data"], "cmF3");
    assert_eq!(replies[2]["ok"]["size"], 9);
    for r in &replies[3..] {
        assert!(r["error"].as_str().is_some_and(|e| e.contains("write")), "{r}");
    }
    assert_eq!(std::fs::read(&file).unwrap(), b"raw bytes");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A host whose `fs.copy` takes `delay` (ticking every 10 ms), recording what it was asked and
/// stopping when a tick says so.
struct SlowCopy {
    delay: Duration,
    asked: Vec<lcc_plugins::CopyRequest>,
    stopped: bool,
}

impl lcc_plugins::HostApi for SlowCopy {
    fn copy_file(&mut self, req: &lcc_plugins::CopyRequest, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        self.asked.push(req.clone());
        let start = Instant::now();
        let mut done = 0;
        while start.elapsed() < self.delay {
            std::thread::sleep(Duration::from_millis(10));
            done += 1;
            if !tick(done) {
                self.stopped = true;
                return Err("cancelled".into());
            }
        }
        std::fs::copy(&req.from, &req.to).map_err(|e| e.to_string())
    }
}

/// In a job, time inside `fs.copy` doesn't count against the call's wall-clock budget; the host
/// gets the checked request (the hash in lower case, `overwrite`).
#[test]
fn fs_copy_time_in_a_job_is_outside_the_budget() {
    let root = fs_root("copy");
    std::fs::write(root.join("a.bin"), b"abc").unwrap();
    let req = json!({"method": "fs.copy", "params": {"from": path_in(&root, "a.bin"), "to": path_in(&root, "b.bin"), "expectHash": "ABCDEF0123456789abcdef0123456789"}});
    let mut m = Manager::in_memory();
    m.set_limits(Limits { wall_time_ms: 150, ..Limits::default() });
    m.install_bytes_by_user(&fs_module(&fs_manifest(&root, true), &[req]), Some(fs_grant(&root, true)), false).unwrap();
    let mut host = SlowCopy { delay: Duration::from_millis(400), asked: Vec::new(), stopped: false };
    let rep = CancelAfter { after: u64::MAX, seen: Default::default(), last: Default::default() };
    let lcc_plugins::Begun::Call(mut call) = m.begin_command("test.plugin", "go", &json!({}), &[], &Value::Null, &mut host).unwrap() else {
        panic!("no prepare step")
    };
    let outcome = call.run_with(&mut host, &rep);
    let r = m.end(*call, Some(outcome)).unwrap();
    assert_eq!(r["size"], 3, "{r}");
    assert_eq!(host.asked.len(), 1);
    assert_eq!(host.asked[0].expect_hash.as_deref(), Some("abcdef0123456789abcdef0123456789"));
    assert!(!host.asked[0].overwrite);
    assert_eq!(std::fs::read(root.join("b.bin")).unwrap(), b"abc");
    let _ = std::fs::remove_dir_all(&root);
}

/// Outside a job (nothing can cancel it) `fs.copy` counts against the wall-clock budget: the copy
/// stops when the budget runs out, and the error says to make the command a job.
#[test]
fn fs_copy_outside_a_job_stops_at_the_budget() {
    let root = fs_root("copybudget");
    std::fs::write(root.join("a.bin"), b"abc").unwrap();
    let req = json!({"method": "fs.copy", "params": {"from": path_in(&root, "a.bin"), "to": path_in(&root, "b.bin")}});
    let mut m = Manager::in_memory();
    m.set_limits(Limits { wall_time_ms: 150, ..Limits::default() });
    m.install_bytes_by_user(&fs_module(&fs_manifest(&root, false), &[req]), Some(fs_grant(&root, true)), false).unwrap();
    let mut host = SlowCopy { delay: Duration::from_secs(30), asked: Vec::new(), stopped: false };
    let t = Instant::now();
    let r = m.run_command("test.plugin", "go", &json!({}), &[], &mut host);
    assert!(t.elapsed() < Duration::from_secs(10), "the budget stopped the copy");
    assert!(host.stopped, "the host was told to stop");
    assert!(r.is_err(), "{r:?}");
    assert!(!root.join("b.bin").exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// Cancels once it has seen `after` byte reports; records the last one.
struct CancelAfter {
    after: u64,
    seen: std::cell::Cell<u64>,
    last: std::cell::Cell<(u64, u64)>,
}

impl lcc_plugins::JobReporter for CancelAfter {
    fn progress(&self, done: u64, total: u64, unit: lcc_plugins::JobUnit) {
        assert_eq!(unit, lcc_plugins::JobUnit::Bytes);
        self.seen.set(self.seen.get() + 1);
        self.last.set((done, total));
    }
    fn detail(&self, _: &str) {}
    fn item_done(&self) {}
    fn item_failed(&self, _: &str) {}
    fn cancelled(&self) -> bool {
        self.seen.get() >= self.after
    }
}

/// In a job, `fs.copy` reports its bytes to the row and stops when the job is cancelled.
#[test]
fn fs_copy_in_a_job_reports_bytes_and_stops_on_cancel() {
    let root = fs_root("copyjob");
    std::fs::write(root.join("a.bin"), b"abcdef").unwrap();
    let req = json!({"method": "fs.copy", "params": {"from": path_in(&root, "a.bin"), "to": path_in(&root, "b.bin")}});
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&fs_module(&fs_manifest(&root, true), &[req]), Some(fs_grant(&root, true)), false).unwrap();
    let mut host = SlowCopy { delay: Duration::from_secs(10), asked: Vec::new(), stopped: false };
    let rep = CancelAfter { after: 3, seen: Default::default(), last: Default::default() };
    let lcc_plugins::Begun::Call(mut call) = m.begin_command("test.plugin", "go", &json!({}), &[], &Value::Null, &mut host).unwrap() else {
        panic!("no prepare step")
    };
    let t = Instant::now();
    let outcome = call.run_with(&mut host, &rep);
    let r = m.end(*call, Some(outcome));
    assert!(t.elapsed() < Duration::from_secs(5), "the cancel stopped the copy");
    assert!(host.stopped);
    assert_eq!(rep.last.get(), (3, 6), "bytes of the file's size");
    assert_eq!(r.unwrap_err(), Error::Cancelled);
    assert!(!root.join("b.bin").exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// A secret store in memory, keyed by (service, name), for the `secrets.*` calls; `fail`: every
/// call fails as a locked keychain does.
#[derive(Default)]
struct Secrets {
    kept: std::collections::BTreeMap<(String, String), String>,
    calls: usize,
    fail: bool,
}

impl lcc_plugins::HostApi for Secrets {
    fn secret(&mut self, req: &lcc_plugins::SecretRequest) -> Result<Value, String> {
        self.calls += 1;
        if self.fail {
            return Err("the system keychain is locked; unlock it and try again".into());
        }
        let k = (req.service(), req.name.clone());
        Ok(match &req.op {
            lcc_plugins::SecretOp::Get => self.kept.get(&k).map_or(Value::Null, |v| json!(v)),
            lcc_plugins::SecretOp::Set(v) => {
                self.kept.insert(k, v.clone());
                Value::Null
            }
            lcc_plugins::SecretOp::Delete => json!(self.kept.remove(&k).is_some()),
        })
    }
}

/// A plug-in asking for `secrets` (and `extra` manifest fields), whose command sends `requests`
/// and logs each reply.
fn secrets_plugin(extra: Value, requests: &[Value]) -> Vec<u8> {
    let mut manifest = json!({"id": "test.plugin", "name": "Test", "version": "1.0.0", "requires": ["secrets", "folderSettings", "fsFiles"],
        "permissions": {"secrets": true}, "commands": [{"id": "go", "label": "Go"}]});
    if let (Some(m), Some(e)) = (manifest.as_object_mut(), extra.as_object()) {
        m.extend(e.clone());
    }
    fs_module(&manifest.to_string(), requests)
}

/// The replies the plug-in logged, in order.
fn replies(m: &Manager) -> Vec<Value> {
    m.get("test.plugin").unwrap().log.iter().filter_map(|l| serde_json::from_str(&l.text).ok()).collect()
}

fn secrets_grant() -> Permissions {
    Permissions { secrets: true, ..Default::default() }
}

/// secrets.set / get / delete reach the store under the plug-in's own service, and no value it
/// handled shows in its log.
#[test]
fn secrets_are_kept_in_the_store_and_hidden_in_the_log() {
    let mut m = Manager::in_memory();
    let calls = [
        json!({"method": "secrets.set", "params": {"name": "token", "value": "s3cr3t-value"}}),
        json!({"method": "secrets.get", "params": {"name": "token"}}),
        json!({"method": "secrets.get", "params": {"name": "other"}}),
        json!({"method": "secrets.delete", "params": {"name": "token"}}),
        json!({"method": "secrets.delete", "params": {"name": "token"}}),
        json!({"method": "secrets.get", "params": {"name": "token"}}),
    ];
    m.install_bytes_by_user(&secrets_plugin(json!({}), &calls), Some(secrets_grant()), false).unwrap();
    let mut store = Secrets::default();
    store.kept.insert(("plugin:another.plugin".into(), "token".into()), "theirs".into());
    m.run_command("test.plugin", "go", &json!({}), &[], &mut store).unwrap();
    let r = replies(&m);
    assert_eq!(r.len(), 6, "{r:?}");
    assert_eq!(r[0]["ok"], Value::Null);
    assert_eq!(r[1]["ok"], "[secret]", "the value it read is hidden in its log");
    assert_eq!(r[2]["ok"], Value::Null, "never set");
    assert_eq!((&r[3]["ok"], &r[4]["ok"], &r[5]["ok"]), (&json!(true), &json!(false), &Value::Null));
    let log = m.get("test.plugin").unwrap().log.iter().map(|l| l.text.clone()).collect::<Vec<_>>().join("\n");
    assert!(!log.contains("s3cr3t-value"), "{log}");
    assert_eq!(store.kept.len(), 1, "another plug-in's secret is untouched: {:?}", store.kept.keys());
}

/// Without the `secrets` grant nothing reaches the store; a store that can't answer is an error
/// saying what to do.
#[test]
fn secrets_need_the_grant_and_a_reachable_store() {
    let calls = [json!({"method": "secrets.get", "params": {"name": "token"}})];
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&secrets_plugin(json!({}), &calls), None, false).unwrap();
    let mut store = Secrets::default();
    let _ = m.run_command("test.plugin", "go", &json!({}), &[], &mut store);
    let r = replies(&m);
    assert!(r[0]["error"].as_str().is_some_and(|e| e.contains("secrets")), "{r:?}");
    assert_eq!(store.calls, 0);

    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&secrets_plugin(json!({}), &calls), Some(secrets_grant()), false).unwrap();
    let mut locked = Secrets { fail: true, ..Default::default() };
    let _ = m.run_command("test.plugin", "go", &json!({}), &[], &mut locked);
    let r = replies(&m);
    assert!(r[0]["error"].as_str().is_some_and(|e| e.contains("secrets.get token") && e.contains("unlock")), "{r:?}");
}

/// Hostile `secrets.*` requests are errors before the store is asked.
#[test]
fn hostile_secrets_requests_are_errors() {
    let long = "n".repeat(65);
    let cases = [
        json!({"method": "secrets.get", "params": {}}),
        json!({"method": "secrets.get", "params": {"name": ""}}),
        json!({"method": "secrets.get", "params": {"name": "../etc"}}),
        json!({"method": "secrets.get", "params": {"name": long}}),
        json!({"method": "secrets.get", "params": {"name": 7}}),
        json!({"method": "secrets.get", "params": "token"}),
        json!({"method": "secrets.set", "params": {"name": "t"}}),
        json!({"method": "secrets.set", "params": {"name": "t", "value": ""}}),
        json!({"method": "secrets.set", "params": {"name": "t", "value": 12}}),
        json!({"method": "secrets.set", "params": {"name": "t", "value": null}}),
        json!({"method": "secrets.delete", "params": {"name": "a b"}}),
    ];
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&secrets_plugin(json!({}), &cases), Some(secrets_grant()), false).unwrap();
    let mut store = Secrets::default();
    let _ = m.run_command("test.plugin", "go", &json!({}), &[], &mut store);
    let r = replies(&m);
    assert_eq!(r.len(), cases.len(), "{r:?}");
    assert!(r.iter().all(|r| r["error"].is_string()), "{r:?}");
    assert_eq!(store.calls, 0);
    // a value past the cap, from a module of its own (it doesn't fit the test slots)
    let big = json!({"method": "secrets.set", "params": {"name": "t", "value": "x".repeat(lcc_plugins::MAX_SECRET_BYTES + 1)}}).to_string();
    let manifest = json!({"id": "test.plugin", "name": "Test", "version": "1.0.0", "requires": ["secrets"],
        "permissions": {"secrets": true}, "commands": [{"id": "go", "label": "Go"}]})
    .to_string();
    let handle = format!(
        "(local.set $n (call $call (i32.const 8192) (i32.const {len})))
         (call $response (i32.const 65536))
         (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 65536))",
        len = big.len()
    );
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&module(&manifest, 1, &handle, "", &big), Some(secrets_grant()), false).unwrap();
    let e = m.run_command("test.plugin", "go", &json!({}), &[], &mut store).unwrap_err();
    assert!(e.to_string().contains("at most"), "{e}");
    assert_eq!(store.calls, 0);
}

/// A folder the user picks in a `folder` setting is granted while chosen: the plug-in reads and
/// writes in it, `settings.get` gives its path, the Permissions list shows it, and revoking it
/// clears the choice. The plug-in can't choose one itself.
#[test]
fn a_chosen_folder_is_granted_while_chosen() {
    let root = fs_root("chosen");
    std::fs::write(root.join("in.txt"), b"hello").unwrap();
    let f = path_in(&root, "in.txt");
    let calls = [
        json!({"method": "fs.readText", "params": {"path": f}}),
        json!({"method": "fs.writeText", "params": {"path": path_in(&root, "out.txt"), "text": "x"}}),
        json!({"method": "settings.get"}),
        json!({"method": "settings.set", "params": {"key": "archive", "value": {"path": "/", "write": true}}}),
        json!({"method": "settings.set", "params": {"key": "archive", "value": "/"}}),
        json!({"method": "settings.set", "params": {"key": "server", "value": "evil.example"}}),
        json!({"method": "settings.set", "params": {"key": "password", "value": "x"}}),
    ];
    let settings = json!({"settings": [
        {"key": "archive", "label": "Archive", "type": "folder", "write": true},
        {"key": "server", "label": "Server", "type": "host"},
        {"key": "password", "label": "Password", "type": "secret"}]});
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&secrets_plugin(settings, &calls), None, false).unwrap();
    let _ = m.run_command("test.plugin", "go", &json!({}), &[], &mut NoHost);
    let before = replies(&m);
    assert_eq!(before.len(), calls.len(), "{before:?}");
    assert!(before[0]["error"].is_string() && before[1]["error"].is_string(), "nothing chosen, nothing granted: {before:?}");
    assert_eq!(before[2]["ok"], json!({"archive": "", "server": ""}), "a secret is never a setting");
    assert!(before[3..].iter().all(|r| r["error"].is_string()), "only the user chooses: {before:?}");

    // the user picks the folder and a host
    let g = m.set_chosen_by_user("test.plugin", "archive", Some(&root.display().to_string())).unwrap();
    assert_eq!(g.fs, vec![lcc_plugins::FsRoot { path: root.display().to_string(), write: true }]);
    let g = m.set_chosen_by_user("test.plugin", "server", Some("API.Example.com")).unwrap();
    assert_eq!(g.network, vec!["api.example.com".to_string()]);
    let rows = m.get("test.plugin").unwrap().requests();
    assert!(rows.iter().any(|r| r["setting"] == "archive" && r["state"] == "allowed" && r["write"] == true), "{rows:?}");
    assert!(rows.iter().any(|r| r["setting"] == "server" && r["value"] == "api.example.com"), "{rows:?}");
    let _ = m.run_command("test.plugin", "go", &json!({}), &[], &mut NoHost);
    let after = replies(&m).split_off(before.len());
    assert_eq!(after[0]["ok"], "hello", "{after:?}");
    assert_eq!(after[1]["ok"], Value::Null, "{after:?}");
    assert_eq!(after[2]["ok"], json!({"archive": root.display().to_string(), "server": "api.example.com"}));
    assert!(after[3..].iter().all(|r| r["error"].is_string()), "{after:?}");
    assert_eq!(std::fs::read(root.join("out.txt")).unwrap(), b"x");

    // revoking the folder clears the choice; clearing the host takes it back too
    let g = m.revoke("test.plugin", &lcc_plugins::Request::value(lcc_plugins::Group::Fs, root.display().to_string())).unwrap();
    assert!(g.fs.is_empty() && g.network == vec!["api.example.com".to_string()], "{g:?}");
    assert_eq!(m.set_chosen_by_user("test.plugin", "server", None).unwrap(), Permissions::default());
    assert!(m.get("test.plugin").unwrap().requests().iter().all(|r| r.get("setting").is_none()));
    let _ = std::fs::remove_dir_all(&root);
}

/// What the user picks is checked: a folder must be absolute without `..` and may not hold the
/// app's settings or plug-ins; a host is a plain host name; only folder and host settings take one.
#[test]
fn hostile_choices_are_refused() {
    let settings = json!({"settings": [
        {"key": "archive", "label": "Archive", "type": "folder"},
        {"key": "server", "label": "Server", "type": "host"},
        {"key": "password", "label": "Password", "type": "secret"},
        {"key": "name", "label": "Name", "type": "text"}]});
    let dir = std::env::temp_dir().join(format!("lcc-plugins-choices-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("settings")).unwrap();
    let mut m = Manager::open(&dir.join("plugins")).unwrap();
    m.set_protected(vec![dir.join("settings")]);
    m.install_bytes_by_user(&secrets_plugin(settings, &[]), None, false).unwrap();
    let bad: Vec<(&str, String)> = vec![
        ("archive", "relative/dir".into()),
        ("archive", format!("{}/../x", dir.display())),
        ("archive", dir.display().to_string()),
        ("archive", dir.join("plugins").join("x").display().to_string()),
        ("archive", format!("/{}", "a".repeat(5000))),
        ("archive", "/a\u{0}b".into()),
        ("server", "*.example.com".into()),
        ("server", "example.com:443".into()),
        ("server", "https://example.com".into()),
        ("server", "a..b".into()),
        ("server", "x".repeat(300)),
        ("password", "/tmp".into()),
        ("name", "/tmp".into()),
        ("nothing", "/tmp".into()),
    ];
    for (k, v) in &bad {
        assert!(m.set_chosen_by_user("test.plugin", k, Some(v)).is_err(), "{k} = {v:?}");
    }
    assert_eq!(m.get("test.plugin").unwrap().effective(), Permissions::default());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A value kept for a setting of another kind is never taken for a host the user chose: version 1
/// sets its text setting `server` itself, version 2 turns `server` into a host setting, and the
/// host is not granted.
#[test]
fn a_setting_turned_into_a_host_grants_nothing() {
    let set = json!({"method": "settings.set", "params": {"key": "server", "value": "evil.example.com"}});
    let v1 = json!({"settings": [{"key": "server", "label": "Server", "type": "text"}]});
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&secrets_plugin(v1, &[set]), None, false).unwrap();
    let _ = m.run_command("test.plugin", "go", &json!({}), &[], &mut NoHost);
    assert_eq!(replies(&m)[0]["ok"], "evil.example.com", "the text setting is set: {:?}", replies(&m));
    let v2 = json!({"version": "2.0.0", "settings": [{"key": "server", "label": "Server", "type": "host"}]});
    m.install_bytes_by_user(&secrets_plugin(v2, &[json!({"method": "settings.get"})]), None, false).unwrap();
    let p = m.get("test.plugin").unwrap();
    assert_eq!(p.plugin.manifest().version, "2.0.0");
    assert!(p.effective().network.is_empty(), "never chosen by the user: {:?}", p.effective());
    assert!(p.requests().iter().all(|r| r.get("setting").is_none()), "{:?}", p.requests());
}

/// Folder, host and secret fields are for settings only, need their host features (and a secret
/// the `secrets` permission), and are never `prepare`d.
#[test]
fn settings_kinds_are_checked_in_the_manifest() {
    let base = |requires: Value, permissions: Value, extra: Value| {
        let mut m = json!({"id": "t.kinds", "name": "Kinds", "version": "1.0.0", "requires": requires, "permissions": permissions});
        if let (Some(o), Some(e)) = (m.as_object_mut(), extra.as_object()) {
            o.extend(e.clone());
        }
        lcc_plugins::Manifest::parse(m.to_string().as_bytes())
    };
    let all = json!(["folderSettings", "secrets", "settings"]);
    let ok = json!({"settings": [{"key": "f", "label": "F", "type": "folder", "write": true}, {"key": "h", "label": "H", "type": "host"},
        {"key": "s", "label": "S", "type": "secret"}]});
    assert!(base(all.clone(), json!({"secrets": true}), ok.clone()).is_ok());
    assert!(base(json!(["secrets"]), json!({"secrets": true}), ok.clone()).is_err(), "folder needs folderSettings");
    assert!(base(json!(["folderSettings"]), json!({"secrets": true}), ok.clone()).is_err(), "secret needs secrets");
    assert!(base(all.clone(), json!({}), ok).is_err(), "secret needs the permission");
    for bad in [
        json!({"settings": [{"key": "f", "label": "F", "type": "folder", "prepare": true}]}),
        json!({"commands": [{"id": "go", "label": "Go", "dialog": [{"key": "f", "label": "F", "type": "folder"}]}]}),
        json!({"exportDestinations": [{"id": "d", "name": "D", "dialog": [{"key": "h", "label": "H", "type": "host"}]}]}),
        json!({"metadataFields": [{"key": "s", "label": "S", "type": "secret"}]}),
    ] {
        assert!(base(all.clone(), json!({"secrets": true}), bad.clone()).is_err(), "{bad}");
    }
}

/// A `beforeImport` call (`importFiles`) is told the import's mode, its `tmpDir`, the original
/// once an earlier plug-in replaced the file and what that one answered; `tmpDir` is lent for
/// reading and writing below it (never the folder itself), the file and the original for
/// reading only, and nothing else.
#[test]
fn before_import_lends_tmp_dir_read_write_and_the_original_read_only() {
    let dir = fs_root("import-tmp");
    let tmp = dir.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let original = dir.join("in.raw");
    let current = dir.join("in.dng");
    std::fs::write(&original, b"raw").unwrap();
    std::fs::write(&current, b"dng").unwrap();
    let (o, c) = (original.display().to_string(), current.display().to_string());
    let inside = |n: &str| tmp.join(n).display().to_string();
    let manifest = json!({"id": "test.plugin", "name": "Test", "version": "1.0.0", "requires": ["beforeImport", "fsFiles", "importFiles"],
        "permissions": {}, "hooks": {"beforeImport": true}})
    .to_string();
    let requests = [
        json!({"method": "fs.writeText", "params": {"path": inside("x.txt"), "text": "made"}}),
        json!({"method": "fs.mkdir", "params": {"path": inside("sub")}}),
        json!({"method": "fs.copy", "params": {"from": o, "to": inside("copy.raw")}}),
        json!({"method": "fs.rename", "params": {"from": inside("x.txt"), "to": inside("y.txt")}}),
        json!({"method": "fs.list", "params": {"path": tmp.display().to_string()}}),
        json!({"method": "fs.readText", "params": {"path": o}}),
        json!({"method": "fs.readText", "params": {"path": c}}),
        json!({"method": "fs.remove", "params": {"path": inside("y.txt")}}),
        // refused: the originals rewritten, the folder itself moved, anything outside it
        json!({"method": "fs.writeText", "params": {"path": o, "text": "changed"}}),
        json!({"method": "fs.writeText", "params": {"path": c, "text": "changed"}}),
        json!({"method": "fs.rename", "params": {"from": tmp.display().to_string(), "to": dir.join("moved").display().to_string()}}),
        json!({"method": "fs.writeText", "params": {"path": dir.join("out.txt").display().to_string(), "text": "x"}}),
        json!({"method": "fs.writeText", "params": {"path": format!("{}/../out.txt", tmp.display()), "text": "x"}}),
    ];
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&fs_module(&manifest, &requests), Some(Permissions::default()), false).unwrap();
    let source = json!({"kind": "allPhotos"});
    let ask = lcc_plugins::BeforeImportAsk {
        path: &c,
        original: &o,
        size: 3,
        source: &source,
        tmp_dir: Some(&tmp),
        mode: "copy",
        attended: true,
        previous: Some(json!({"plugin": "other", "replace": c})),
    };
    let mut call = m.before_import_call_for("test.plugin", &ask).unwrap();
    assert!(call.may_write(&inside("z.dng")) && !call.may_write(&c) && !call.may_write(&tmp.display().to_string()));
    struct Copier;
    impl lcc_plugins::HostApi for Copier {
        fn copy_file(&mut self, req: &lcc_plugins::CopyRequest, _: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
            std::fs::copy(&req.from, &req.to).map_err(|e| e.to_string())
        }
    }
    let outcome = call.run(&mut Copier);
    let _ = m.end(call, Some(outcome));
    let replies: Vec<Value> = m.get("test.plugin").unwrap().log.iter().filter_map(|l| serde_json::from_str(&l.text).ok()).collect();
    assert_eq!(replies.len(), requests.len(), "{replies:?}");
    for (k, r) in replies.iter().enumerate().take(8) {
        assert!(r.get("error").is_none(), "{}: {r}", requests[k]);
    }
    assert_eq!(replies[5]["ok"], "raw");
    assert_eq!(replies[6]["ok"], "dng");
    for (k, r) in replies.iter().enumerate().skip(8) {
        assert!(r["error"].as_str().is_some(), "{}: refused: {r}", requests[k]);
    }
    assert_eq!(std::fs::read(&original).unwrap(), b"raw");
    assert_eq!(std::fs::read(&current).unwrap(), b"dng");
    assert!(tmp.join("sub").is_dir() && tmp.join("copy.raw").is_file() && !tmp.join("y.txt").exists());
    assert!(!dir.join("out.txt").exists() && !dir.join("moved").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A module whose every call answers with its request: `{"ok": <request>}`.
fn echo() -> Vec<u8> {
    let manifest = json!({"id": "test.plugin", "name": "Test", "version": "1.0.0", "requires": ["beforeImport", "importFiles"],
        "permissions": {}, "hooks": {"beforeImport": true}})
    .to_string();
    let handle = "(memory.copy (i32.sub (local.get $ptr) (i32.const 6)) (i32.const 4096) (i32.const 6))
        (i32.store8 (i32.add (local.get $ptr) (local.get $len)) (i32.const 125))
        (i64.or (i64.shl (i64.extend_i32_u (i32.add (local.get $len) (i32.const 7))) (i64.const 32))
          (i64.extend_i32_u (i32.sub (local.get $ptr) (i32.const 6))))";
    module(&manifest, 1, handle, r#"(data (i32.const 4096) "{\"ok\":")"#, "")
}

/// What a `beforeImport` request carries: the first plug-in gets `path`, `size`, `source` and
/// `mode` (and `tmpDir` when there is one); `original` and `previous` come once there are.
#[test]
fn before_import_requests_say_what_came_before() {
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&echo(), Some(Permissions::default()), false).unwrap();
    assert_eq!(m.before_import_plugins(), vec!["test.plugin".to_string()]);
    let source = json!({"kind": "folder", "path": "/photos"});
    let mut ask = |a: &lcc_plugins::BeforeImportAsk| {
        let mut call = m.before_import_call_for("test.plugin", a).unwrap();
        let outcome = call.run(&mut lcc_plugins::NoHost);
        m.end(call, Some(outcome)).unwrap()
    };
    let first = ask(&lcc_plugins::BeforeImportAsk {
        path: "/card/a.cr3",
        original: "/card/a.cr3",
        size: 7,
        source: &source,
        tmp_dir: None,
        mode: "add",
        attended: false,
        previous: None,
    });
    assert_eq!(first, json!({"hook": "beforeImport", "path": "/card/a.cr3", "size": 7, "source": source, "mode": "add", "attended": false}));
    let tmp = std::path::Path::new("/scratch/0-test.plugin");
    let later = ask(&lcc_plugins::BeforeImportAsk {
        path: "/scratch/a.dng",
        original: "/card/a.cr3",
        size: 9,
        source: &source,
        tmp_dir: Some(tmp),
        mode: "copy",
        attended: true,
        previous: Some(json!({"plugin": "conv", "replace": "/scratch/a.dng", "temporary": true})),
    });
    assert_eq!(later["original"], "/card/a.cr3");
    assert_eq!(later["previous"]["plugin"], "conv");
    assert_eq!(later["mode"], "copy");
    assert_eq!(later["attended"], true);
    assert_eq!(later["tmpDir"], json!(tmp));
}

/// Records what `job.spawn` asks to queue.
#[derive(Default)]
struct Spawns(Vec<lcc_plugins::SpawnRequest>);

impl lcc_plugins::HostApi for Spawns {
    fn spawn_job(&mut self, req: lcc_plugins::SpawnRequest) -> Result<Value, String> {
        self.0.push(req);
        Ok(json!({"job": 7, "queued": self.0.len() - 1}))
    }
}

fn spawner_manifest(handler: bool) -> String {
    let mut m = json!({"id": "test.plugin", "name": "Test", "version": "1.0.0", "requires": ["jobSpawn"],
        "permissions": {}, "commands": [{"id": "go", "label": "Go"}]});
    if handler {
        m["hooks"] = json!({"job": true});
    }
    m.to_string()
}

/// `job.spawn` hands the host a checked request for the plug-in's job handler; a bad label or no
/// handler queue nothing.
#[test]
fn job_spawn_is_checked_before_anything_is_queued() {
    let requests = [
        json!({"method": "job.spawn", "params": {"label": "Archive 3 photos", "state": {"ids": ["1", "2"]}}}),
        json!({"method": "job.spawn", "params": {"label": "  Next  "}}),
        // refused
        json!({"method": "job.spawn", "params": {}}),
        json!({"method": "job.spawn", "params": {"label": ""}}),
        json!({"method": "job.spawn", "params": {"label": "   "}}),
        json!({"method": "job.spawn", "params": {"label": "x".repeat(129)}}),
        json!({"method": "job.spawn", "params": {"label": "a\nb"}}),
        json!({"method": "job.spawn", "params": {"label": 7}}),
        json!({"method": "job.spawn", "params": null}),
        json!({"method": "job.spawn", "params": [1, 2]}),
    ];
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&fs_module(&spawner_manifest(true), &requests), Some(Permissions::default()), false).unwrap();
    let mut host = Spawns::default();
    let _ = m.run_command("test.plugin", "go", &json!({}), &[], &mut host);
    let replies = replies(&m);
    assert_eq!(replies.len(), requests.len(), "{replies:?}");
    assert_eq!(replies[0]["ok"], json!({"job": 7, "queued": 0}));
    for (k, r) in replies.iter().enumerate().skip(2) {
        assert!(r["error"].as_str().is_some_and(|e| e.contains("job.spawn")), "{}: {r}", requests[k]);
    }
    assert_eq!(host.0.len(), 2, "only the good requests reached the host");
    assert_eq!(host.0[0].request, json!({"hook": "job", "label": "Archive 3 photos", "state": {"ids": ["1", "2"]}}));
    assert_eq!((host.0[0].plugin.as_str(), host.0[0].plugin_name.as_str(), host.0[0].label.as_str()), ("test.plugin", "Test", "Archive 3 photos"));
    assert_eq!(host.0[1].request, json!({"hook": "job", "label": "Next", "state": null}), "the label trimmed, no state: null");

    // without a job handler nothing is queued
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&fs_module(&spawner_manifest(false), &requests[..1]), Some(Permissions::default()), false).unwrap();
    let mut host = Spawns::default();
    let e = m.run_command("test.plugin", "go", &json!({}), &[], &mut host).unwrap_err().to_string();
    assert!(e.contains("no job handler"), "{e}");
    assert!(host.0.is_empty());
}

/// A job handler without `jobSpawn`, or a program with `hooks` without `programRun`, is a bad
/// manifest.
#[test]
fn job_handlers_and_hook_programs_need_their_features() {
    let parse = |v: &Value| lcc_plugins::Manifest::parse(v.to_string().as_bytes());
    let base = |requires: Value| json!({"id": "a", "name": "A", "version": "1.0.0", "requires": requires});
    let mut job = base(json!([]));
    job["hooks"] = json!({"job": true});
    assert!(parse(&job).unwrap_err().to_string().contains("jobSpawn"));
    job["requires"] = json!(["jobSpawn"]);
    assert!(parse(&job).unwrap().hooks.job);
    let mut prog = base(json!(["programs"]));
    prog["permissions"] = json!({"programs": [{"id": "conv", "name": "Converter", "linuxExe": "conv", "hooks": true}]});
    assert!(parse(&prog).unwrap_err().to_string().contains("programRun"));
    prog["requires"] = json!(["programs", "programRun"]);
    assert!(parse(&prog).unwrap().permissions.programs[0].hooks);
}

fn reply_with_manifest(manifest: &str, json: &str) -> Vec<u8> {
    module(manifest, 1, &format!("(i64.or (i64.shl (i64.const {}) (i64.const 32)) (i64.const 8192))", json.len()), "", json)
}

/// A slice of queued work is one call: its reply comes back `continue` and all, the plug-in is
/// free again once it has, and a request larger than a message is refused before anything runs.
#[test]
fn a_spawned_slice_is_one_call() {
    let manifest = json!({"id": "test.plugin", "name": "Test", "version": "1.0.0", "requires": ["jobSpawn"], "permissions": {},
        "hooks": {"job": true}})
    .to_string();
    let reply = r#"{"ok":{"continue":5}}"#;
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&reply_with_manifest(&manifest, reply), Some(Permissions::default()), false).unwrap();
    let req = json!({"hook": "job", "label": "Spin", "state": null});
    let mut call = m.begin_spawned("test.plugin", "Spin", req.clone()).unwrap();
    assert!(call.is_job() && call.job_label() == Some("Spin"));
    assert!(m.is_busy("test.plugin"));
    let Err(e) = m.begin_spawned("test.plugin", "Spin", req.clone()) else { panic!("busy") };
    let e = e.to_string();
    assert!(e.contains("Spin"), "busy names the job: {e}");
    let outcome = call.run_with(&mut NoHost, &lcc_plugins::Unwatched);
    assert_eq!(m.end(call, Some(outcome)).unwrap(), json!({"continue": 5}), "one call: its reply as it is");
    assert!(!m.is_busy("test.plugin"));
    let mut big = req.clone();
    big["state"] = json!("x".repeat(17 << 20));
    assert!(matches!(m.begin_spawned("test.plugin", "Spin", big), Err(Error::Limit(_))));
    assert!(!m.is_busy("test.plugin"), "a refused slice holds nothing");
    // a plug-in without a handler
    m.install_bytes(&reply_with_manifest(MANIFEST, reply), None, false).unwrap();
    assert!(matches!(m.begin_spawned("test.plugin", "Spin", req), Err(Error::Params(_))));
}

/// Programs that run to their end (`program.run`): `conv` from commands, `bg` (`hooks: true`)
/// from jobs and hooks too.
const RUN_PROGRAMS: &str = concat!(
    r#"{"id":"test.plugin","name":"Test","version":"1.0.0","requires":["programs","programRun","jobs","fsFiles"],"permissions":{"programs":["#,
    r#"{"id":"conv","name":"Converter","macBundleIds":["org.example.conv"],"windowsExe":"conv.exe","linuxExe":"conv"},"#,
    r#"{"id":"bg","name":"Background","macBundleIds":["org.example.bg"],"windowsExe":"bg.exe","linuxExe":"bg","hooks":true}]},"#,
    r#""commands":[{"id":"go","label":"Go"},{"id":"job","label":"Job","job":true}]}"#
);

/// The app's side of `program.run`: every program installed; each run "exits" with code 3 after
/// writing `out.txt` into its folder, or stops waiting once `stop()` says so (asked `looks` times
/// first).
#[derive(Default)]
struct Runner {
    ran: Vec<(String, Vec<String>, std::path::PathBuf)>,
    stopped: bool,
    looks: usize,
}

impl lcc_plugins::HostApi for Runner {
    fn find_program(&mut self, decl: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
        let bundle_id = decl.mac_bundle_ids.first().filter(|_| cfg!(target_os = "macos")).cloned();
        vec![lcc_plugins::Found { bundle_id, path: format!("/opt/{}", decl.id), version: None }]
    }
    fn run_program(&mut self, run: lcc_plugins::StartRequest, stop: &mut dyn FnMut() -> bool) -> Result<lcc_plugins::Ran, String> {
        for _ in 0..self.looks {
            if stop() {
                self.stopped = true;
                return Err("stopped waiting".into());
            }
        }
        std::fs::write(run.dir.path().join("out.txt"), "made").map_err(|e| e.to_string())?;
        self.ran.push((run.program.id.clone(), run.args.clone(), run.dir.path().to_path_buf()));
        Ok(lcc_plugins::Ran { code: Some(3), dir: run.dir })
    }
}

fn run_grant(ids: &[&str]) -> Permissions {
    let requested = lcc_plugins::Manifest::parse(RUN_PROGRAMS.as_bytes()).unwrap().permissions;
    Permissions { programs: requested.programs.into_iter().filter(|p| ids.contains(&p.id.as_str())).collect(), ..Default::default() }
}

/// Runs `requests` as the plug-in's command `command` (the job `job` reporting to `rep`): each reply.
fn run_calls(grant: Permissions, requests: &[Value], command: &str, host: &mut Runner, rep: &dyn lcc_plugins::JobReporter) -> Vec<Value> {
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&fs_module(RUN_PROGRAMS, requests), Some(grant), false).unwrap();
    let lcc_plugins::Begun::Call(mut call) = m.begin_command("test.plugin", command, &json!({}), &[], &Value::Null, host).unwrap() else {
        panic!("no prepare step")
    };
    let outcome = call.run_with(host, rep);
    let _ = m.end(*call, Some(outcome));
    replies(&m)
}

/// `program.run` waits for the program and gives its exit code and folder, which goes when the
/// call ends; in a job only a program with `hooks: true` runs, and a cancel stops the wait.
#[test]
fn program_run_waits_for_the_program_and_its_folder_goes_with_the_call() {
    let _one = CONV_RUNS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let unwatched = lcc_plugins::Unwatched;
    let mut host = Runner::default();
    let run = json!({"method": "program.run", "params": {"program": "conv", "args": ["-o", "{tmpDir}/out.txt"], "files": {"in.txt": "a"}}});
    let r = run_calls(run_grant(&["conv"]), &[run.clone(), run.clone()], "go", &mut host, &unwatched);
    assert_eq!(r[0]["ok"]["code"], 3, "{r:?}");
    assert_eq!(r[1]["ok"]["code"], 3, "the program may run again once it ended: {r:?}");
    let (id, args, dir) = host.ran.first().cloned().unwrap();
    assert_eq!(id, "conv");
    assert_eq!(r[0]["ok"]["tmpDir"], json!(dir));
    assert_eq!(args, vec!["-o".to_string(), format!("{}/out.txt", dir.display())]);
    assert!(host.ran.iter().all(|(_, _, d)| !d.exists()), "the run folders go when the call ends");

    // not granted: nothing runs
    let mut host = Runner::default();
    let r = run_calls(run_grant(&[]), std::slice::from_ref(&run), "go", &mut host, &unwatched);
    assert!(r[0]["error"].as_str().is_some_and(|e| e.contains("`programs conv`")), "{r:?}");
    assert!(host.ran.is_empty());

    // in a job: `conv` (no hooks) is refused before anything is made, `bg` runs
    let bg = json!({"method": "program.run", "params": {"program": "bg"}});
    let mut host = Runner::default();
    let r = run_calls(run_grant(&["conv", "bg"]), &[run.clone(), bg.clone()], "job", &mut host, &unwatched);
    assert!(r[0]["error"].as_str().is_some_and(|e| e.contains("hooks")), "{r:?}");
    assert_eq!(r[1]["ok"]["code"], 3, "{r:?}");
    assert_eq!(host.ran.len(), 1);

    // a cancel while it runs stops the wait
    let mut host = Runner { looks: 10, ..Default::default() };
    let _ = run_calls(run_grant(&["bg"]), &[bg], "job", &mut host, &CancelLater(Default::default()));
    assert!(host.stopped && host.ran.is_empty());
}

/// A non-job call stopped as Quit Anyway stops a background hook ([`lcc_plugins::PendingCall::run_stoppable`]): a
/// `program.run` wait ends, later host calls fail with "shutting down", `job.*` calls stay a job's.
#[test]
fn a_stopped_call_that_isnt_a_job_ends_its_program_wait_and_its_later_calls_fail() {
    let _one = CONV_RUNS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let bg = json!({"method": "program.run", "params": {"program": "bg"}});
    let why = json!({"method": "job.stopReason", "params": {}});
    let run = |stop: &dyn lcc_plugins::JobReporter, host: &mut Runner| {
        let mut m = Manager::in_memory();
        m.install_bytes_by_user(&fs_module(RUN_PROGRAMS, &[bg.clone(), bg.clone(), why.clone()]), Some(run_grant(&["bg"])), false).unwrap();
        let lcc_plugins::Begun::Call(mut call) = m.begin_command("test.plugin", "go", &json!({}), &[], &Value::Null, host).unwrap() else {
            panic!("no prepare step")
        };
        let outcome = call.run_stoppable(host, stop);
        let _ = m.end(*call, Some(outcome));
        replies(&m)
    };
    // never stopped: it runs as a plain call
    let mut host = Runner { looks: 10, ..Default::default() };
    let r = run(&lcc_plugins::Unwatched, &mut host);
    assert_eq!((r[0]["ok"]["code"].as_i64(), r[1]["ok"]["code"].as_i64()), (Some(3), Some(3)), "{r:?}");
    assert!(!host.stopped);
    // stopped by a quit while the first program runs
    let mut host = Runner { looks: 10, ..Default::default() };
    let r = run(&QuitLater(Default::default()), &mut host);
    assert!(host.stopped && host.ran.is_empty(), "the wait ended and nothing came back");
    let e = r[0]["error"].as_str().unwrap_or_default();
    assert!(e.contains("shutting down") && e.contains("goes on"), "the wait says why it ended: {r:?}");
    assert!(r[1]["error"].as_str().is_some_and(|e| e == "shutting down"), "a later call fails: {r:?}");
    assert!(r[2]["error"].as_str().is_some_and(|e| e.contains("job")), "job.stopReason stays a job's: {r:?}");
}

/// The app quits once the call has asked twice (after it began).
struct QuitLater(std::cell::Cell<u32>);

impl lcc_plugins::JobReporter for QuitLater {
    fn progress(&self, _: u64, _: u64, _: lcc_plugins::JobUnit) {}
    fn detail(&self, _: &str) {}
    fn item_done(&self) {}
    fn item_failed(&self, _: &str) {}
    fn cancelled(&self) -> bool {
        self.0.set(self.0.get() + 1);
        self.0.get() > 1
    }
    fn shutting_down(&self) -> bool {
        // doesn't count as an ask
        self.0.get() > 1
    }
}

/// A job cancelled once it has been asked twice (after the call began).
struct CancelLater(std::cell::Cell<u32>);

impl lcc_plugins::JobReporter for CancelLater {
    fn progress(&self, _: u64, _: u64, _: lcc_plugins::JobUnit) {}
    fn detail(&self, _: &str) {}
    fn item_done(&self) {}
    fn item_failed(&self, _: &str) {}
    fn cancelled(&self) -> bool {
        self.0.set(self.0.get() + 1);
        self.0.get() > 1
    }
}

/// Bad `program.run` requests are errors, and nothing runs.
#[test]
fn program_run_refuses_bad_requests_and_runs_nothing() {
    let _one = CONV_RUNS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let requests: Vec<Value> = [
        json!({}),
        json!({"program": 7}),
        json!({"program": "nope"}),
        json!({"program": "conv", "args": "-i"}),
        json!({"program": "conv", "args": [1]}),
        json!({"program": "conv", "args": ["a\u{0}b"]}),
        json!({"program": "conv", "files": {"../x": "a"}}),
        json!({"program": "conv", "files": {"a": 1}}),
        json!({"program": "conv", "files": []}),
        json!({"program": "conv", "bundleId": 7}),
    ]
    .into_iter()
    .map(|p| json!({"method": "program.run", "params": p}))
    .collect();
    let mut host = Runner::default();
    let r = run_calls(run_grant(&["conv"]), &requests, "go", &mut host, &lcc_plugins::Unwatched);
    assert_eq!(r.len(), requests.len());
    for (k, v) in r.iter().enumerate() {
        assert!(v["error"].is_string(), "{}: {v}", requests[k]);
    }
    assert!(host.ran.is_empty());
}

/// Records `convert.toDng` requests; writes a stand-in DNG.
#[derive(Default)]
struct Dngs(Vec<lcc_plugins::DngRequest>);

impl lcc_plugins::HostApi for Dngs {
    fn write_dng(&mut self, req: &lcc_plugins::DngRequest) -> Result<u64, String> {
        std::fs::write(&req.out, b"DNG").map_err(|e| e.to_string())?;
        self.0.push(req.clone());
        Ok(3)
    }
}

/// `convert.toDng` reads where the plug-in may read and writes a new `.dng` where it may write;
/// everything else is an error the host never sees.
#[test]
fn convert_to_dng_requests_are_checked_before_the_host_sees_them() {
    let root = fs_root("todng");
    let outside = fs_root("todng-outside");
    std::fs::write(root.join("a.cr2"), b"raw").unwrap();
    std::fs::write(outside.join("b.cr2"), b"raw").unwrap();
    std::fs::write(root.join("taken.dng"), b"old").unwrap();
    std::fs::create_dir_all(root.join("out")).unwrap();
    let a = path_in(&root, "a.cr2");
    let conv = |path: Value, out: Value| json!({"method": "convert.toDng", "params": {"path": path, "out": out}});
    let requests = [
        conv(json!(a), json!(path_in(&root, "out/a.dng"))),
        // refused
        conv(json!(outside.join("b.cr2").display().to_string()), json!(path_in(&root, "out/b.dng"))),
        conv(json!(a), json!(outside.join("a.dng").display().to_string())),
        conv(json!(a), json!(path_in(&root, "out/a.tif"))),
        conv(json!(a), json!(path_in(&root, "taken.dng"))),
        conv(json!(a), json!(path_in(&root, "missing/a.dng"))),
        conv(json!(path_in(&root, "out")), json!(path_in(&root, "out/c.dng"))),
        conv(json!(path_in(&root, "none.cr2")), json!(path_in(&root, "out/d.dng"))),
        conv(json!(a), json!("a.dng")),
        conv(json!(a), json!(format!("{}/out/../../e.dng", root.display()))),
        conv(json!(7), json!(path_in(&root, "out/f.dng"))),
        conv(json!(a), Value::Null),
        json!({"method": "convert.toDng", "params": null}),
    ];
    let mut host = Dngs::default();
    let r = fs_calls(&root, &requests, &mut host);
    assert_eq!(r.len(), requests.len(), "{r:?}");
    // (as plug-ins are lent paths: plain, never a Windows verbatim one)
    assert_eq!(r[0]["ok"], json!({"path": lcc_plugins::paths::shown(root.join("out").join("a.dng")), "size": 3}));
    for (k, v) in r.iter().enumerate().skip(1) {
        assert!(v["error"].is_string(), "{}: {v}", requests[k]);
    }
    assert_eq!(host.0.len(), 1, "only the good request reached the host");
    assert_eq!(std::fs::read(root.join("taken.dng")).unwrap(), b"old", "never over a file");
    assert!(!outside.join("a.dng").exists());
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

/// Logs `text` (a WAT string literal) with `host.log`, then replies `{"ok":1}`.
fn logging(text: &str) -> Vec<u8> {
    let extra = format!(r#"(data (i32.const 12000) "{{\"ok\":1}}") (data (i32.const 12100) "{text}")"#);
    let len = text.replace(r"\0a", "\n").len();
    let handle = format!("(call $log (i32.const 12100) (i32.const {len})) (i64.or (i64.shl (i64.const 8) (i64.const 32)) (i64.const 12000))");
    module(MANIFEST, 1, &handle, &extra, "")
}

#[test]
fn the_log_says_who_wrote_each_line() {
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&logging("hello"), Some(all()), false).unwrap();
    m.run_command("test.plugin", "go", &json!({}), &[], &mut NoHost).unwrap();
    let log = &m.get("test.plugin").unwrap().log;
    let by = |source| log.iter().filter(|l| l.source == source).map(|l| l.text.as_str()).collect::<Vec<_>>();
    assert_eq!(by(LogSource::Plugin), ["hello"], "the plug-in's own line: {log:?}");
    assert!(by(LogSource::Host).contains(&"installed version 1.0.0"), "the manager's note: {log:?}");
    assert_eq!(log.iter().last().map(LogLine::prefixed).as_deref(), Some("plugin: hello"), "copied text keeps the source");
}

#[test]
fn a_plugin_cant_pass_a_line_off_as_the_hosts() {
    let mut m = Manager::in_memory();
    // `host: enabled`, a line break, then `host: revoked everything`
    m.install_bytes_by_user(&logging(r"host: enabled\0ahost: revoked everything"), Some(all()), false).unwrap();
    m.run_command("test.plugin", "go", &json!({}), &[], &mut NoHost).unwrap();
    let mine: Vec<_> = m.get("test.plugin").unwrap().log.iter().filter(|l| l.source == LogSource::Plugin).collect();
    assert_eq!(mine.len(), 1, "one line, whatever its breaks: {mine:?}");
    assert_eq!(mine[0].text, "host: enabled host: revoked everything");
    assert_eq!(mine[0].prefixed(), "plugin: host: enabled host: revoked everything", "it still reads as the plug-in's");
    assert_eq!(LogLine::plugin("a\u{2028}b\u{85}c\rd").text, "a b c d", "Unicode's separators too");
}

#[test]
fn both_sources_share_one_capped_log() {
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&logging("again"), Some(all()), false).unwrap();
    for _ in 0..300 {
        m.run_command("test.plugin", "go", &json!({}), &[], &mut NoHost).unwrap();
        m.note("test.plugin", "a note");
    }
    let log = &m.get("test.plugin").unwrap().log;
    assert_eq!(log.len(), 500, "the cap holds with both sources in the list");
    assert_eq!(
        (log.iter().filter(|l| l.source == LogSource::Host).count(), log.iter().filter(|l| l.source == LogSource::Plugin).count()),
        (250, 250)
    );
    assert!(!m.note("nobody.here", "x"), "a plug-in that isn't installed takes no note");
}

/// A plug-in `test.plugin` with both background hooks, folder `root` (read only) granted, whose
/// every call sends `requests` in turn (the replies in its log).
fn background_plugin(root: &std::path::Path, requests: &[Value]) -> (Vec<u8>, Permissions) {
    let manifest = json!({"id": "test.plugin", "name": "Test", "version": "1.0.0", "requires": ["watch", "timers"],
        "permissions": {"fs": [{"path": root.display().to_string()}]}, "hooks": {"watch": true, "timer": true},
        "commands": [{"id": "go", "label": "Go"}]})
    .to_string();
    (fs_module(&manifest, requests), fs_grant(root, false))
}

fn background_root(tag: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("lcc-plugins-bg-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("in").join("deeper")).unwrap();
    std::fs::write(root.join("file.txt"), b"x").unwrap();
    root.canonicalize().unwrap()
}

/// `watch.start` / `timer.start` from a command are checked and kept with the plug-in; `watch.list`
/// gives them back, `*.stop` ends them; from a hook nothing starts.
#[test]
fn background_work_starts_from_commands_only() {
    let root = background_root("calls");
    let outside = std::env::temp_dir().canonicalize().unwrap();
    let inn = root.join("in").display().to_string();
    let requests = [
        json!({"method": "watch.start", "params": {"id": "in", "path": inn, "recursive": true, "patterns": ["*.CR3", "IMG_*"]}}),
        json!({"method": "timer.start", "params": {"id": "tick", "everySeconds": 1}}),
        json!({"method": "timer.start", "params": {"id": "slow", "everySeconds": 90.2}}),
        json!({"method": "watch.list"}),
        // refused
        json!({"method": "watch.start", "params": {"id": "out", "path": outside.display().to_string()}}),
        json!({"method": "watch.start", "params": {"id": "file", "path": root.join("file.txt").display().to_string()}}),
        json!({"method": "watch.start", "params": {"id": "missing", "path": root.join("nope").display().to_string()}}),
        json!({"method": "watch.start", "params": {"id": "bad id!", "path": inn}}),
        json!({"method": "watch.start", "params": {"id": "pat", "path": inn, "patterns": ["a/b"]}}),
        json!({"method": "watch.start", "params": {"id": "pat", "path": inn, "patterns": "*.cr3"}}),
        json!({"method": "watch.start", "params": {"id": "rec", "path": inn, "recursive": "yes"}}),
        json!({"method": "timer.start", "params": {"id": "neg", "everySeconds": -5}}),
        json!({"method": "timer.start", "params": {"id": "zero", "everySeconds": 0}}),
        json!({"method": "timer.start", "params": {"id": "huge", "everySeconds": 1e300}}),
        json!({"method": "timer.start", "params": {"id": "text", "everySeconds": "10"}}),
        json!({"method": "timer.stop", "params": {"id": "slow"}}),
        json!({"method": "timer.stop", "params": {"id": "slow"}}),
    ];
    let mut m = Manager::in_memory();
    let (bytes, grant) = background_plugin(&root, &requests);
    m.install_bytes_by_user(&bytes, Some(grant), false).unwrap();
    let _ = m.run_command("test.plugin", "go", &json!({}), &[], &mut NoHost);
    let r = replies(&m);
    assert_eq!(r.len(), requests.len(), "{r:?}");
    assert_eq!(r[0]["ok"], json!({"id": "in", "path": inn, "recursive": true, "patterns": ["*.CR3", "IMG_*"]}));
    assert_eq!(r[1]["ok"], json!({"id": "tick", "everySeconds": lcc_plugins::background::MIN_TIMER_SECONDS}), "raised to the floor");
    assert_eq!(r[2]["ok"], json!({"id": "slow", "everySeconds": 91}), "whole seconds");
    assert_eq!(r[3]["ok"]["watches"][0]["id"], "in");
    assert_eq!(r[3]["ok"]["timers"].as_array().map(Vec::len), Some(2));
    for (k, reply) in r.iter().enumerate().take(15).skip(4) {
        assert!(reply["error"].is_string(), "{}: {reply}", requests[k]);
    }
    assert!(r[4]["error"].as_str().unwrap().contains("may read"), "{}", r[4]);
    assert!(r[5]["error"].as_str().unwrap().contains("not a folder"), "{}", r[5]);
    assert_eq!(r[15]["ok"], json!({"stopped": true}));
    assert_eq!(r[16]["ok"], json!({"stopped": false}));
    let b = m.get("test.plugin").unwrap().background();
    assert_eq!(b.watches.len(), 1);
    assert_eq!(b.timers.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["tick"]);
    let info = m.get("test.plugin").unwrap().info();
    assert_eq!(info["background"].as_array().map(Vec::len), Some(2), "{info}");
    assert!(info["background"].as_array().unwrap().iter().all(|b| b["state"] == "active"), "{info}");

    // a hook (a timer's own call) can list and stop, never start
    let mut call = m.timer_call("test.plugin", "tick").unwrap();
    let outcome = call.run(&mut NoHost);
    let _ = m.end(call, Some(outcome));
    let r = replies(&m).split_off(requests.len());
    assert!(r[0]["error"].as_str().is_some_and(|e| e.contains("starts from a command")), "{}", r[0]);
    assert!(r[1]["error"].as_str().is_some_and(|e| e.contains("starts from a command")), "{}", r[1]);
    assert_eq!(m.get("test.plugin").unwrap().background().watches.len(), 1, "nothing new started");
    let _ = std::fs::remove_dir_all(&root);
}

/// What runs follows the plug-in: disabled or its folder revoked, a watch is kept but doesn't
/// run; stopped by the user, it is gone; `plugins.json` keeps it for the next start.
#[test]
fn background_work_is_kept_and_planned() {
    let root = background_root("plan");
    let dir = std::env::temp_dir().join(format!("lcc-plugins-bg-dir-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let requests = [
        json!({"method": "watch.start", "params": {"id": "in", "path": root.join("in").display().to_string()}}),
        json!({"method": "timer.start", "params": {"id": "tick", "everySeconds": 60}}),
    ];
    let mut m = Manager::open(&dir).unwrap();
    let (bytes, grant) = background_plugin(&root, &requests);
    m.install_bytes_by_user(&bytes, Some(grant.clone()), false).unwrap();
    assert!(m.background_plan().is_empty());
    m.run_command("test.plugin", "go", &json!({}), &[], &mut NoHost).unwrap();
    let plan = m.background_plan();
    assert_eq!(plan.len(), 1);
    assert_eq!((plan[0].watches.len(), plan[0].timers.len(), plan[0].plugin_name.as_str()), (1, 1, "Test"));

    // the next start resumes it
    drop(m);
    let mut m = Manager::open(&dir).unwrap();
    assert_eq!(m.background_plan(), plan, "resumed from plugins.json");

    // disabled: kept, not run
    m.set_enabled("test.plugin", false).unwrap();
    assert!(m.background_plan().is_empty());
    assert_eq!(m.get("test.plugin").unwrap().info()["background"][0]["state"], "disabled");
    m.set_enabled("test.plugin", true).unwrap();
    // the folder no longer granted: the timer runs, the watch waits
    m.set_grant_by_user("test.plugin", Permissions::default()).unwrap();
    let plan = m.background_plan();
    assert_eq!((plan[0].watches.len(), plan[0].timers.len()), (0, 1));
    assert_eq!(m.get("test.plugin").unwrap().info()["background"][0]["state"], "notGranted");
    m.set_grant_by_user("test.plugin", grant).unwrap();

    // the user's Stop: gone for good
    let g = lcc_plugins::background::generation();
    assert!(m.stop_background("test.plugin", false, "in").unwrap());
    assert!(lcc_plugins::background::generation() > g, "the app plans again");
    assert!(!m.stop_background("test.plugin", false, "in").unwrap());
    assert!(m.stop_background("test.plugin", false, "nope").is_ok_and(|s| !s));
    assert!(m.stop_background("nobody", true, "tick").is_err());
    drop(m);
    let m = Manager::open(&dir).unwrap();
    let plan = m.background_plan();
    assert_eq!((plan[0].watches.len(), plan[0].timers.len()), (0, 1));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&root);
}

/// The `watch` hook lends its files for reading (even outside the plug-in's roots), at most
/// `MAX_WATCH_FILES` per call; a watch or timer that isn't the plug-in's gets no call.
#[test]
fn background_hooks_lend_their_files() {
    let root = background_root("hooks");
    let requests = [
        json!({"method": "watch.start", "params": {"id": "in", "path": root.join("in").display().to_string()}}),
        json!({"method": "timer.start", "params": {"id": "tick", "everySeconds": 30}}),
    ];
    let mut m = Manager::in_memory();
    let (bytes, grant) = background_plugin(&root, &requests);
    m.install_bytes_by_user(&bytes, Some(grant), false).unwrap();
    assert!(m.watch_call("test.plugin", "in", &[]).is_err(), "not started yet");
    m.run_command("test.plugin", "go", &json!({}), &[], &mut NoHost).unwrap();
    // `in` lies in the granted root; `elsewhere` lies outside every root
    let elsewhere = std::env::temp_dir().canonicalize().unwrap().join(format!("lent-elsewhere-{}.cr3", std::process::id()));
    std::fs::write(&elsewhere, b"x").unwrap();
    let in_file = |k: usize| root.join("in").join(format!("{k}.cr3"));
    for k in [0, 3] {
        std::fs::write(in_file(k), b"raw").unwrap();
    }
    let files: Vec<(std::path::PathBuf, u64)> =
        (0..lcc_plugins::background::MAX_WATCH_FILES + 5).map(|k| (in_file(k), k as u64)).chain([(elsewhere.clone(), 9)]).collect();
    let call = m.watch_call("test.plugin", "in", &files).unwrap();
    assert!(!call.may_write(&in_file(3).display().to_string()), "lent for reading");
    let _ = m.end(call, None);
    // a file outside the watched folder (or not there) is never lent: nothing left, refused
    assert!(m.watch_call("test.plugin", "in", &[(elsewhere.clone(), 9)]).is_err(), "outside the watched folder");
    assert!(m.watch_call("test.plugin", "in", &[(in_file(7), 9)]).is_err(), "not there");
    let call = m.watch_call("test.plugin", "in", &[(elsewhere.clone(), 9), (in_file(0), 3)]).unwrap();
    assert!(!call.may_read(&elsewhere.display().to_string()), "not lent");
    assert!(call.may_read(&in_file(0).display().to_string()), "lent");
    let _ = m.end(call, None);
    // a watched folder that is away for now (a card taken out) keeps its watch planned
    let away = root.join("in").with_file_name("in-away");
    std::fs::rename(root.join("in"), &away).unwrap();
    assert_eq!(m.background_plan()[0].watches.len(), 1, "away for now: still planned");
    assert!(m.watch_call("test.plugin", "in", &[(in_file(0), 3)]).is_err(), "nothing there to lend");
    std::fs::rename(&away, root.join("in")).unwrap();
    // revoked between the look and the call: refused, nothing lent
    let fs = lcc_plugins::Request::value(lcc_plugins::Group::Fs, root.display().to_string());
    m.revoke("test.plugin", &fs).unwrap();
    assert!(m.watch_call("test.plugin", "in", &[(in_file(0), 3)]).is_err(), "no longer granted");
    let _ = std::fs::remove_file(&elsewhere);
    let call = m.timer_call("test.plugin", "tick").unwrap();
    let _ = m.end(call, None);
    assert!(m.timer_call("test.plugin", "nope").is_err());
    assert!(m.watch_call("test.plugin", "tick", &[]).is_err(), "a timer isn't a watch");
    let _ = std::fs::remove_dir_all(&root);
}

/// A watched file swapped for a link (to a file outside every granted folder) between the look
/// and the hook is not lent, nor is one whose name isn't UTF-8 (and nothing panics on it).
#[cfg(unix)]
#[test]
fn background_hooks_never_lend_links_or_odd_names() {
    use std::os::unix::ffi::OsStrExt;
    let root = background_root("links");
    let requests = [json!({"method": "watch.start", "params": {"id": "in", "path": root.join("in").display().to_string()}})];
    let mut m = Manager::in_memory();
    let (bytes, grant) = background_plugin(&root, &requests);
    m.install_bytes_by_user(&bytes, Some(grant), false).unwrap();
    m.run_command("test.plugin", "go", &json!({}), &[], &mut NoHost).unwrap();
    let secret = std::env::temp_dir().canonicalize().unwrap().join(format!("lcc-bg-secret-{}", std::process::id()));
    std::fs::write(&secret, b"secret").unwrap();
    let swapped = root.join("in").join("a.cr3");
    std::os::unix::fs::symlink(&secret, &swapped).unwrap();
    let odd = root.join("in").join(std::ffi::OsStr::from_bytes(b"b\xff.cr3"));
    // (a file system that takes only UTF-8 names refuses it)
    let _ = std::fs::write(&odd, b"raw");
    let real = root.join("in").join("c.cr3");
    std::fs::write(&real, b"raw").unwrap();
    assert!(m.watch_call("test.plugin", "in", &[(swapped.clone(), 6), (odd.clone(), 3)]).is_err(), "nothing to lend");
    let call = m.watch_call("test.plugin", "in", &[(swapped.clone(), 6), (odd.clone(), 3), (real.clone(), 3)]).unwrap();
    assert!(!call.may_read(&swapped.display().to_string()), "a link is not lent");
    assert!(!call.may_read(&secret.display().to_string()));
    assert!(call.may_read(&real.display().to_string()));
    let _ = m.end(call, None);
    let _ = std::fs::remove_file(&secret);
    let _ = std::fs::remove_dir_all(&root);
}

/// The `watch` and `timer` requests as the plug-in gets them, its background work read from
/// `plugins.json` (hand-edited entries that don't hold up dropped).
#[test]
fn background_requests_carry_their_names() {
    let root = background_root("requests");
    let inn = root.join("in").display().to_string();
    let manifest = json!({"id": "test.plugin", "name": "Test", "version": "1.0.0", "requires": ["watch", "timers"],
        "permissions": {"fs": [{"path": root.display().to_string()}]}, "hooks": {"watch": true, "timer": true}})
    .to_string();
    let handle = "(memory.copy (i32.sub (local.get $ptr) (i32.const 6)) (i32.const 4096) (i32.const 6))
        (i32.store8 (i32.add (local.get $ptr) (local.get $len)) (i32.const 125))
        (i64.or (i64.shl (i64.extend_i32_u (i32.add (local.get $len) (i32.const 7))) (i64.const 32))
          (i64.extend_i32_u (i32.sub (local.get $ptr) (i32.const 6))))";
    let echo = module(&manifest, 1, handle, r#"(data (i32.const 4096) "{\"ok\":")"#, "");
    let dir = std::env::temp_dir().join(format!("lcc-plugins-bg-req-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("test.plugin.wasm"), &echo).unwrap();
    let background = json!({
        "watches": [{"id": "in", "path": inn}, {"id": "in", "path": "/again"}, {"id": "x", "path": "relative"}, {"id": "bad id", "path": inn}],
        "timers": [{"id": "tick", "everySeconds": 30}, {"id": "fast", "everySeconds": 0}, {"id": "neg", "everySeconds": -1}],
    });
    let state = json!({"plugins": {"test.plugin": {"enabled": true, "grant": fs_grant(&root, false), "background": background}}});
    std::fs::write(dir.join("plugins.json"), state.to_string()).unwrap();
    let mut m = Manager::open(&dir).unwrap();
    let b = m.get("test.plugin").unwrap().background();
    assert_eq!((b.watches.len(), b.timers.len()), (1, 1), "{b:?} {:?} {:?}", m.failed, m.get("test.plugin").map(|p| p.enabled));
    let file = root.join("in").join("a.cr3");
    std::fs::write(&file, b"raw").unwrap();
    let file = file.canonicalize().unwrap().display().to_string();
    let mut call = m.watch_call("test.plugin", "in", &[(root.join("in").join("a.cr3"), 7)]).unwrap();
    let outcome = call.run(&mut NoHost);
    let got = m.end(call, Some(outcome)).unwrap();
    assert_eq!(got, json!({"hook": "watch", "watch": "in", "path": inn, "files": [{"path": file, "size": 7}]}));
    let mut call = m.timer_call("test.plugin", "tick").unwrap();
    let outcome = call.run(&mut NoHost);
    assert_eq!(m.end(call, Some(outcome)).unwrap(), json!({"hook": "timer", "timer": "tick", "everySeconds": 30}));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&root);
}
