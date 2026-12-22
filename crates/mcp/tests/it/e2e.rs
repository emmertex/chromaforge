//! M0.9 acceptance: drive the app over MCP (stdio framing), set exposure and render an image.
//! Runs against the headless backend directly and through the TCP control-channel transport
//! (`Remote`) to a stand-in control server.

use std::io::{BufRead, BufReader, Cursor, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use lcc_mcp::{Backend, Headless, ProgressHook, Remote, Server, base64_decode};
use serde_json::{Value, json};

/// Feed a whole session through `Server::serve` and return the replies by id.
fn session(server: &mut Server, msgs: &[Value]) -> Vec<Value> {
    let input: String = msgs.iter().map(|m| format!("{m}\n")).collect();
    let mut out = Vec::new();
    server.serve(Cursor::new(input), &mut out).unwrap();
    String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn call(id: u64, name: &str, args: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}})
}

/// Mean sRGB value of the PNG in an MCP image result.
fn mean_of(result: &Value) -> (f64, u32, u32) {
    let img = result["content"].as_array().unwrap().iter().find(|c| c["type"] == "image").unwrap_or_else(|| panic!("no image in {result}"));
    assert_eq!(img["mimeType"], "image/png");
    let png = base64_decode(img["data"].as_str().unwrap()).unwrap();
    assert_eq!(&png[1..4], b"PNG");
    let d = lcc_codecs::decode(&png, Default::default()).unwrap();
    let rgba = d.to_srgb8();
    let sum: u64 = rgba.data.iter().map(|p| p[0] as u64 + p[1] as u64 + p[2] as u64).sum();
    (sum as f64 / (3 * rgba.data.len()) as f64, d.width, d.height)
}

fn exposure_roundtrip(server: &mut Server) {
    let replies = session(
        server,
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "e2e", "version": "0"}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            call(3, "query_photos", json!({"limit": 1})),
        ],
    );
    assert_eq!(replies.len(), 3, "notifications get no reply");
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], lcc_brand::MCP_SERVER);
    let tools: Vec<&str> = replies[1]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(tools.contains(&"set_develop") && tools.contains(&"render_photo") && tools.contains(&"cmd_develop_set"));
    let id = replies[2]["result"]["structuredContent"]["photos"][0]["id"].as_u64().expect("a photo");

    let replies = session(
        server,
        &[
            call(10, "render_photo", json!({"id": id, "size": 256})),
            call(11, "set_develop", json!({"id": id, "values": {"light.exposure": 1.5}})),
            call(12, "get_develop", json!({"id": id})),
            call(13, "render_photo", json!({"id": id, "size": 256})),
            // The generated per-command tool works too: exposure -1.5 via `cmd_develop_set`.
            call(14, "cmd_develop_set", json!({"control": "light.exposure", "value": -1.5})),
            call(15, "render_photo", json!({"size": 256})),
        ],
    );
    for r in &replies {
        assert!(r["error"].is_null() && r["result"]["isError"] == false, "{r}");
    }
    assert_eq!(replies[1]["result"]["structuredContent"]["controls"][0]["value"], 1.5);
    assert_eq!(replies[2]["result"]["structuredContent"]["light"]["exposure"], 1.5);
    let (before, w, h) = mean_of(&replies[0]["result"]);
    let (brighter, w2, h2) = mean_of(&replies[3]["result"]);
    let (darker, _, _) = mean_of(&replies[5]["result"]);
    assert_eq!((w, h), (w2, h2));
    assert!(w.max(h) <= 256 && w.max(h) >= 200, "{w}x{h}");
    println!("mean sRGB: exposure 0 → {before:.1}, +1.5 → {brighter:.1}, -1.5 → {darker:.1} ({w}×{h})");
    assert!(brighter > before + 15.0, "exposure +1.5 should brighten: {before} → {brighter}");
    assert!(darker < before - 15.0, "exposure -1.5 should darken: {before} → {darker}");
}

#[test]
fn file_writers_advertise_destructive_effects() {
    for with_commands in [false, true] {
        let mut server = Server::new(Box::new(Headless::demo())).with_command_tools(with_commands);
        let replies = session(&mut server, &[json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})]);
        let tools = replies[0]["result"]["tools"].as_array().unwrap();
        for name in ["export", "render_photo"] {
            let tool = tools.iter().find(|t| t["name"] == name).unwrap();
            assert_eq!(tool["annotations"]["readOnlyHint"], false, "{name}");
            assert_eq!(tool["annotations"]["destructiveHint"], true, "{name} can replace a file");
        }
        let preview = tools.iter().find(|t| t["name"] == "render_preview").unwrap();
        assert_eq!(preview["annotations"]["readOnlyHint"], true);
        assert_eq!(preview["annotations"]["destructiveHint"], false);
    }
    let addr = fake_app();
    let mut server = Server::new(Box::new(Remote::connect(&addr).unwrap()));
    let replies = session(&mut server, &[json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})]);
    let tools = replies[0]["result"]["tools"].as_array().unwrap();
    let screenshot = tools.iter().find(|t| t["name"] == "screenshot").unwrap();
    assert_eq!(screenshot["annotations"]["readOnlyHint"], false);
    assert_eq!(screenshot["annotations"]["destructiveHint"], true);
    let image_only = tools.iter().find(|t| t["name"] == "ui_screenshot").unwrap();
    assert_eq!(image_only["annotations"]["readOnlyHint"], true);
    assert_eq!(image_only["annotations"]["destructiveHint"], false);
}

/// A plug-in's settings are reachable over MCP: `plugin.settings` and `plugin.setSettings` are
/// tools, and they reach the Plug-in Manager (here: no such plug-in).
#[test]
fn plugin_settings_are_mcp_tools() {
    // never the real user's plug-in folder
    lcc_engine::cmd::plugins::use_in_memory_manager();
    let mut server = Server::new(Box::new(Headless::demo()));
    let replies = session(
        &mut server,
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
            call(2, "cmd_plugin_setSettings", json!({"id": "test.none", "values": {"n": 1}})),
            call(3, "cmd_plugin_settings", json!({"id": "test.none"})),
        ],
    );
    let tools = replies[0]["result"]["tools"].as_array().unwrap();
    for name in ["cmd_plugin_settings", "cmd_plugin_setSettings", "cmd_plugin_prepare"] {
        assert!(tools.iter().any(|t| t["name"] == name), "{name}");
    }
    for r in &replies[1..] {
        assert_eq!(r["result"]["isError"], true, "{r}");
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("no plug-in \"test.none\""), "{r}");
    }
}

#[test]
fn headless_set_exposure_and_render() {
    exposure_roundtrip(&mut Server::new(Box::new(Headless::demo())));
}

#[test]
fn import_render_export_real_file() {
    let dir = std::env::temp_dir().join(format!("lcc-mcp-e2e-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let img = lcc_raster::Rgba8::from_fn(96, 64, |x, y| [(x * 2) as u8, (y * 3) as u8, 128, 255]);
    lcc_mcp::write_image(&dir.join("sub/gradient.png"), &img, 90).unwrap();
    let out = dir.join("out.jpg");
    let mut server = Server::new(Box::new(Headless::default()));
    let replies = session(
        &mut server,
        &[
            call(1, "import", json!({"paths": [dir.to_string_lossy()]})),
            call(2, "set_develop", json!({"values": {"light.exposure": 0.5}})),
            call(3, "render_photo", json!({"format": "jpeg", "size": 64})),
            call(4, "export", json!({"path": out.to_string_lossy(), "longEdge": 48})),
        ],
    );
    for r in &replies {
        assert!(r["result"]["isError"] == false, "{r}");
    }
    assert_eq!(replies[0]["result"]["structuredContent"]["imported"].as_array().unwrap().len(), 1);
    assert_eq!(replies[2]["result"]["content"][0]["mimeType"], "image/jpeg");
    let jpg = std::fs::read(&out).unwrap();
    assert_eq!(&jpg[..2], &[0xff, 0xd8]);
    let d = lcc_codecs::decode(&jpg, Default::default()).unwrap();
    assert_eq!((d.width, d.height), (48, 32));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stand-in for the desktop app's control server: JSON lines over TCP, answered by a headless
/// backend (the real app answers the same methods from its UI thread).
fn fake_app() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        let mut backend = Headless::demo();
        for stream in listener.incoming().flatten() {
            let mut out = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let msg: Value = serde_json::from_str(&line).unwrap();
                let reply = match backend.call(msg["method"].as_str().unwrap(), msg["params"].clone()) {
                    Ok(v) => json!({"id": msg["id"], "ok": true, "result": v}),
                    Err(e) => json!({"id": msg["id"], "ok": false, "error": e}),
                };
                if writeln!(out, "{reply}").is_err() {
                    break;
                }
            }
        }
    });
    addr
}

#[test]
fn remote_set_exposure_and_render() {
    let addr = fake_app();
    let remote = Remote::connect(&addr).unwrap();
    assert!(remote.has_ui());
    let mut server = Server::new(Box::new(remote));
    exposure_roundtrip(&mut server);
}

#[test]
fn remote_unreachable_is_a_tool_error() {
    // Bind and drop to get a port with (almost certainly) nothing listening.
    let addr = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
    let mut server = Server::new(Box::new(Remote::lazy(&addr)));
    let r = session(&mut server, &[call(1, "query_photos", json!({}))]);
    assert_eq!(r[0]["result"]["isError"], true);
    assert!(r[0]["result"]["content"][0]["text"].as_str().unwrap().contains("not reachable"));
}

/// [`Headless`] whose batch export, while `hold` is set, waits once its first photo is written:
/// it keeps asking the server's progress hook at that photo boundary (which answers pings and
/// reads cancels meanwhile) until the request is cancelled or the test clears `hold`. A ping or
/// cancel sent after the first progress then lands mid-batch, however fast the machine exports.
struct HoldAfterFirst {
    inner: Headless,
    hold: Arc<AtomicBool>,
}

impl Backend for HoldAfterFirst {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.inner.call(method, params)
    }

    fn has_ui(&self) -> bool {
        self.inner.has_ui()
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }

    fn set_progress(&mut self, hook: Option<ProgressHook>) {
        let hold = self.hold.clone();
        self.inner.set_progress(hook.map(|mut hook| -> ProgressHook {
            Box::new(move |done, total, name| {
                // bounded, so a cancel that is never read fails the test instead of hanging it
                let until = Instant::now() + Duration::from_secs(20);
                while done == 1 && done < total && hold.load(Ordering::SeqCst) && Instant::now() < until {
                    if !hook(done, total, name) {
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                hook(done, total, name)
            })
        }));
    }
}

/// Real stdio framing and real atomic exports: progress, ping during a batch, cancellation
/// between complete photos, unrelated output preservation, and a usable session afterwards.
/// Both exports wait after their first photo ([`HoldAfterFirst`]) until the ping is answered or
/// the cancel is read, so neither can finish first on a fast machine.
#[test]
fn export_progress_and_cancel() {
    let dir = std::env::temp_dir().join(format!("lc-mcp-progress-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (input, mut send) = std::io::pipe().unwrap();
    let (output, write) = std::io::pipe().unwrap();
    let hold = Arc::new(AtomicBool::new(true));
    let backend = HoldAfterFirst { inner: Headless::demo(), hold: hold.clone() };
    let server = std::thread::spawn(move || Server::new(Box::new(backend)).serve(BufReader::new(input), write).unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            let value: Value = serde_json::from_str(&line.unwrap()).unwrap();
            if tx.send(value).is_err() {
                break;
            }
        }
    });
    let next = || rx.recv_timeout(Duration::from_secs(30)).expect("MCP reply/progress");
    writeln!(send, "{}", call(1, "query_photos", json!({"limit":8}))).unwrap();
    let query = next();
    let ids: Vec<_> = query["result"]["structuredContent"]["photos"].as_array().unwrap().iter().map(|p| p["id"].clone()).collect();
    assert_eq!(ids.len(), 8);
    let mut request = call(2, "export", json!({"ids":ids,"dir":dir.join("complete"),"longEdge":1200,"format":"png"}));
    request["params"]["_meta"] = json!({"progressToken":"photos","io.modelcontextprotocol/protocolVersion":"2026-07-28"});
    writeln!(send, "{request}").unwrap();
    let (mut last, mut notes, mut asked, mut answered) = (-1.0, 0, false, false);
    loop {
        let value = next();
        if value["method"] == "notifications/progress" {
            assert_eq!(value["params"]["progressToken"], "photos");
            let progress = value["params"]["progress"].as_f64().unwrap();
            assert!(progress > last && progress <= 8.0, "{value}");
            assert_eq!(value["params"]["total"], 8);
            last = progress;
            notes += 1;
            if !asked {
                writeln!(send, "{}", json!({"jsonrpc":"2.0","id":3,"method":"ping"})).unwrap();
                asked = true;
            }
        } else if value["id"] == 3 {
            answered = true;
            // the ping was answered mid-batch: let the export run to the end
            hold.store(false, Ordering::SeqCst);
        } else {
            assert_eq!(value["id"], 2, "{value}");
            assert_eq!(value["result"]["isError"], false, "{value}");
            assert_eq!(value["result"]["resultType"], "complete");
            break;
        }
    }
    assert!(notes >= 2 && answered, "{notes} progress messages; ping answered {answered}");
    assert_eq!(last, 8.0);
    let out = dir.join("cancelled");
    std::fs::create_dir_all(&out).unwrap();
    let decoy = out.join("photo999.png");
    std::fs::write(&decoy, b"unrelated existing output").unwrap();
    // this export waits after its first photo until the cancel below is read
    hold.store(true, Ordering::SeqCst);
    let mut request = call(4, "command_run", json!({"id":"app.export","params":{"ids":ids,"dir":out,"longEdge":1200,"format":"png"}}));
    request["params"]["_meta"] = json!({"progressToken":44});
    writeln!(send, "{request}").unwrap();
    loop {
        let value = next();
        assert_ne!(value["id"], 4, "must be cancellable before completion: {value}");
        assert_eq!(value["params"]["progressToken"], 44, "{value}");
        if value["params"]["progress"].as_f64().unwrap() > 0.0 {
            break;
        }
    }
    writeln!(send, "{}", json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":4}})).unwrap();
    writeln!(send, "{}", call(5, "doc_inspect", json!({}))).unwrap();
    loop {
        let value = next();
        if value["method"] == "notifications/progress" {
            continue;
        }
        // a fast machine can finish the eight small exports before the cancellation is read: MCP
        // allows the reply then ("the request may have completed"), so it only must not be an error
        if value["id"] == 4 {
            assert_eq!(value["result"]["isError"], false, "{value}");
            continue;
        }
        assert_eq!(value["id"], 5, "cancelled request must not reply: {value}");
        assert_eq!(value["result"]["isError"], false);
        break;
    }
    assert_eq!(std::fs::read(&decoy).unwrap(), b"unrelated existing output");
    let photos: Vec<_> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().path()).filter(|p| *p != decoy).collect();
    // (all of them when the batch finished before the cancellation was read, see above)
    assert!(!photos.is_empty() && photos.len() <= ids.len(), "only completed photos remain: {photos:?}");
    for path in &photos {
        lcc_codecs::decode(&std::fs::read(path).unwrap(), Default::default()).expect("complete image, no partial/temp file");
    }
    assert_eq!(std::fs::read_dir(dir.join("complete")).unwrap().count(), 8, "earlier export retained");
    drop(send);
    server.join().unwrap();
    reader.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn export_without_token_finishes_after_eof() {
    let dir = std::env::temp_dir().join(format!("lc-mcp-eof-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut headless = Headless::demo();
    let ids: Vec<_> = headless.session.visible_cloned().iter().take(2).map(|id| id.0).collect();
    let request = call(1, "cmd_app_export", json!({"ids":ids,"dir":dir,"longEdge":64,"format":"png"}));
    // Headless sessions remain movable to a worker after installing progress support.
    let replies = std::thread::spawn(move || {
        let mut s = Server::new(Box::new(headless));
        session(&mut s, &[request, call(2, "doc_inspect", json!({}))])
    })
    .join()
    .unwrap();
    assert_eq!(replies.len(), 2, "no token means no notifications");
    assert_eq!(replies[0]["result"]["isError"], false, "{replies:?}");
    assert_eq!(replies[1]["id"], 2, "queued request survives EOF");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A clip exported to one `path` takes the movie format of the extension (`.mp4` H.264, `.mov` ProRes, the one engine
/// reading the command line's `render` uses too), unless `videoFormat` says otherwise.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_clip_exported_to_a_movie_path_takes_the_extensions_movie_format() {
    let dir = std::env::temp_dir().join(format!("lcc-mcp-e2e-video-ext-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("clip.mp4");
    lcc_video::test_util::write_clip(&clip, 64, 48, 12, |_| 120, &[]);
    let mut server = Server::new(Box::new(Headless::default()));
    let imported = session(&mut server, &[call(1, "import", json!({"paths": [clip.to_string_lossy()]}))]);
    let id = imported[0]["result"]["structuredContent"]["imported"][0].as_u64().unwrap();
    for (name, extra, codec) in [
        ("a.mp4", json!({}), "h264"),
        ("b.MOV", json!({}), "prores"),
        ("c.mov", json!({"videoFormat": "h264"}), "h264"),
        ("d.mp4", json!({"videoFormat": "prores"}), "prores"),
    ] {
        let mut args = json!({"id": id, "path": dir.join(name).to_string_lossy(), "videoMaxSide": 32});
        args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let r = &session(&mut server, &[call(2, "export", args)])[0];
        assert_eq!(r["result"]["isError"], false, "{name}: {r}");
        let written = dir.join(name);
        assert_eq!(lcc_video::probe(&written).unwrap().codec, codec, "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A window-less backend the `export` tool talks to as it would a running app: it records what `app.export` is sent.
#[cfg(not(target_arch = "wasm32"))]
struct AppStandIn(Arc<std::sync::Mutex<Vec<Value>>>);

#[cfg(not(target_arch = "wasm32"))]
impl Backend for AppStandIn {
    fn call(&mut self, _: &str, params: Value) -> Result<Value, String> {
        match params["command"].as_str() {
            Some("export.presets") => Ok(json!([])),
            Some("app.export") => {
                self.0.lock().unwrap().push(params["params"].clone());
                Ok(json!({"files": []}))
            }
            _ => Ok(json!({})),
        }
    }
    fn has_ui(&self) -> bool {
        true
    }
    fn describe(&self) -> String {
        "an app".into()
    }
}

/// The default export size (a long edge of 3000 px) is one engine decision (`ExportOptions::default_size`) that the
/// `export` tool (for a running app, which has no default of its own) and the headless backend (which applies it itself)
/// both take, so they agree: a picture gets it, a copy of the original or a DNG does not, a size named does not, and a
/// video clip exported as a `.mp4` / `.mov` never does (it used to, and the movie then said it was written without an
/// image size nobody asked for). A direct desktop `app.export` with no size writes full size (it has no default: the
/// tool is what says it for a running app), pinned in `ui-egui`'s `export_active` by its own tests.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_default_export_size_is_one_decision_for_the_tool_and_the_headless_backend_and_never_reaches_a_clip() {
    let dir = std::env::temp_dir().join(format!("lcc-mcp-e2e-default-size-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // a clip wider than the default size (a 4K movie, in effect), and a picture
    let clip = dir.join("clip.mp4");
    lcc_video::test_util::write_clip(&clip, 3200, 1600, 3, |_| 120, &[]);
    let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[20, 3, 9, 255]; 64] };
    let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
    let still = dir.join("still.png");
    std::fs::write(&still, png).unwrap();
    let import = |h: &mut Headless| -> (u64, u64) {
        let mut ids = |path: &std::path::Path| {
            let r = h.call("engine.execute", json!({"command": "library.import", "params": {"paths": [path.to_string_lossy()]}})).unwrap();
            r["imported"][0].as_u64().unwrap_or_else(|| panic!("{path:?}: {r}"))
        };
        (ids(&still), ids(&clip))
    };
    let out = |name: &str| dir.join(name).to_string_lossy().to_string();

    // what each side decides, per call: (target: photo or clip, the call's own params, a default is applied)
    let cases = [
        ("photo", json!({"path": out("p.png")}), true),
        ("photo", json!({"dir": out("d1")}), true),
        ("photo", json!({"path": out("p.png"), "longEdge": null}), true),
        ("photo", json!({"path": out("p.png"), "longEdge": 0}), false),
        ("photo", json!({"path": out("p.png"), "width": 100}), false),
        ("photo", json!({"dir": out("d2"), "format": "original"}), false),
        ("clip", json!({"path": out("c.mp4")}), false),
        ("clip", json!({"path": out("c.MOV")}), false),
        ("clip", json!({"path": out("c2.mp4"), "videoFormat": "prores"}), false),
    ];
    let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut tool = Server::new(Box::new(AppStandIn(sent.clone())));
    let mut headless = Headless::default();
    let (photo, movie) = import(&mut headless);
    for (target, params, applies) in cases {
        // the tool, for a running app: the size it forwards
        let mut args = params.clone();
        args["id"] = json!(if target == "photo" { photo } else { movie });
        let r = &session(&mut tool, &[call(1, "export", args)])[0];
        assert_eq!(r["result"]["isError"], false, "{target} {params}: {r}");
        let forwarded = sent.lock().unwrap().pop().expect("the tool exported");
        assert_eq!(forwarded["longEdge"] == 3000, applies, "the tool, {target} {params}: {forwarded}");
        // the headless backend: the size it remembers is the size it wrote (the default, or the one named)
        let mut direct = params.clone();
        direct["id"] = json!(if target == "photo" { photo } else { movie });
        direct["videoMaxSide"] = json!(64);
        let r = headless.call("app.export", direct).unwrap_or_else(|e| panic!("{target} {params}: {e}"));
        let remembered = headless.session.last_export.clone().unwrap();
        assert_eq!(remembered["longEdge"] == 3000, applies, "headless, {target} {params}: {remembered}");
        assert!(!r.to_string().contains("image size"), "{target} {params}: a clip says nothing of a size nobody asked for: {r}");
    }

    // a clip exported into a folder as a rendered format is a movie too: the default is not said to be left out, through the
    // tool for a window-less backend (which leaves the decision to the backend) as through the backend itself
    let mut server = Server::new(Box::new(Headless::default()));
    let imported = session(&mut server, &[call(1, "import", json!({"paths": [clip.to_string_lossy()]}))]);
    let movie = imported[0]["result"]["structuredContent"]["imported"][0].as_u64().unwrap();
    let r = &session(&mut server, &[call(2, "export", json!({"id": movie, "dir": out("d3"), "format": "png", "videoMaxSide": 64}))])[0];
    assert_eq!(r["result"]["isError"], false, "{r}");
    assert!(!r.to_string().contains("image size"), "{r}");
    let mut sized = Headless::default();
    let (_, movie) = import(&mut sized);
    let r = sized.call("app.export", json!({"id": movie, "dir": out("d4"), "format": "png", "videoMaxSide": 64, "longEdge": 3000})).unwrap();
    assert!(r.to_string().contains("image size"), "a size the caller asked for is still said to be left out of a movie: {r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// M14: a synthetic clip through the headless MCP server: import, video state, trim, seek,
/// capture a frame, export as a movie, undo, and photo-only tools refused for the clip.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn video_clip_over_mcp() {
    let dir = std::env::temp_dir().join(format!("lcc-mcp-e2e-video-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("clip.mp4");
    lcc_video::test_util::write_clip(&clip, 64, 48, 60, |k| if k < 30 { 40 } else { 200 }, &[]);
    let out = dir.join("out.mp4");
    let mut server = Server::new(Box::new(Headless::default()));
    let replies = session(
        &mut server,
        &[
            call(1, "import", json!({"paths": [clip.to_string_lossy()]})),
            call(2, "cmd_video_get", json!({})),
            call(3, "cmd_video_setTrim", json!({"in": 1, "out": 1.5})),
            call(4, "cmd_video_seek", json!({"time": 1.2})),
            call(5, "cmd_video_captureFrame", json!({})),
        ],
    );
    for r in &replies {
        assert!(r["result"]["isError"] == false, "{r}");
    }
    let clip_id = replies[0]["result"]["structuredContent"]["imported"][0].as_u64().unwrap();
    let g = &replies[1]["result"]["structuredContent"];
    assert!((g["duration"].as_f64().unwrap() - 2.0).abs() < 0.05, "{g}");
    assert!((replies[3]["result"]["structuredContent"]["current"].as_f64().unwrap() - 1.2).abs() < 0.05);
    let cap = &replies[4]["result"]["structuredContent"];
    assert_eq!(cap["clip"], clip_id);
    let still = std::path::PathBuf::from(cap["path"].as_str().unwrap());
    assert!(still.exists(), "{cap}");

    let replies = session(
        &mut server,
        &[
            call(10, "cmd_library_select", json!({"ids": [clip_id], "active": clip_id})),
            call(11, "set_develop", json!({"values": {"light.exposure": 1}})),
            call(12, "export", json!({"path": out.to_string_lossy(), "videoFormat": "h264"})),
            // photo-only tools refused while the clip is active, and by ids
            call(13, "cmd_mask_add", json!({"kind": "linear"})),
            call(14, "cmd_denoise_queue", json!({"ids": [clip_id]})),
            // undo: exposure, the captured frame, then the trim
            call(15, "cmd_edit_undo", json!({})),
            call(16, "cmd_edit_undo", json!({})),
            call(17, "cmd_edit_undo", json!({})),
            call(18, "cmd_library_select", json!({"ids": [clip_id], "active": clip_id})),
            call(19, "cmd_video_get", json!({})),
        ],
    );
    for (k, r) in replies.iter().enumerate() {
        let err = r["result"]["isError"] == true;
        assert_eq!(err, k == 3 || k == 4, "{r}");
        if err {
            assert!(r.to_string().contains("Not available for video"), "{r}");
        }
    }
    let info = lcc_video::probe(&out).unwrap();
    assert!((info.duration - 0.5).abs() < 0.1, "trimmed export: {info:?}");
    let frame = lcc_video::FrameReader::open(&out).unwrap().frame_at(0.1, None).unwrap();
    assert!(lcc_video::test_util::mean(&frame.image) > 0.5, "graded bright half");
    let g = &replies[9]["result"]["structuredContent"];
    assert!(g["trimIn"].as_f64().unwrap_or(-1.0).abs() < 1e-9, "trim undone: {g}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Reusable presets end to end over MCP: a Lightroom Classic metadata preset and export preset
/// (written here, in code) imported through `preset.import`, the metadata preset applied to both
/// photos, then `app.export {preset}`: the files are named, sized and placed as the export preset
/// says and carry the creator, copyright, usage terms and contact details.
#[test]
fn imported_metadata_and_export_presets_reach_the_exported_files() {
    let dir = std::env::temp_dir().join(format!("lcc-mcp-presets-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    for (i, name) in ["a.png", "b.png"].iter().enumerate() {
        let img = lcc_raster::Rgba8::from_fn(96, 64, |x, y| [(x * 2) as u8, (y * 3) as u8, (40 * i) as u8, 255]);
        lcc_mcp::write_image(&dir.join("src").join(name), &img, 90).unwrap();
    }
    let out = dir.join("out");
    let meta = r#"s = { title = "Rights", type = "Metadata", value = {
        ["com.adobe.creator"] = "Ann Lee", ["com.adobe.copyright"] = "(c) 2026 Ann Lee",
        ["com.adobe.rightsUsageTerms"] = "Editorial use only", ["com.adobe.creatorWorkEmail"] = "ann@example.org",
        ["com.adobe.creatorWorkPhone"] = "+61 3 0000 0000" }, version = 0 }"#;
    let export = format!(
        r#"s = {{ title = "Client", type = "export", value = {{ LR_format = "JPEG", LR_jpeg_quality = 0.7,
        LR_size_doConstrain = true, LR_size_resizeType = "longEdge", LR_size_maxWidth = 48, LR_size_maxHeight = 48, LR_size_units = "pixels",
        LR_embeddedMetadataOption = "copyrightAndContactOnly", LR_renamingTokensOn = true, LR_tokens = "{{{{custom_token}}}}-{{{{naming_sequenceNumber_2Digits}}}}",
        LR_tokenCustomString = "Client", export_destinationType = "specificFolder", export_destinationPathPrefix = "{}" }}, version = 0 }}"#,
        out.to_string_lossy().replace('\\', "\\\\")
    );
    let (mf, ef) = (dir.join("Rights.lrtemplate"), dir.join("Client.lrtemplate"));
    std::fs::write(&mf, meta).unwrap();
    std::fs::write(&ef, export).unwrap();
    let mut server = Server::new(Box::new(Headless::default()));
    let replies = session(
        &mut server,
        &[
            call(1, "import", json!({"paths": [dir.join("src").to_string_lossy()]})),
            call(2, "command_run", json!({"id": "preset.import", "params": {"paths": [mf.to_string_lossy(), ef.to_string_lossy()]}})),
            call(3, "command_run", json!({"id": "library.selectAll", "params": {}})),
            call(4, "command_run", json!({"id": "metadata.applyPreset", "params": {"name": "Rights"}})),
            call(5, "command_run", json!({"id": "app.export", "params": {"preset": "Client"}})),
        ],
    );
    for r in &replies {
        assert!(r["result"]["isError"] == false, "{r}");
    }
    let mut names: Vec<String> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    names.sort();
    assert_eq!(names, ["Client-01.jpg", "Client-02.jpg"], "{replies:?}");
    for n in &names {
        let bytes = std::fs::read(out.join(n)).unwrap();
        let d = lcc_codecs::decode(&bytes, Default::default()).unwrap();
        assert_eq!(d.width.max(d.height), 48, "{n}");
        let m = lcc_meta::extract(&bytes);
        assert_eq!(m.artist.as_deref(), Some("Ann Lee"), "{n}: {m:?}");
        assert_eq!(m.copyright.as_deref(), Some("(c) 2026 Ann Lee"));
        assert_eq!(m.usage_terms.as_deref(), Some("Editorial use only"));
        assert_eq!((m.contact.email.as_str(), m.contact.phone.as_str()), ("ann@example.org", "+61 3 0000 0000"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
