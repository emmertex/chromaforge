//! One test per kind of toast site in the panels the first survey did not drive: what kind of message each raises and
//! how long it stays, driven through the panel the way a person does. Neither the wording nor the place is asserted
//! (they are not the behaviour); a failure carries the command's error text, which is.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::{RightPanel, ViewMode};
use crate::toast::{self, ToastKind};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn demo() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1400.0, 900.0], 1.0);
    h.settle(T);
    h
}

fn run(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn open(h: &mut Headless, n: usize) -> Vec<u64> {
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(n).map(|p| p.0).collect();
    run(h, "library.select", json!({"ids": ids}));
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.right = RightPanel::Edit;
    h.settle(T);
    ids
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
}

fn right_click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
}

/// A user preset in the Presets panel's Favorites, in view: the Develop module with its left column.
fn develop_with_a_starred_preset() -> (Headless, String) {
    let mut h = demo();
    click(&mut h, "module:develop");
    h.request("ui.set", json!({"leftPanel": true}), T);
    open(&mut h, 1);
    let id = run(&mut h, "preset.create", json!({"name": "Survey", "group": "User Presets"}))["id"].as_str().unwrap().to_string();
    // starred, it is listed at the top of the panel, in view whatever the folders hold
    run(&mut h, "preset.favorite", json!({"id": id, "favorite": true}));
    h.settle(T);
    (h, id)
}

/// The one message on screen: its kind, and whether it stays as long as the policy says for that kind and its text.
pub(crate) fn only_toast(h: &Headless, what: &str) -> ToastKind {
    assert!(h.app.ui.toasts.len() <= 1, "{what}: more than one message: {:?}", h.app.ui.toasts);
    let t = h.app.ui.toast().unwrap_or_else(|| panic!("{what}: no message: {:?}", h.app.ui.toasts));
    let info = h.app.ui.settings.messages.info_seconds();
    let stays = toast::stay_seconds(t.kind, &t.text, info);
    assert!((t.until - t.at - stays).abs() < 1e-6, "{what}: a {:?} message stays {stays} s, this one {} s", t.kind, t.until - t.at);
    t.kind
}

/// Presets panel, a result: clicking a preset applies it, and the overlay shows what it did, so the one message is the
/// information kind that stays the time of its kind.
#[test]
fn clicking_a_preset_says_it_applied_as_a_message_that_stays_its_kind_time() {
    let (mut h, id) = develop_with_a_starred_preset();
    h.app.ui.toasts.clear();
    click(&mut h, &format!("presetFav:{id}"));
    h.step();
    assert_eq!(only_toast(&h, "apply"), ToastKind::Message);
}

/// Presets panel, guidance: hiding a preset from its menu tells the person where to get it back, as a message.
#[test]
fn hiding_a_preset_tells_where_to_get_it_back_as_a_message() {
    let (mut h, id) = develop_with_a_starred_preset();
    h.app.ui.toasts.clear();
    right_click(&mut h, &format!("presetFav:{id}"));
    click(&mut h, "item:presetHide");
    h.step();
    assert_eq!(only_toast(&h, "hide"), ToastKind::Message);
    assert!(h.app.session.preset_hidden.contains(&id), "the preset is hidden");
}

/// Presets panel, a result: Undo Update in a preset's menu restores its settings and says so as a message.
#[test]
fn undoing_a_preset_update_says_so_as_a_message() {
    let (mut h, id) = develop_with_a_starred_preset();
    run(&mut h, "develop.set", json!({"control": "light.exposure", "value": 0.5}));
    run(&mut h, "preset.update", json!({"id": id}));
    h.settle(T);
    h.app.ui.toasts.clear();
    right_click(&mut h, &format!("presetFav:{id}"));
    click(&mut h, "item:presetUndoUpdate");
    h.step();
    assert_eq!(only_toast(&h, "undo update"), ToastKind::Message);
    assert!(h.app.session.preset_undo.is_none(), "the update is undone");
}

/// The Map module's background jobs end in a message when they have something to say: a search that found nothing
/// (a refusal) and a download that finished (a result) are messages, a job that failed is an error that stays the
/// error time, and a lookup that filled no photo says so as a message.
#[test]
fn a_map_job_ends_in_the_kind_of_message_its_outcome_calls_for() {
    use crate::map::Job;
    use std::sync::mpsc::channel;
    fn done<V>(v: V, job: fn(std::sync::mpsc::Receiver<V>) -> Job) -> Job {
        let (tx, rx) = channel();
        let _ = tx.send(v);
        job(rx)
    }
    let mut h = demo();
    click(&mut h, "module:map");
    let finish = |h: &mut Headless, job: Job, what: &str, kind: ToastKind| {
        h.app.ui.toasts.clear();
        h.app.map.jobs.push(job);
        h.step();
        h.step();
        assert_eq!(only_toast(h, what), kind, "{what}");
    };
    finish(&mut h, done(Ok(Vec::new()), Job::Search), "a search with no result", ToastKind::Message);
    finish(&mut h, done(Err("the search service is down".into()), Job::Search), "a failed search", ToastKind::Error);
    finish(&mut h, done(Ok(1200), Job::Download), "a finished download", ToastKind::Message);
    finish(&mut h, done(Err("no network".into()), Job::Download), "a failed download", ToastKind::Error);
    finish(&mut h, done(Err("lookup refused".into()), Job::Geocode), "a failed lookup", ToastKind::Error);
    assert!(h.app.ui.toast().is_some_and(|t| t.text.contains("lookup refused")), "a failure carries the error text: {:?}", h.app.ui.toasts);
    finish(&mut h, done(Ok(json!({"provider": "given", "places": []})), Job::Geocode), "a lookup that filled nothing", ToastKind::Message);
}

/// Left panel, a button: deleting a collection that a smart collection tests says which ones list fewer photos now,
/// as the message with an Undo button (the button time), and its button brings the collection back.
#[test]
fn deleting_an_album_a_smart_collection_tests_offers_undo_as_a_button_message() {
    let mut h = demo();
    h.app.ui.toggle_sidebar_section("panel:navigator");
    click(&mut h, "module:library");
    h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true}), T);
    h.settle(T);
    let album = run(&mut h, "album.create", json!({"name": "Target", "addSelected": false}))["id"].as_u64().unwrap();
    let rules = json!({"ruleSet": {"rules": [{"field": "album", "op": "isNot", "value": album}]}});
    run(&mut h, "album.createSmart", json!({"name": "Direct", "rules": rules}));
    h.settle(T);
    h.app.ui.toasts.clear();
    h.app.ui.toast_action = None;
    right_click(&mut h, &format!("source:album:{album}"));
    click(&mut h, &format!("albumDelete:{album}"));
    h.step();
    assert!(h.app.session.catalog.album(lcc_catalog::AlbumId(album)).is_none(), "the collection is deleted");
    let a = h.app.ui.toast_action.as_ref().expect("a message with a button");
    assert_eq!(a.button, crate::i18n::tr("Undo"));
    let info = h.app.ui.settings.messages.info_seconds();
    let stays = toast::stay_seconds(ToastKind::Action, &a.text, info);
    assert!((a.until - h.view.ctx.input(|i| i.time) - stays).abs() < 1.0, "a button message stays the button time ({stays} s)");
    assert!(h.app.ui.toasts.is_empty(), "no second, plain message beside it: {:?}", h.app.ui.toasts);
    click(&mut h, "button:toastAction");
    h.step();
    assert!(h.app.session.catalog.album(lcc_catalog::AlbumId(album)).is_some(), "its button runs the undo");
    assert!(h.app.ui.toast_action.is_none(), "the message goes once its button ran");
}

/// Map panel, progress: Look Up Selected Photos with the online provider starts the lookup in the background and says
/// so as a message that stays its kind's time. The server is a closed local port, so nothing leaves the machine.
#[test]
fn the_map_look_up_button_says_it_started_as_a_message() {
    let mut h = demo();
    click(&mut h, "module:map");
    let id = h.app.session.catalog.alloc_photo_id();
    let mut photo = lcc_catalog::Photo::new(
        id,
        lcc_catalog::Source::File { path: "/x/lookup.jpg".into() },
        "lookup.jpg",
        "JPEG",
        600,
        400,
        "2026-01-01T00:00:00",
    );
    photo.meta.gps = Some((46.0, 7.0));
    h.app.session.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let ids = vec![id.0];
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "map.geocoder", json!({"provider": "online", "consent": true, "endpoint": "http://127.0.0.1:9"}));
    // the Reverse Geocoding section starts folded
    h.app.ui.section_open.insert("map:Reverse Geocoding".into(), true);
    h.settle(T);
    h.app.ui.toasts.clear();
    // the side panel scrolls: bring the button into view with the wheel
    let side = h.app.widgets.iter().find(|(w, _)| w == "map:side").map(|(_, r)| r.center()).expect("the map's side panel");
    h.request("ui.move", json!({"x": side.x, "y": side.y}), T);
    for _ in 0..20 {
        // (the filmstrip covers the window's lower part)
        if h.app.widgets.iter().any(|(w, r)| w == "button:mapLookUp" && r.bottom() < 700.0) {
            break;
        }
        h.request("ui.scroll", json!({"dy": -200.0}), T);
        h.settle(T);
    }
    click(&mut h, "button:mapLookUp");
    h.step();
    // the refused connection may already have raised its own error beside it: the progress message is the first one
    let first = h.app.ui.toasts.iter().min_by(|a, b| a.at.total_cmp(&b.at)).expect("a message");
    let info = h.app.ui.settings.messages.info_seconds();
    assert_eq!(first.text, crate::i18n::tr("Looking up locations…"), "the first message is the look-up's own: {:?}", h.app.ui.toasts);
    assert_eq!(first.kind, ToastKind::Message, "{:?}", h.app.ui.toasts);
    assert!((first.until - first.at - toast::stay_seconds(first.kind, &first.text, info)).abs() < 1e-6, "it stays the time of its kind");
}

/// A sticky message the app raises itself: sidecars that couldn't be written (their folder went read-only, as a share
/// that dropped out) are said by a message that has no end while they wait, with no time to run out in, and that is
/// replaced by a plain one once they are written.
#[cfg(unix)]
#[test]
fn the_sidecars_waiting_message_stays_until_they_are_written() {
    use std::os::unix::fs::PermissionsExt;
    let dir = lcc_testkit::TempDir::new("toast-sidecars");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, seed) in [("a.png", 90u8), ("b.png", 200)] {
        // (different pixels: the same picture twice is one photo)
        let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[seed, 120, 150, 255]; 64] };
        std::fs::write(dir.join(name), lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap())
            .unwrap();
    }
    let mut session = lcc_engine::Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    session.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let mut h = Headless::new(LccApp::new(session, Services { png: None, ..Default::default() }), [1400.0, 900.0], 1.0);
    h.settle(T);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    // the folder is made writable again however the test ends, so its temp dir can be removed
    struct Writable(std::path::PathBuf);
    impl Drop for Writable {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    let _writable = Writable(dir.to_path_buf());
    if std::fs::write(dir.join(".probe"), b"x").is_ok() {
        lcc_testkit::skip!(System, "root writes into a read-only folder");
        return;
    }
    let waiting = |h: &Headless| h.app.ui.toasts.iter().find(|t| t.key.as_deref() == Some("sidecars-waiting")).cloned();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    assert_eq!(ids.len(), 2, "both photos were imported");
    run(&mut h, "photo.rate", json!({"ids": [ids[0]], "rating": 4}));
    h.step();
    h.step();
    let t = waiting(&h).expect("a message that says so");
    assert_eq!(t.kind, ToastKind::Sticky);
    assert!(t.until.is_infinite(), "it has no end: {t:?}");
    // far longer than any message stays, and past the app's retry (every 10 s of frames)
    for _ in 0..1500 {
        h.step();
    }
    assert!(waiting(&h).is_some(), "still waiting: still said");
    // the person dismisses it: it stays away while the sidecars still wait
    click(&mut h, "button:toastDismiss:sidecars-waiting");
    h.step();
    h.step();
    assert!(waiting(&h).is_none(), "dismissed");
    // another photo's sidecar fails to write: the count it follows changes, and the dismissed message stays away
    run(&mut h, "photo.rate", json!({"ids": [ids[1]], "rating": 3}));
    assert_eq!(h.app.session.unsaved_sidecars(), 2, "two sidecars wait now");
    for _ in 0..200 {
        h.step();
    }
    assert!(waiting(&h).is_none(), "dismissed, it is not raised again while they wait");

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    // (the retry writes the ones whose files it already knows are reachable: it takes a few rounds, as the app's does)
    for _ in 0..5 {
        run(&mut h, "library.retrySidecars", json!({}));
        h.step();
        if h.app.session.unsaved_sidecars() == 0 {
            break;
        }
    }
    assert_eq!(h.app.session.unsaved_sidecars(), 0, "all written");
    h.step();
    h.step();
    assert!(waiting(&h).is_none(), "written: the message goes {:?}", h.app.ui.toasts);
    assert_eq!(only_toast(&h, "written"), ToastKind::Message, "and a plain message says they were written");
}

/// Grid, a failure: Show Alternatives on a photo that has no file on disk (the demo's) fails in the command, and the
/// grid says so as an error that stays the error time, carrying the command's own error text.
#[test]
fn a_grid_menu_command_that_fails_says_so_as_an_error_with_the_commands_text() {
    let mut h = demo();
    h.request("ui.set", json!({"view": "photoGrid"}), T);
    h.settle(T);
    let id = h.app.session.visible_cloned()[0].0;
    let want =
        h.request("engine.execute", json!({"command": "photo.showAlternatives", "params": {"id": id}}), T)["error"].as_str().unwrap().to_string();
    h.app.ui.toasts.clear();
    let thumb = h.app.widgets.iter().find(|(w, _)| *w == format!("thumb:{id}")).map(|(_, r)| r.center()).expect("the photo's thumbnail");
    let r = h.request("ui.click", json!({"x": thumb.x, "y": thumb.y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    click(&mut h, "menu:showAlternatives");
    h.step();
    assert_eq!(only_toast(&h, "show alternatives"), ToastKind::Error);
    let text = h.app.ui.toast().map(|t| t.text.clone()).unwrap_or_default();
    // (the toast leaves out the command wrapper and starts the sentence with a capital)
    assert!(!text.is_empty() && want.to_lowercase().contains(&text.to_lowercase()), "the command's own error text: {text:?} vs {want:?}");
    assert!(!text.contains("photo.showAlternatives"), "{text}");
}
