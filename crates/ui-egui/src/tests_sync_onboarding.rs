use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

type Answer = Arc<Mutex<Option<Sender<Result<Vec<String>, String>>>>>;

fn rect(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn has(h: &Headless, id: &str) -> bool {
    rect(h, id).is_some()
}

fn click(h: &mut Headless, id: &str) {
    if has(h, "settings:rows") {
        crate::settings_screen::reveal(h, id);
    }
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(SETTLE);
}

fn shot(h: &mut Headless, name: &str) {
    let Some(dir) = lcc_brand::env_os("TEST_SHOTS") else { return };
    h.app.services.png = Some(Box::new(|img: &lcc_raster::Rgba8| {
        lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(img), &lcc_codecs::EncodeMeta::default()).unwrap_or_default()
    }));
    h.app.services.write = Some(Box::new(|p: &str, b: &[u8]| std::fs::write(p, b).map_err(|e| e.to_string())));
    let path = std::path::Path::new(&dir).join(format!("{name}.png"));
    let r = h.request("ui.screenshot", json!({"path": path.to_string_lossy(), "headless": true}), T);
    assert_eq!(r["ok"], true, "{r}");
}

fn phone(app: LccApp) -> Headless {
    let mut h = Headless::new(app, [400.0, 860.0], 1.0);
    h.request("ui.widgets", json!({}), T);
    h.settle(SETTLE);
    h
}

#[test]
fn the_camera_roll_review_adds_in_place_and_offers_the_watch() {
    let dir = lcc_testkit::TempDir::new("lcc-sync-onboarding-roll");
    std::fs::create_dir_all(&dir).unwrap();
    let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[40, 90, 9, 255]; 64] };
    let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
    let photo = dir.join("IMG_1.png");
    std::fs::write(&photo, png).unwrap();

    let answer: Answer = Default::default();
    let a = answer.clone();
    let services = Services {
        png: None,

        pick_folder: Some(Box::new(|| None)),
        camera_roll: Some(Box::new(move || {
            let (tx, rx) = channel();
            *a.lock().unwrap() = Some(tx);
            Ok(rx)
        })),
        ..Default::default()
    };
    let mut app = LccApp::new(lcc_engine::Session::with_demo().with_fs(), services);
    app.ui.camera_roll_asked = true;
    let mut h = phone(app);
    h.app.run("file.addCameraRoll", json!({})).unwrap();
    answer.lock().unwrap().take().unwrap().send(Ok(vec![photo.to_string_lossy().to_string()])).unwrap();
    assert!(h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(Dialog::Import { .. }))), "the review opens");
    h.settle(SETTLE);
    let Some(Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("the review is open") };
    assert!(opts.camera_roll && !opts.copy && !opts.move_files, "the roll is added in place");
    assert!(has(&h, "check:importWatchCameraRoll"), "the review offers to keep adding new photos");
    assert!(has(&h, "label:importWatchCameraRollHelp"), "and says where they go");
    assert!(!has(&h, "button:importCopy") && !has(&h, "button:importMove"), "no Copy or Move for the roll");
    assert!(!h.app.ui.camera_roll_watch);
    click(&mut h, "check:importWatchCameraRoll");
    shot(&mut h, "sync-onboarding-camera-roll-review");
    assert!(h.app.ui.camera_roll_watch, "the box turns the roll's watch on");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_modern_title_lists_the_collections_and_shows_one() {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let set = app.session.execute("album.create", &json!({"name": "Immich", "folder": true})).unwrap()["id"].as_u64().unwrap();
    let wedding = app.session.execute("album.create", &json!({"name": "Wedding", "parent": set})).unwrap()["id"].as_u64().unwrap();
    app.ui.modern.enabled = true;
    let mut h = phone(app);

    click(&mut h, "modern:mode:library");
    assert!(has(&h, "button:modernSources"), "the title is a button");
    click(&mut h, "button:modernSources");
    assert!(has(&h, "panel:modernSources"), "the list opens");
    let id = format!("button:modernSource-album{wedding}");
    assert!(has(&h, &id), "a collection inside a set is listed");
    let panel = rect(&h, "panel:modernSources").unwrap();
    assert!(panel.right() <= 400.0 + 0.5, "the list fits the phone: {panel:?}");
    shot(&mut h, "sync-onboarding-sources");
    click(&mut h, &id);
    assert_eq!(h.app.session.source, lcc_engine::LibrarySource::Album(lcc_catalog::AlbumId(wedding)));
    assert!(!has(&h, "panel:modernSources"), "choosing closes the list");
    assert!(matches!(h.app.ui.view, crate::state::ViewMode::PhotoGrid | crate::state::ViewMode::SquareGrid), "the taps stay in the Library");

    click(&mut h, "button:modernSources");
    click(&mut h, "button:modernSource-all");
    assert_eq!(h.app.session.source, lcc_engine::LibrarySource::All);
}

#[test]
fn the_sync_collections_fit_a_phone_and_read_apart() {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.modern.enabled = true;
    let mut collections = vec![
        json!({"id": "roll:b", "kind": "cameraRoll", "name": "Camera Roll - Fold7", "owner": "b", "ownerName": "Fold7", "grant": "sync", "take": "previews", "most": "fullSync", "letters": "RP", "photos": 120}),
        json!({"id": "unfiled:a", "kind": "unfiled", "mine": true, "ownerName": "g1-cachy", "grant": "preview", "take": "none", "most": "none", "letters": "LN", "photos": 4}),
        json!({"id": "unfiled:b", "kind": "unfiled", "owner": "b", "ownerName": "Fold7", "grant": "sync", "take": "none", "most": "fullSync", "letters": "RN", "photos": 9}),
    ];
    for i in 0..4 {
        collections.push(json!({"id": format!("immich:u:{i}"), "kind": "collection", "immich": true, "name": format!("A rather long Immich album name {i}"), "grant": "sync", "take": if i == 0 { "previews" } else { "none" }, "most": "fullQuality", "letters": "IN", "photos": 30}));
    }
    let status = json!({
        "name": "g1-cachy",
        "paired": [],
        "catalogue": {
            "photos": 10,
            "group": {"mode": "catalogue", "devices": [{"deviceId": "a", "name": "g1-cachy", "me": true}, {"deviceId": "b", "name": "Fold7", "online": true, "paired": true}]},
            "collections": collections,
        },
    });
    app.peer_sync.set_status_for_test(status);
    let mut h = phone(app);
    h.app.ui.dialog = Some(Dialog::Settings { tab: "sync".into() });
    h.settle(SETTLE);
    // this device's own on the sharing page, the other's on its page
    for (page, keys) in [("button:syncSharing", &["unfiled:a"][..]), ("button:syncDevice-b", &["roll:b", "unfiled:b"][..])] {
        click(&mut h, page);
        // the other device's collections are folded until asked for
        if page == "button:syncDevice-b" {
            click(&mut h, "button:syncSome-b");
        }
        for key in keys {
            let id = format!("combo:syncPick-{key}");
            crate::settings_screen::reveal(&mut h, &id);
            let r = rect(&h, &id).unwrap_or_else(|| panic!("no {id}"));
            assert!(r.right() <= 400.0 + 0.5, "{id} is on screen: {r:?}");
        }
        let unfiled = h.app.widgets.iter().filter(|(w, _)| w.starts_with("text:syncCollection-unfiled")).count();
        assert_eq!(unfiled, 1, "{page} has only its device's unfiled row");
        click(&mut h, "button:syncBack");
    }
    assert_eq!(crate::panels::peer_sync::unfiled_name("Fold7"), crate::i18n::tr_format!("Not in a collection on {device}", device = "Fold7"));

    crate::settings_screen::reveal(&mut h, "text:syncImmichGroup");
    assert!(has(&h, "text:syncImmichGroup"));
    assert!(!has(&h, "combo:syncPick-immich:u:1"), "the albums start folded");
    click(&mut h, "text:syncImmichGroup");
    crate::settings_screen::reveal(&mut h, "combo:syncPick-immich:u:3");
    let r = rect(&h, "combo:syncPick-immich:u:3").expect("unfolded, every album has its choice");
    assert!(r.right() <= 400.0 + 0.5, "an album's choice is on screen: {r:?}");
    shot(&mut h, "sync-onboarding-collections");
}

/// Settings ▸ Sync on a phone: a paired device's address is typed, checked and saved to the pairings file; a bad
/// one shows its error and saves nothing. This device's own addresses are listed with the port it remembered, each
/// with a Copy button. The field takes the text as the soft keyboard sends it (`ui.text`).
#[test]
fn the_address_is_typed_checked_and_saved_and_this_devices_is_copyable() {
    let dir = lcc_testkit::TempDir::new("lcc-sync-onboarding-address");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("peers.json");
    lcc_engine::device_sync::testing::write_pairings_with_one_device(&path, "bb", "Desk");
    let mut app = LccApp::new(lcc_engine::Session::with_demo().with_fs(), Services { png: None, ..Default::default() });
    app.session.device_sync.store_path = Some(path.clone());
    app.session.device_sync.port = Some(34000 + (std::process::id() % 2000) as u16);
    let mut h = phone(app);
    h.app.ui.dialog = Some(Dialog::Settings { tab: "sync".into() });
    h.settle(SETTLE);
    let saved = || lcc_engine::device_sync::testing::saved_port_and_address(&path);
    let type_into = |h: &mut Headless, id: &str, text: &str| {
        crate::settings_screen::reveal(h, id);
        click(h, id);
        let r = h.request("ui.key", json!({"key": "A", "cmd": true}), T);
        assert_eq!(r["ok"], true, "{r}");
        if text.is_empty() {
            h.request("ui.key", json!({"key": "Backspace"}), T);
        } else {
            h.request("ui.text", json!({"text": text}), T);
        }
        let r = h.request("ui.key", json!({"key": "Enter"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    };
    let id = "field:syncAddress-bb";
    click(&mut h, "button:syncDevice-bb");
    crate::settings_screen::reveal(&mut h, id);
    let r = rect(&h, id).unwrap_or_else(|| panic!("no {id}"));
    assert!(r.right() <= 400.0 + 0.5 && r.width() > 60.0, "{id} fits the phone's screen: {r:?}");
    // the port this device listens on was picked and remembered
    let port = h.app.peer_sync.status_port().filter(|p| *p > 0).expect("the listening port is in the status");
    assert_eq!(saved().0.map(u64::from), Some(port), "the port is saved for the next start");
    // this device's addresses (none on a machine with no network) are listed with it, ready to copy
    click(&mut h, "button:syncBack");
    click(&mut h, "button:syncSharing");
    let addresses = h.app.peer_sync.addresses_in_status();
    for a in addresses.iter().take(1) {
        assert!(a.ends_with(&format!(":{port}")), "{a}");
        let copy = format!("button:syncCopyAddress-{a}");
        crate::settings_screen::reveal(&mut h, &copy);
        click(&mut h, &copy);
        assert_eq!(h.view.clipboard, *a, "Copy puts the address on the clipboard");
    }
    shot(&mut h, "sync-address-port");
    click(&mut h, "button:syncBack");
    click(&mut h, "button:syncDevice-bb");

    // bad input: the error shows and nothing is saved
    type_into(&mut h, "field:syncAddress-bb", "desk");
    assert!(has(&h, "error:sync-address:bb"), "an address with no port is refused");
    type_into(&mut h, "field:syncAddress-bb", "desk:70000");
    assert!(has(&h, "error:sync-address:bb"), "a port past 65535 is refused");
    assert_eq!(saved().1, None, "nothing was saved");

    // good input is saved, normalised, and the errors go
    type_into(&mut h, "field:syncAddress-bb", " desk.example.ts.net:4711 ");
    assert!(!has(&h, "error:sync-address:bb"));
    assert_eq!(saved(), (Some(port as u16), Some("desk.example.ts.net:4711".to_string())));
    // emptied: no address, and the port stays
    type_into(&mut h, "field:syncAddress-bb", "");
    assert_eq!(saved(), (Some(port as u16), None));
}

/// Types `text` into the box of Settings ▸ Sync ▸ Devices for a device that isn't listed, as pasted.
fn type_pair_address(h: &mut Headless, text: &str) {
    crate::settings_screen::reveal(h, "field:syncPairAddress");
    click(h, "field:syncPairAddress");
    h.request("ui.key", json!({"key": "A", "cmd": true}), T);
    h.request("ui.text", json!({"text": text}), T);
    h.settle(SETTLE);
}

/// Settings ▸ Sync ▸ Devices with no device paired and none found: the box for an address is there and fits a phone
/// and a desktop window; a bad address shows its error, keeps the text and starts nothing.
#[test]
fn the_box_for_an_address_is_there_with_no_device_paired() {
    for size in [[360.0, 780.0], [400.0, 860.0], [1300.0, 1000.0]] {
        let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, size, 1.0);
        h.request("ui.widgets", json!({}), T);
        h.app.peer_sync.set_status_for_test(json!({"running": true, "name": "Here", "found": [], "paired": [], "pairing": null, "catalogue": null}));
        h.app.ui.dialog = Some(Dialog::Settings { tab: "sync".into() });
        h.settle(SETTLE);
        crate::settings_screen::reveal(&mut h, "button:syncPairAddress");
        let (field, button) = (rect(&h, "field:syncPairAddress").unwrap(), rect(&h, "button:syncPairAddress").unwrap());
        assert!(field.width() >= 119.0 && field.left() >= 0.0, "{size:?}: {field:?}");
        assert!(button.right() <= size[0] + 0.5 && button.left() >= field.right(), "{size:?}: beside the field and on screen: {field:?} {button:?}");
        assert!(has(&h, "text:syncNothingFound"));
        // nothing typed: the button does nothing
        h.request("ui.clickWidget", json!({"id": "button:syncPairAddress"}), T);
        h.settle(SETTLE);
        assert!(!has(&h, "error:sync-pairAddress") && h.app.peer_sync.status_pairing().is_null());
        shot(&mut h, &format!("sync-pair-address-{}", size[0]));

        type_pair_address(&mut h, " tablet ");
        click(&mut h, "button:syncPairAddress");
        assert!(has(&h, "error:sync-pairAddress"), "{size:?}: an address with no port is refused");
        assert_eq!(h.app.peer_sync.pair_address_typed(), " tablet ", "and stays to be corrected");
        assert!(h.app.peer_sync.status_pairing().is_null(), "no pairing started");
        shot(&mut h, &format!("sync-pair-address-bad-{}", size[0]));
    }
}

/// The box gives way to a pairing in progress, and a failed one says what to do.
#[test]
fn a_failed_pairing_says_what_to_check() {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = phone(app);
    h.app.ui.dialog = Some(Dialog::Settings { tab: "sync".into() });
    let with = |h: &mut Headless, pairing: serde_json::Value| {
        h.app
            .peer_sync
            .set_status_for_test(json!({"running": true, "name": "Here", "found": [], "paired": [], "pairing": pairing, "catalogue": null}));
        h.settle(SETTLE);
    };
    for stage in ["connecting", "confirm", "waiting"] {
        with(&mut h, json!({"deviceId": "", "name": "desk:4711", "code": "123456", "stage": stage, "incoming": false}));
        assert!(has(&h, "button:syncCancelPairing") && !has(&h, "field:syncPairAddress"), "{stage}");
    }
    let mut texts = std::collections::BTreeSet::new();
    for problem in ["unreachable", "notLooking", "itself"] {
        let p = json!({"deviceId": "", "name": "desk:4711", "code": "", "stage": "failed", "incoming": false, "message": "raw os error 111", "problem": problem});
        let text = crate::panels::peer_sync::failure_text(&p).to_string();
        assert!(!text.is_empty() && !text.contains("os error") && !text.contains("{app}"), "{text}");
        texts.insert(text);
        with(&mut h, p);
        crate::settings_screen::reveal(&mut h, "text:syncPairingFailed");
        let r = rect(&h, "text:syncPairingFailed").unwrap();
        assert!(r.right() <= 400.5, "{problem}: {r:?}");
        assert!(has(&h, "field:syncPairAddress"), "{problem}: the box is back to try again");
        shot(&mut h, &format!("sync-pair-failed-{problem}"));
    }
    assert_eq!(texts.len(), 3);
    assert_eq!(crate::panels::peer_sync::failure_text(&json!({"message": "the codes did not match"})), "the codes did not match");
}

/// Typed on a phone with Return, against a second device on this machine that announces itself elsewhere: the codes
/// match, both store an address, and the field empties only then. The paired device's Address field shows it.
#[test]
fn a_device_that_is_not_listed_is_paired_by_its_address() {
    let dir = lcc_testkit::TempDir::new("lcc-sync-onboarding-pair-address");
    std::fs::create_dir_all(&dir).unwrap();
    let port = 36000 + (std::process::id() % 1000) as u16 * 2;
    let mut other = lcc_engine::Session::with_demo();
    other.device_sync.store_path = Some(dir.join("other.json"));
    other.device_sync.port = Some(port + 1);
    other.execute("sync.find", &json!({"on": true})).unwrap();
    let other_port = other.execute("sync.status", &json!({})).unwrap()["port"].as_u64().unwrap();
    let address = format!("127.0.0.1:{other_port}");

    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.session.device_sync.store_path = Some(dir.join("mine.json"));
    app.session.device_sync.port = Some(port);
    let mut h = phone(app);
    h.app.ui.dialog = Some(Dialog::Settings { tab: "sync".into() });
    h.settle(SETTLE);
    type_pair_address(&mut h, &format!("{address}\n"));
    h.request("ui.key", json!({"key": "Enter"}), T);
    assert!(h.step_until(T, |h| has(h, "syncCode")), "the code shows: {}", h.app.peer_sync.status_pairing());
    assert_eq!(h.app.peer_sync.pair_address_typed().trim(), address, "kept until it worked");
    let theirs = other.execute("sync.status", &json!({})).unwrap();
    assert_eq!(theirs["pairing"]["code"], h.app.peer_sync.status_pairing()["code"]);
    other.execute("sync.confirm", &json!({"accept": true})).unwrap();
    crate::settings_screen::reveal(&mut h, "button:syncCodesMatch");
    h.request("ui.clickWidget", json!({"id": "button:syncCodesMatch"}), T);
    assert!(h.step_until(T, |h| h.app.peer_sync.status_pairing()["stage"] == "paired"), "{}", h.app.peer_sync.status_pairing());
    h.settle(SETTLE);
    assert_eq!(h.app.peer_sync.pair_address_typed(), "", "emptied by the pairing");
    let saved = |file: &str| lcc_engine::device_sync::testing::saved_port_and_address(&dir.join(file)).1;
    assert_eq!(saved("mine.json").as_deref(), Some(address.as_str()));
    let mine = h.app.peer_sync.status_port().unwrap();
    assert!(h.step_until(T, |_| saved("other.json").is_some()));
    assert_eq!(saved("other.json"), Some(format!("127.0.0.1:{mine}")));
    // "OK" leads back to the main page, where the device now has its row
    click(&mut h, "button:syncPairingDone");
    let row = h.app.widgets.iter().find(|(w, _)| w.starts_with("button:syncDevice-")).map(|(w, _)| w.clone()).expect("the paired device's row");
    click(&mut h, &row);
    let id =
        h.app.widgets.iter().find(|(w, _)| w.starts_with("field:syncAddress-")).map(|(w, _)| w.clone()).expect("the paired device's Address field");
    // leaving that field untouched keeps the address
    crate::settings_screen::reveal(&mut h, &id);
    click(&mut h, &id);
    h.request("ui.key", json!({"key": "Enter"}), T);
    h.settle(SETTLE);
    assert_eq!(saved("mine.json").as_deref(), Some(address.as_str()));
    shot(&mut h, "sync-pair-address-paired");
}
