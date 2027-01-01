//! Settings ▸ Sync's pages: getting about, sharing everything, what a status shows, both shapes of the tab.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::panels::peer_sync::Page;
use crate::state::Dialog;
use crate::tests_sync_fixture::{interrupted, paused, running, status};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);
const PHONE: [f32; 2] = [400.0, 860.0];
const WIDE: [f32; 2] = [1400.0, 1000.0];

fn rect(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn has(h: &Headless, id: &str) -> bool {
    rect(h, id).is_some()
}

fn click(h: &mut Headless, id: &str) {
    if h.app.widgets.iter().any(|(w, _)| w == "settings:rows") {
        crate::settings_screen::reveal(h, id);
    }
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(SETTLE);
}

fn key(h: &mut Headless, key: &str) {
    let r = h.request("ui.key", json!({"key": key}), T);
    assert_eq!(r["ok"], true, "{key}: {r}");
    h.settle(SETTLE);
}

fn android_back(h: &mut Headless) {
    // (two Backs within a quarter of a second count as one)
    for _ in 0..20 {
        h.step();
    }
    for pressed in [true, false] {
        h.events.push(egui::Event::Key { key: egui::Key::BrowserBack, physical_key: None, pressed, repeat: false, modifiers: Default::default() });
    }
    h.settle(SETTLE);
}

fn page(h: &Headless) -> Page {
    h.app.peer_sync.page().clone()
}

fn settings_open(h: &Headless) -> bool {
    matches!(h.app.ui.dialog, Some(Dialog::Settings { .. }))
}

fn text(h: &Headless) -> String {
    h.painted_text().join("\n")
}

/// Settings ▸ Sync showing `st`, on a screen of `size`, in the Modern layout or the Classic one.
fn open(size: [f32; 2], modern: bool, st: Value) -> Headless {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.modern.enabled = modern;
    app.peer_sync.set_status_for_test(st);
    let mut h = Headless::new(app, size, 1.0);
    h.request("ui.widgets", json!({}), T);
    h.app.ui.dialog = Some(Dialog::Settings { tab: "sync".into() });
    h.settle(SETTLE);
    h
}

fn set(h: &mut Headless, st: Value) {
    h.app.peer_sync.set_status_for_test(st);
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

#[test]
fn a_phone_goes_from_the_main_page_to_a_page_and_back() {
    for modern in [true, false] {
        let mut h = open(PHONE, modern, status(running()));
        assert_eq!(page(&h), Page::Main);
        assert!(!has(&h, "button:syncBack") && !has(&h, "field:syncDeviceName") && !has(&h, "field:syncPairAddress"), "{modern}");
        assert!(!text(&h).contains("Looking for devices"), "only the pairing page looks busy: {modern}");

        // Esc
        click(&mut h, "button:syncSharing");
        assert_eq!(page(&h), Page::Sharing);
        assert!(has(&h, "field:syncDeviceName") && !has(&h, "button:syncDevice-pc"), "{modern}");
        key(&mut h, "Escape");
        assert!(settings_open(&h), "Esc leaves the page, not Settings: {modern}");
        assert_eq!(page(&h), Page::Main);
        // Android's Back
        click(&mut h, "button:syncDevice-pc");
        assert_eq!(page(&h), Page::Device("pc".into()));
        assert!(has(&h, "field:syncAddress-pc"), "{modern}");
        android_back(&mut h);
        assert!(settings_open(&h), "{modern}");
        assert_eq!(page(&h), Page::Main);
        // the row at the top of the page
        click(&mut h, "button:syncPairDevice");
        assert_eq!(page(&h), Page::Pairing);
        assert!(text(&h).contains("Looking for devices"), "{modern}");
        click(&mut h, "button:syncBack");
        assert_eq!(page(&h), Page::Main);
        // from the main page Back does what it did before: the phone's list of sections
        key(&mut h, "Escape");
        assert!(settings_open(&h) && h.app.modern_sheets.settings.wide, "{modern}");
    }
}

/// With no other device the tab opens on its pairing page by itself: Back leaves the tab as from its first page. A
/// page the person opened leads back to the first one.
#[test]
fn back_from_the_pairing_page_the_tab_opened_itself_leaves_the_tab() {
    for modern in [true, false] {
        let nobody = json!({"paired": [], "found": [], "offers": []});
        for esc in [true, false] {
            let mut h = open(PHONE, modern, nobody.clone());
            assert_eq!(page(&h), Page::Pairing, "{modern}");
            if esc {
                key(&mut h, "Escape")
            } else {
                android_back(&mut h)
            }
            assert!(settings_open(&h) && h.app.modern_sheets.settings.wide, "the list of sections: {modern} {esc}");
        }
        let mut h = open(PHONE, modern, nobody);
        click(&mut h, "button:syncBack");
        assert_eq!(page(&h), Page::Main, "the row on the page still shows the first page: {modern}");
        click(&mut h, "button:syncPairDevice");
        assert_eq!(page(&h), Page::Pairing);
        android_back(&mut h);
        assert!(settings_open(&h) && !h.app.modern_sheets.settings.wide, "{modern}");
        assert_eq!(page(&h), Page::Main, "{modern}");
    }
}

#[test]
fn nothing_on_any_page_is_off_a_phones_screen() {
    for modern in [true, false] {
        let long = "A desktop computer with a very long name indeed, in the study upstairs";
        let mut st = status(running());
        st["paired"][0]["name"] = json!(long);
        st["catalogue"]["collections"][0]["name"] = json!(long);
        st["catalogue"]["collections"][3]["grant"] = json!("sync");
        let mut h = open(PHONE, modern, st);
        for to in ["", "button:syncSharing", "button:syncPairDevice", "button:syncDevice-pc"] {
            if !to.is_empty() {
                click(&mut h, to);
            }
            for (id, r) in h.app.widgets.iter().filter(|(w, _)| w.contains("sync")) {
                assert!(r.left() >= -0.5 && r.right() <= PHONE[0] + 0.5, "{to} {modern}: {id} {r:?}");
            }
            if !to.is_empty() {
                click(&mut h, "button:syncBack");
            }
        }
    }
}

#[test]
fn a_wide_tab_shows_the_main_page_beside_the_chosen_one() {
    for (size, modern) in [([1400.0, 1000.0], false), ([1400.0, 1000.0], true)] {
        let mut h = open(size, modern, status(running()));
        let (main, side) = (rect(&h, "panel:syncMain").expect("the main page"), rect(&h, "panel:syncPage").expect("the page beside it"));
        assert!(main.right() <= side.left() && (main.top() - side.top()).abs() < 1.0, "{modern}: {main:?} {side:?}");
        assert!(has(&h, "check:syncShareAll") || has(&h, "check:syncCameraRoll"), "sharing is chosen first: {modern}");
        assert!(!has(&h, "button:syncBack"));
        let row = rect(&h, "button:syncDevice-pc").unwrap();
        assert!(row.right() <= main.right() + 0.5, "{row:?}");
        click(&mut h, "button:syncDevice-pc");
        assert!(has(&h, "field:syncAddress-pc") && has(&h, "button:syncDevice-lap"), "{modern}");
        let field = rect(&h, "field:syncAddress-pc").unwrap();
        assert!(field.left() >= side.left() - 0.5 && field.right() <= size[0], "{field:?}");
        // Esc closes Settings: there is no page to go back from
        key(&mut h, "Escape");
        assert!(!settings_open(&h), "{modern}");
    }
}

#[test]
fn a_cut_off_exchange_is_a_quiet_line_and_an_error_stays_red() {
    for size in [PHONE, WIDE] {
        let mut h = open(size, true, status(json!({"running": false, "last": 0, "error": "the clocks differ"})));
        assert!(has(&h, "error:sync-link-pc"));
        // the device answers, or is being tried: reconnecting, not paused
        let mut trying = paused();
        trying["running"] = json!(true);
        for link in [interrupted(), trying] {
            set(&mut h, status(link));
            assert!(!has(&h, "error:sync-link-pc"), "cut off is not an error");
            assert!(text(&h).contains("Reconnecting…") && !text(&h).contains("Paused"), "{size:?}: {}", text(&h));
        }
        set(&mut h, status(paused()));
        assert!(!has(&h, "error:sync-link-pc"));
        assert!(text(&h).contains("Paused: Desktop PC can't be reached"), "{size:?}: {}", text(&h));
        assert!(has(&h, "button:syncNow"), "{size:?}");
        click(&mut h, "button:syncDevice-pc");
        assert!(text(&h).contains("Paused: Desktop PC can't be reached"), "{size:?}: {}", text(&h));
        assert!(!has(&h, "error:sync-link-pc") && has(&h, "button:syncNow-pc"), "Sync Now where the pause is shown: {size:?}");
        for (id, r) in h.app.widgets.iter().filter(|(w, _)| w.contains("sync")) {
            assert!(r.left() >= -0.5 && r.right() <= size[0] + 0.5, "{size:?}: {id} {r:?}");
        }
    }
}

#[test]
fn waiting_for_an_answer_shows_only_while_an_invitation_is_unanswered() {
    const WAITING: &str = "Waiting for the invited devices to answer.";
    for size in [PHONE, WIDE] {
        // (`lap` is in the sync: an invitation kept for it has been answered)
        let mut st = status(running());
        st["catalogue"]["group"]["invited"] = json!(["lap"]);
        let mut h = open(size, true, st.clone());
        assert!(!text(&h).contains(WAITING), "{size:?}: {}", text(&h));
        st["catalogue"]["group"]["invited"] = json!(["tablet"]);
        set(&mut h, st);
        assert!(text(&h).contains(WAITING), "{size:?}: {}", text(&h));
    }
}

/// The phone's status when `have` of the archive's 18,400 thumbnails are here and the desktop PC can't supply `gone`.
fn archive_lacking(have: u64, gone: u64, link: Value) -> Value {
    let mut st = status(link);
    let total = |have: u64| json!([{"depth": "thumb", "have": have + 4_150, "want": 22_550, "gone": gone}]);
    st["catalogue"]["collections"][2]["progress"] = json!([{"depth": "thumb", "have": have, "want": 18_400, "gone": gone}]);
    st["catalogue"]["progress"] = total(have);
    st["catalogue"]["lacks"] = json!({"pc": {"thumb": gone}});
    st
}

#[test]
fn once_only_what_cant_be_had_is_left_the_line_says_so_and_stays() {
    const LINE: &str = "Live · 37 have no thumbnail on Desktop PC";
    let idle = || json!({"running": false, "last": 0, "error": null});
    for size in [PHONE, WIDE] {
        let mut h = open(size, true, archive_lacking(18_363, 37, running()));
        for link in [running(), idle()] {
            set(&mut h, archive_lacking(18_363, 37, link));
            assert!(text(&h).contains(LINE), "{size:?}: {}", text(&h));
            assert!(text(&h).contains("Thumbnails 22,513 · 37 not available"), "{size:?}: {}", text(&h));
        }
        // some still to come
        set(&mut h, archive_lacking(18_000, 37, running()));
        assert!(!text(&h).contains(LINE) && text(&h).contains("Thumbnails 22,150 of 22,550"), "{size:?}: {}", text(&h));
        assert!(text(&h).contains("Thumbnails 22,150 / 22,550"), "{size:?}: {}", text(&h));
        // one of them can be had after all
        set(&mut h, archive_lacking(18_364, 36, idle()));
        assert!(text(&h).contains("Live · 36 have no thumbnail on Desktop PC"), "{size:?}: {}", text(&h));
        click(&mut h, "button:syncDevice-pc");
        assert!(text(&h).contains("Live · 36 have no thumbnail on Desktop PC"), "{size:?}: {}", text(&h));
        for (id, r) in h.app.widgets.iter().filter(|(w, _)| w.contains("sync")) {
            assert!(r.left() >= -0.5 && r.right() <= size[0] + 0.5, "{size:?}: {id} {r:?}");
        }
    }
}

/// The sync record can't be read just now, or is still being read: the page says so, and doesn't offer to set up sync as
/// if there had never been any.
#[test]
fn a_record_that_cannot_be_read_is_not_offered_to_be_set_up_again() {
    let without_group = |extra: Value| {
        let mut st = status(json!({"running": false, "last": 0, "error": null}));
        let c = st["catalogue"].as_object_mut().unwrap();
        c.insert("group".into(), Value::Null);
        c.insert("collections".into(), json!([]));
        c.extend(extra.as_object().unwrap().clone());
        st
    };
    let offers = |h: &Headless| text(h).contains("Sync with");
    for size in [[384.0, 832.0], [1200.0, 800.0]] {
        let mut h = open(size, true, without_group(json!({})));
        assert!(offers(&h), "never set up: {}", text(&h));
        set(&mut h, without_group(json!({"error": "sync/replica.json can't be read: denied"})));
        assert!(text(&h).contains("replica.json can't be read: denied"), "{}", text(&h));
        assert!(!offers(&h), "{}", text(&h));
        set(&mut h, without_group(json!({"opening": true})));
        assert!(text(&h).contains("Opening your catalog") && !offers(&h), "{}", text(&h));
    }
}

#[test]
fn an_exchange_shows_how_far_it_got() {
    let mut st = status(running());
    st["catalogue"]["details"] = json!({"have": 5_711, "want": 87_489});
    let h = open(PHONE, true, st);
    assert!(text(&h).contains("Getting photo details: 5,711 of 87,489"), "{}", text(&h));
}

#[test]
fn an_incoming_pairing_is_seen_from_another_page() {
    for modern in [true, false] {
        let mut h = open(PHONE, modern, status(running()));
        click(&mut h, "button:syncDevice-pc");
        let mut st = status(running());
        st["pairing"] = json!({"deviceId": "x", "name": "Tablet", "code": "123456", "stage": "confirm", "incoming": true});
        set(&mut h, st.clone());
        assert_eq!(page(&h), Page::Pairing);
        assert!(has(&h, "syncCode") && has(&h, "button:syncCodesMatch"), "{modern}");
        // left alone by the person, it doesn't pull them back every frame
        click(&mut h, "button:syncBack");
        set(&mut h, st);
        assert_eq!(page(&h), Page::Main);
    }
}

#[test]
fn a_removed_devices_page_falls_back_to_the_main_page() {
    let mut h = open(PHONE, true, status(running()));
    click(&mut h, "button:syncDevice-lap");
    let mut st = status(running());
    st["paired"].as_array_mut().unwrap().pop();
    st["catalogue"]["group"]["devices"].as_array_mut().unwrap().pop();
    set(&mut h, st);
    assert_eq!(page(&h), Page::Main);
    assert!(has(&h, "button:syncDevice-pc") && !has(&h, "button:syncDevice-lap"));
}

/// The desktop PC's collections with the archive set to none by hand: nothing of it is wanted, so no progress.
fn one_different() -> Value {
    let mut st = status(running());
    let archive = &mut st["catalogue"]["collections"][2];
    archive["take"] = json!("none");
    archive["takes"] = json!({"me": "none"});
    archive["byHand"] = json!(true);
    archive["progress"] = json!([]);
    st["catalogue"]["progress"] = json!([{"depth": "thumb", "have": 4_150, "want": 4_150}]);
    st["catalogue"]["details"] = json!({"have": 4_150, "want": 4_150});
    st
}

/// A library from before: no level for everything from the desktop PC is stored.
fn no_level(mut st: Value) -> Value {
    st["catalogue"]["everythingChosen"] = json!([]);
    st
}

/// Only the collection `c2026` from the desktop PC, as with a whole catalog shared.
fn one_collection() -> Value {
    let mut st = status(running());
    st["catalogue"]["collections"].as_array_mut().unwrap().retain(|c| c["mine"] == true || c["id"] == "c2026");
    st
}

/// What was asked of the engine: this session syncs nothing, so each command that runs leaves its error.
fn asked(h: &Headless) -> Vec<&String> {
    h.app.peer_sync.errors.keys().filter(|k| k.starts_with("col:")).collect()
}

#[test]
fn the_collections_are_folded_until_asked_for_and_again_the_next_time() {
    for modern in [true, false] {
        let mut h = open(PHONE, modern, status(running()));
        click(&mut h, "button:syncDevice-pc");
        assert!(has(&h, "combo:syncEverything-pc") && !has(&h, "combo:syncPick-c2026"), "{modern}");
        assert!(text(&h).contains("Everything from Desktop PC") && text(&h).contains("Optional. All use Thumbnails now."), "{}", text(&h));
        click(&mut h, "button:syncSome-pc");
        assert!(has(&h, "combo:syncPick-c2026") && text(&h).contains("Same as above"), "{}", text(&h));
        click(&mut h, "button:syncBack");
        click(&mut h, "button:syncDevice-pc");
        assert!(!has(&h, "combo:syncPick-c2026"), "folded again: {modern}");
    }
}

#[test]
fn everything_is_one_command_and_the_engines_level_is_shown() {
    let mut h = open(PHONE, true, one_different());
    click(&mut h, "button:syncDevice-pc");
    assert!(text(&h).contains("Set differently: 1") && !text(&h).contains("Mixed"), "{}", text(&h));
    click(&mut h, "combo:syncEverything-pc");
    click(&mut h, "option:syncEverything-previews");
    assert!(h.app.peer_sync.errors.contains_key("dev:pc") && asked(&h).is_empty(), "{:?}", h.app.peer_sync.errors);
    let mut st = one_different();
    st["catalogue"]["everything"] = json!({"pc": "previews"});
    set(&mut h, st);
    // the two that follow are waiting for the new level: only the one picked by hand differs
    assert!(text(&h).contains("Set differently: 1"), "{}", text(&h));
    assert!(!text(&h).contains("New collections aren't kept here"), "{}", text(&h));
}

#[test]
fn with_no_level_stored_the_page_says_new_collections_ask_and_picking_the_shown_one_sends_it() {
    let mut h = open(PHONE, true, no_level(status(running())));
    click(&mut h, "button:syncDevice-pc");
    assert!(text(&h).contains("New collections aren't kept here until you choose a level."), "{}", text(&h));
    click(&mut h, "combo:syncEverything-pc");
    click(&mut h, "option:syncEverything-thumbnails");
    assert!(h.app.peer_sync.errors.contains_key("dev:pc"), "{:?}", h.app.peer_sync.errors);
}

/// The level a collection already has, picked in its own row, is sent: it then stays there.
#[test]
fn picking_the_level_a_collection_has_sends_it() {
    let mut h = open(PHONE, true, status(running()));
    click(&mut h, "button:syncDevice-pc");
    click(&mut h, "button:syncSome-pc");
    click(&mut h, "combo:syncPick-c2025");
    click(&mut h, "option:syncTake-c2025-thumbnails");
    assert_eq!(asked(&h), ["col:c2025"]);
}

#[test]
fn same_as_above_puts_a_collection_back() {
    let mut h = open(PHONE, true, one_different());
    click(&mut h, "button:syncDevice-pc");
    click(&mut h, "button:syncSome-pc");
    click(&mut h, "combo:syncPick-archive");
    click(&mut h, "option:syncSame-archive");
    assert_eq!(asked(&h), ["col:archive"]);
}

#[test]
fn one_collection_from_a_device_has_no_folded_row() {
    let mut h = open(PHONE, true, one_collection());
    click(&mut h, "button:syncDevice-pc");
    assert!(has(&h, "combo:syncEverything-pc") && !has(&h, "button:syncSome-pc") && !has(&h, "combo:syncPick-c2026"));
}

/// With one collection the drop-down for everything is that collection's too, also when it was set otherwise.
#[test]
fn one_collection_set_otherwise_is_changed_by_the_drop_down_for_everything() {
    let mut st = one_collection();
    let only = st["catalogue"]["collections"].as_array_mut().unwrap().iter_mut().find(|c| c["id"] == "c2026").unwrap();
    only["take"] = json!("none");
    only["byHand"] = json!(true);
    st["catalogue"]["everything"] = json!({"pc": "previews"});
    let mut h = open(PHONE, true, st);
    click(&mut h, "button:syncDevice-pc");
    click(&mut h, "combo:syncEverything-pc");
    click(&mut h, "option:syncEverything-previews");
    assert!(h.app.peer_sync.errors.contains_key("dev:pc"), "{:?}", h.app.peer_sync.errors);
    assert_eq!(asked(&h), ["col:c2026"]);
}

/// The drop-down for everything says what new collections will get, also when the only one is allowed less.
#[test]
fn one_collection_allowed_less_than_the_stored_level_counts_as_following_it() {
    let mut st = one_collection();
    let only = st["catalogue"]["collections"].as_array_mut().unwrap().iter_mut().find(|c| c["id"] == "c2026").unwrap();
    only["grant"] = json!("preview");
    only["most"] = json!("previews");
    only["take"] = json!("previews");
    st["catalogue"]["everything"] = json!({"pc": "fullQuality"});
    let mut h = open(PHONE, true, st);
    click(&mut h, "button:syncDevice-pc");
    assert!(text(&h).contains("Full Quality") && !has(&h, "button:syncSome-pc"), "{}", text(&h));
}

/// The only collection set by hand to something else has its row under "Change for some collections".
#[test]
fn one_collection_set_by_hand_has_its_folded_row() {
    let mut st = one_collection();
    let only = st["catalogue"]["collections"].as_array_mut().unwrap().iter_mut().find(|c| c["id"] == "c2026").unwrap();
    only["take"] = json!("none");
    only["byHand"] = json!(true);
    st["catalogue"]["everything"] = json!({"pc": "previews"});
    let mut h = open(PHONE, true, st);
    click(&mut h, "button:syncDevice-pc");
    assert!(text(&h).contains("Previews") && text(&h).contains("Set differently: 1"), "{}", text(&h));
    click(&mut h, "button:syncSome-pc");
    click(&mut h, "combo:syncPick-c2026");
    click(&mut h, "option:syncTake-c2026-previews");
    assert_eq!(asked(&h), ["col:c2026"]);
    assert!(!h.app.peer_sync.errors.contains_key("dev:pc"), "the one collection alone");
}

/// Once its owner has left the sync, nothing new comes from it: what is left is set collection by collection.
#[test]
fn a_device_that_left_is_set_by_collection() {
    for (mut st, rows) in [(one_collection(), 1), (status(running()), 3)] {
        st["catalogue"]["group"]["devices"][1]["left"] = json!(true);
        let mut h = open(PHONE, true, st);
        click(&mut h, "button:syncDevice-pc");
        assert!(!has(&h, "combo:syncEverything-pc") && !has(&h, "button:syncSome-pc"), "{rows}: {}", text(&h));
        assert_eq!(h.app.widgets.iter().filter(|(w, _)| w.starts_with("combo:syncPick-")).count(), rows);
        click(&mut h, "combo:syncPick-c2026");
        click(&mut h, "option:syncTake-c2026-none");
        assert_eq!(asked(&h), ["col:c2026"], "{rows}");
    }
}

#[test]
fn ticking_share_everything_says_when_it_lowers_what_others_may_add() {
    let warning = "Ticking this stops others adding photos";
    let mut h = open(PHONE, true, status(running()));
    click(&mut h, "button:syncSharing");
    assert!(!text(&h).contains(warning), "{}", text(&h));
    let mut st = status(running());
    st["catalogue"]["collections"][3]["grant"] = json!("sync");
    set(&mut h, st);
    assert!(text(&h).contains(warning), "{}", text(&h));
}

#[test]
fn a_search_for_a_collection_opens_the_folded_row() {
    let mut h = open(PHONE, true, status(running()));
    h.app.modern_sheets.settings.search = "Archive 2010".into();
    h.settle(SETTLE);
    for _ in 0..12 {
        h.step();
    }
    assert!(matches!(page(&h), Page::Device(_)), "{:?}", page(&h));
    assert!(has(&h, "combo:syncPick-archive"), "{}", text(&h));
}

#[test]
fn a_search_opens_the_page_that_has_the_setting() {
    let mut h = open([1400.0, 1000.0], false, status(running()));
    assert!(!has(&h, "field:syncAddress-pc"));
    h.app.modern_sheets.settings.search = "pairing by address fills".into();
    h.settle(SETTLE);
    for _ in 0..12 {
        h.step();
    }
    assert!(matches!(page(&h), Page::Device(_)), "{:?}", page(&h));
    assert!(has(&h, "settings:section:sync"), "and Sync stays listed");
}

/// The tick runs the engine's commands for real: every collection of this device ends up shared, and unticking
/// changes nothing.
#[test]
fn sharing_everything_shares_every_collection_and_unticking_changes_nothing() {
    let dir = lcc_testkit::TempDir::new("lcc-sync-page-share");
    std::fs::create_dir_all(&dir).unwrap();
    let peers = dir.join("peers.json");
    lcc_engine::device_sync::testing::write_pairings_with_one_device(&peers, "bb", "Desktop PC");
    let mut session = lcc_engine::Session::new().with_fs();
    session.device_sync.store_path = Some(peers);
    session.device_sync.port = Some(38000 + (std::process::id() % 1000) as u16);
    session.open_library(dir.join("lib"), false).unwrap();
    for name in ["Trip", "Garden"] {
        session.execute("album.create", &json!({"name": name})).unwrap();
    }
    session.execute("sync.setup", &json!({"device": "bb", "mode": "collections"})).unwrap();
    let mut h = Headless::new(LccApp::new(session, Services { png: None, ..Default::default() }), PHONE, 1.0);
    h.app.ui.modern.enabled = true;
    h.request("ui.widgets", json!({}), T);
    h.app.ui.dialog = Some(Dialog::Settings { tab: "sync".into() });
    h.settle(SETTLE);
    let grants = |h: &mut Headless| -> Vec<String> {
        let st = h.app.session.execute("sync.status", &json!({})).unwrap();
        let all = st["catalogue"]["collections"].as_array().cloned().unwrap_or_default();
        all.iter().filter(|c| c["mine"] == true).map(|c| c["grant"].as_str().unwrap_or_default().to_string()).collect()
    };
    click(&mut h, "button:syncSharing");
    assert!(grants(&mut h).iter().all(|g| g == "none"), "nothing is shared by itself: {:?}", grants(&mut h));
    click(&mut h, "check:syncShareAll");
    let shared = grants(&mut h);
    assert_eq!(shared, ["serve", "serve", "serve"], "two albums and the photos in none: {:?}", h.app.peer_sync.errors);
    assert!(has(&h, "radio:syncShare-serve") && !has(&h, "combo:syncPick-unfiled"), "ticked: one level, no list");
    click(&mut h, "radio:syncShare-preview");
    assert_eq!(grants(&mut h), ["preview", "preview", "preview"]);
    click(&mut h, "check:syncShareAll");
    assert_eq!(grants(&mut h), ["preview", "preview", "preview"], "unticking only shows the list");
    assert!(!has(&h, "radio:syncShare-preview"));
    assert!(h.app.widgets.iter().any(|(w, _)| w.starts_with("combo:syncPick-")));
    // a change made elsewhere that leaves one unshared keeps the tick off, and shows the list
    click(&mut h, "check:syncShareAll");
    assert_eq!(grants(&mut h), ["preview", "preview", "preview"], "all at one level already: ticking raises nothing");
    let id = h.app.session.execute("album.create", &json!({"name": "New"})).unwrap()["id"].as_u64().unwrap();
    h.app.session.execute("sync.skip", &json!({"album": id})).unwrap();
    for _ in 0..30 {
        h.step();
    }
    h.settle(SETTLE);
    assert!(!has(&h, "radio:syncShare-preview"), "something isn't shared: not ticked");
}

/// Pictures of the pages (`TEST_SHOTS`), with made-up devices.
#[test]
fn the_sync_pages_are_drawn() {
    let mut h = open(PHONE, true, status(running()));
    shot(&mut h, "after-phone-main");
    click(&mut h, "button:syncDevice-pc");
    let mut st = status(running());
    st["catalogue"]["details"] = json!({"have": 5_711, "want": 87_489});
    set(&mut h, st);
    shot(&mut h, "after-phone-device-details");
    set(&mut h, status(interrupted()));
    shot(&mut h, "after-phone-device-paused");
    click(&mut h, "button:syncBack");
    click(&mut h, "button:syncSharing");
    shot(&mut h, "after-phone-sharing");
    click(&mut h, "check:syncShareAll");
    click(&mut h, "button:syncBack");
    click(&mut h, "button:syncPairDevice");
    shot(&mut h, "after-phone-pairing");

    let mut h = open([1400.0, 1000.0], true, status(running()));
    shot(&mut h, "after-wide-sharing");
    click(&mut h, "button:syncDevice-pc");
    shot(&mut h, "after-wide-device");
    let mut h = open([1400.0, 1000.0], false, status(running()));
    shot(&mut h, "after-wide-classic");
    let mut h = open(PHONE, false, status(running()));
    shot(&mut h, "after-phone-main-classic");
    // the light theme, and the Compact layout's look
    let mut h = open([1400.0, 1000.0], false, status(running()));
    h.app.ui.settings.appearance_mode = crate::state::AppearanceMode::Light;
    h.settle(SETTLE);
    click(&mut h, "button:syncDevice-pc");
    shot(&mut h, "after-wide-light");
    h.app.ui.settings.compact_layout = true;
    h.settle(SETTLE);
    shot(&mut h, "after-wide-compact");
    // what is kept of a device: folded, open with one collection set differently, and paused
    for (size, tag) in [(PHONE, "phone"), ([1400.0, 1000.0], "wide")] {
        let mut h = open(size, true, status(running()));
        click(&mut h, "button:syncDevice-pc");
        shot(&mut h, &format!("after-{tag}-keep-closed"));
        let row = rect(&h, "button:syncSome-pc").expect("the folded row");
        let on_row = |h: &Headless| {
            let at = h.view.ctx.memory(|m| m.focused()).and_then(|id| h.view.ctx.read_response(id));
            at.is_some_and(|r| r.rect.center().distance(row.center()) < 1.0)
        };
        for _ in 0..80 {
            if on_row(&h) {
                break;
            }
            key(&mut h, "Tab");
        }
        assert!(on_row(&h), "Tab reaches the folded row: {tag}");
        let accent = crate::theme::Tokens::get(&h.view.ctx).accent;
        let ringed = h.view.painted_shapes().iter().any(
            |s| matches!(s, egui::Shape::Rect(r) if r.stroke.color == accent && r.stroke.width > 0.0 && r.rect.center().distance(row.center()) < 1.0),
        );
        assert!(ringed, "and the row with the keyboard is ringed: {tag}");
        shot(&mut h, &format!("after-{tag}-keyboard"));
        set(&mut h, no_level(status(running())));
        shot(&mut h, &format!("after-{tag}-keep-nolevel"));
        let mut one = one_collection();
        let only = one["catalogue"]["collections"].as_array_mut().unwrap().iter_mut().find(|c| c["id"] == "c2026").unwrap();
        only["take"] = json!("none");
        only["byHand"] = json!(true);
        only["progress"] = json!([]);
        one["catalogue"]["progress"] = json!([]);
        one["catalogue"]["details"] = json!({"have": 0, "want": 0});
        set(&mut h, one);
        shot(&mut h, &format!("after-{tag}-keep-one"));
        set(&mut h, status(running()));
        set(&mut h, one_different());
        click(&mut h, "button:syncSome-pc");
        crate::settings_screen::reveal(&mut h, "combo:syncPick-archive");
        shot(&mut h, &format!("after-{tag}-keep-open"));
        let mut h = open(size, true, status(interrupted()));
        shot(&mut h, &format!("after-{tag}-paused-list"));
        click(&mut h, "button:syncDevice-pc");
        shot(&mut h, &format!("after-{tag}-paused"));
    }
}
