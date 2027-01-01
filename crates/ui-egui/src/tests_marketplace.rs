//! Plug-in Manager Marketplace tab: showing it fetches the list; community entries show only when asked, with a
//! warning; a page lists supported platforms and offers nothing where unsupported; Install/Update work from the page;
//! an installed plug-in's page leads to Installed; the automatic pass updates an installed plug-in only when turned on.
//! One window: opens on Installed, resizes both ways.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::panels::marketplace as window;
use crate::tests_plugin_updates::{FETCHER_TURN, Served};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);
const TOOLS: &str = "test.uimarket.tools";
const LOOK: &str = "test.uimarket.look";
const ELSEWHERE: &str = "test.uimarket.elsewhere";

fn plugin(id: &str, version: &str) -> Vec<u8> {
    plugin_asking(id, version, json!({"catalog": true, "network": ["api.example.org"]}))
}

fn plugin_asking(id: &str, version: &str, permissions: Value) -> Vec<u8> {
    let manifest = json!({"id": id, "name": "Market Tools", "version": version, "permissions": permissions}).to_string();
    let esc = manifest.replace('"', "\\\"");
    let src = format!(
        r#"(module (memory (export "memory") 2)
  (data (i32.const 16) "{esc}") (data (i32.const 8192) "{{}}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const 2) (i64.const 32)) (i64.const 8192))))"#,
        ml = manifest.len(),
    );
    wat::parse_str(&src).unwrap()
}

struct Market {
    served: Arc<Served>,
    entries: Vec<Value>,
}

impl Market {
    fn list(&mut self, id: &str, version: &str, tier: &str, bytes: &[u8], more: Value) {
        let url = format!("https://releases.test/{id}/{version}/module.wasm");
        self.served.0.lock().unwrap().insert(url.clone(), bytes.to_vec());
        let mut e = json!({"id": id, "name": format!("Name of {id}"), "version": version, "kind": "plugin", "tier": tier, "url": url,
            "sha256": lcc_plugins::marketplace::sha256_hex(bytes), "size": bytes.len(), "summary": "Does a thing", "author": "Ann",
            "platforms": ["macos", "windows", "linux", "android"], "license": "MIT", "homepage": "https://example.org/tools"});
        for (k, v) in more.as_object().into_iter().flatten() {
            e[k] = v.clone();
        }
        self.entries.retain(|o| o["id"] != id);
        self.entries.push(e);
        let index = json!({"format": 1, "generated": "2026-11-23T04:17:09Z", "source": "https://market.test", "plugins": self.entries});
        self.served.0.lock().unwrap().insert(lcc_engine::cmd::marketplace::index_url().unwrap(), index.to_string().into_bytes());
    }
}

struct Restore;

impl Drop for Restore {
    fn drop(&mut self) {
        window::LIVE.set(false);
        if let Some(m) = lcc_engine::cmd::plugins::manager().as_mut() {
            m.set_fetcher(Arc::new(lcc_plugins::updates::Net));
            let _ = m.uninstall(TOOLS);
            let _ = m.uninstall(LOOK);
        }
        lcc_engine::cmd::marketplace::reset_for_test();
    }
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn shown(h: &Headless, text: &str) -> bool {
    h.painted_text().iter().any(|t| t.contains(text))
}

fn version() -> Option<String> {
    let m = lcc_engine::cmd::plugins::manager();
    Some(m.as_ref()?.get(TOOLS)?.plugin.manifest().version.clone())
}

fn finish(h: &mut Headless) {
    assert!(h.step_until(T, |_| !window::running()), "the marketplace worker finished");
    h.settle(T);
}

/// Opens the Plug-in Manager on Marketplace (entry `id` selected), or closes it.
fn open(h: &mut Headless, open: bool, id: Option<&str>) {
    let mut p = json!({"open": open});
    if let Some(id) = id {
        p["id"] = json!(id);
    }
    let command = if open { "plugins.marketplace" } else { "plugins.manager" };
    let r = h.request("engine.execute", json!({"command": command, "params": p}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    finish(h);
}

#[test]
fn the_marketplace_lists_installs_and_updates() {
    let _turn = FETCHER_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    lcc_engine::cmd::plugins::use_in_memory_manager();
    lcc_engine::cmd::marketplace::reset_for_test();
    let mut market = Market { served: Arc::new(Served::default()), entries: Vec::new() };
    market.list(
        TOOLS,
        "1.0.0",
        "vetted",
        &plugin(TOOLS, "1.0.0"),
        json!({"permissions": ["catalog", "network"], "network": ["api.example.org"],
        "review": {"by": "bob", "date": "2026-11-01"}}),
    );
    market.list(LOOK, "1.0.0", "community", &plugin(LOOK, "1.0.0"), json!({}));
    market.list(ELSEWHERE, "1.0.0", "community", &plugin(ELSEWHERE, "1.0.0"), json!({"platforms": ["web"]}));
    let _restore = Restore;
    lcc_engine::cmd::plugins::manager().as_mut().unwrap().set_fetcher(market.served.clone());
    window::LIVE.set(true);
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    h.app.startup_update_check = true;
    h.settle(T);

    open(&mut h, true, None);
    assert!(has(&h, &format!("marketplaceEntry:{TOOLS}")) && !has(&h, &format!("marketplaceEntry:{LOOK}")), "{:?}", h.painted_text());
    assert!(shown(&h, "2 community plug-ins aren't shown."), "{:?}", h.painted_text());
    assert!(shown(&h, "Reviewed by bob, a marketplace maintainer, on 2026-11-01."), "{:?}", h.painted_text());
    assert!(shown(&h, "Connect to the network: api.example.org"), "what it may ask for, before anything is downloaded: {:?}", h.painted_text());
    for p in ["macos", "windows", "linux", "android"] {
        assert!(has(&h, &format!("marketplacePlatform:{TOOLS}:{p}:yes")), "{p}");
    }

    assert!(h.click_as_user("marketplaceCommunity"));
    assert!(has(&h, &format!("marketplaceEntry:{LOOK}")) && shown(&h, "Community plug-ins passed automatic checks only"), "{:?}", h.painted_text());
    assert!(h.click_as_user(&format!("marketplaceEntry:{ELSEWHERE}")));
    let here = lcc_plugins::marketplace::platform();
    assert!(has(&h, &format!("marketplacePlatform:{ELSEWHERE}:{here}:no")), "{:?}", h.app.widgets.iter().map(|(w, _)| w).collect::<Vec<_>>());
    assert!(shown(&h, "It isn't available for") && shown(&h, "Passed automatic checks only."), "{:?}", h.painted_text());
    assert!(h.click_as_user(&format!("button:marketplaceInstall:{ELSEWHERE}")));
    finish(&mut h);
    assert!(lcc_engine::cmd::plugins::manager().as_ref().unwrap().get(ELSEWHERE).is_none(), "the button is off there");

    let r = h.request("engine.execute", json!({"command": "plugins.marketplace", "params": {"open": true, "query": "uimarket.tools"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert!(has(&h, &format!("marketplaceEntry:{TOOLS}")) && !has(&h, &format!("marketplaceEntry:{LOOK}")));
    let _ = h.request("engine.execute", json!({"command": "plugins.marketplace", "params": {"open": true, "query": ""}}), T);
    h.settle(T);

    assert!(h.click_as_user(&format!("marketplaceEntry:{TOOLS}")));
    assert!(h.click_as_user(&format!("button:marketplaceInstall:{TOOLS}")));
    finish(&mut h);
    assert_eq!(version().as_deref(), Some("1.0.0"), "{:?}", h.painted_text());
    let granted = lcc_engine::cmd::plugins::manager().as_ref().unwrap().get(TOOLS).unwrap().effective();
    assert!(granted.is_empty(), "installing grants nothing: {granted:?}");
    assert!(has(&h, &format!("pluginEnabled:{TOOLS}")), "the new plug-in shows on the Installed tab");

    // an update of an installed plug-in is the Installed tab's. The Marketplace tab draws no
    // update control for it, no Refresh, and no automatic-update box
    let installed_page = |h: &mut Headless| {
        let r = h.request("engine.execute", json!({"command": "plugins.page", "params": {"id": TOOLS, "tab": "about", "open": true}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
        finish(h);
    };
    market.list(TOOLS, "1.1.0", "vetted", &plugin(TOOLS, "1.1.0"), json!({}));
    open(&mut h, false, None);
    open(&mut h, true, Some(TOOLS));
    assert_eq!(version().as_deref(), Some("1.0.0"));
    for gone in ["button:marketplaceUpdateAll", "button:marketplaceRefresh", "marketplaceAutoUpdate"] {
        assert!(!has(&h, gone), "{gone} isn't drawn: {:?}", h.painted_text());
    }
    for gone in [format!("button:marketplaceUpdate:{TOOLS}"), format!("marketplaceAuto:{TOOLS}"), format!("button:marketplaceInstall:{TOOLS}")] {
        assert!(!has(&h, &gone), "{gone} isn't drawn on an installed plug-in's entry");
    }
    assert!(!shown(&h, "Update"), "no update label on the Marketplace tab: {:?}", h.painted_text());
    // the Installed tab has them: Update, Update All, and the automatic-update box
    installed_page(&mut h);
    assert!(has(&h, "button:pluginUpdateAll") && has(&h, &format!("button:pluginUpdate:{TOOLS}")), "{:?}", h.painted_text());
    assert!(shown(&h, "Version 1.1.0 is available") && has(&h, &format!("pluginAutoUpdate:{TOOLS}")), "{:?}", h.painted_text());
    assert!(h.click_as_user(&format!("button:pluginUpdate:{TOOLS}")));
    finish(&mut h);
    assert_eq!(version().as_deref(), Some("1.1.0"));
    assert!(!has(&h, &format!("button:pluginUpdate:{TOOLS}")) && !has(&h, "button:pluginUpdateAll"));

    market.list(TOOLS, "1.2.0", "vetted", &plugin(TOOLS, "1.2.0"), json!({}));
    open(&mut h, false, None);
    window::look_again();
    h.settle(T);
    finish(&mut h);
    assert_eq!(version().as_deref(), Some("1.1.0"), "off by default");
    // Update All, from the Installed tab
    open(&mut h, true, Some(TOOLS));
    installed_page(&mut h);
    assert!(h.click_as_user("button:pluginUpdateAll"));
    finish(&mut h);
    assert_eq!(version().as_deref(), Some("1.2.0"), "{:?}", h.painted_text());
    market.list(TOOLS, "1.3.0", "vetted", &plugin(TOOLS, "1.3.0"), json!({}));
    open(&mut h, false, None);
    open(&mut h, true, Some(TOOLS));
    installed_page(&mut h);
    assert!(h.click_as_user(&format!("pluginAutoUpdate:{TOOLS}")));
    h.settle(T);
    open(&mut h, false, None);
    window::look_again();
    h.settle(T);
    finish(&mut h);
    assert_eq!(version().as_deref(), Some("1.3.0"), "{:?}", h.painted_text());

    // Remove lives on the Installed tab
    open(&mut h, true, Some(TOOLS));
    assert!(!has(&h, &format!("button:marketplaceRemove:{TOOLS}")) && has(&h, &format!("button:marketplaceOpenInstalled:{TOOLS}")));
}
/// The shared manager swapped for one with a folder of its own; dropping puts the old one back.
struct OnDisk {
    before: Option<lcc_plugins::Manager>,
    dir: std::path::PathBuf,
}

impl OnDisk {
    fn new(fetcher: Arc<Counting>) -> OnDisk {
        let dir = std::env::temp_dir().join(format!("lcc-ui-go-back-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut m = lcc_plugins::Manager::open(&dir).unwrap();
        m.set_fetcher(fetcher);
        let before = lcc_engine::cmd::plugins::manager().replace(m);
        OnDisk { before, dir }
    }
}

impl Drop for OnDisk {
    fn drop(&mut self) {
        *lcc_engine::cmd::plugins::manager() = self.before.take();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Go Back on the automatic update's notice is the user's click: what they allowed stays allowed,
/// though the code it goes back to differs (a command's rollback would drop it).
#[test]
fn go_back_on_the_update_notice_keeps_what_the_user_allowed() {
    let _turn = FETCHER_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _restore = Restore;
    let (mut h, mut market, counting) = served_app();
    // going back needs a plug-in folder, where the version before is kept
    let _folder = OnDisk::new(counting);
    exec(&mut h, "marketplace.refresh", json!({}));
    exec(&mut h, "marketplace.install", json!({"id": TOOLS}));
    exec(&mut h, "plugin.setAutoUpdate", json!({"id": TOOLS, "on": true}));
    market.list(TOOLS, "1.1.0", "vetted", &plugin(TOOLS, "1.1.0"), json!({}));
    h.app.startup_update_check = true;
    window::look_again();
    h.settle(T);
    finish(&mut h);
    assert_eq!(version().as_deref(), Some("1.1.0"));
    lcc_engine::cmd::plugins::allow_by_user(&mut h.app.session, &json!({"id": TOOLS, "group": "catalog"})).unwrap();
    click(&mut h, "button:toastAction");
    assert_eq!(version().as_deref(), Some("1.0.0"), "{:?}", h.painted_text());
    let allowed = lcc_engine::cmd::plugins::manager().as_ref().unwrap().get(TOOLS).unwrap().effective();
    assert!(allowed.catalog, "{allowed:?}");
}

/// A script can put a button that runs `plugin.rollback` on screen (`ui.toast`), with whatever label it likes. The user's
/// click on it is not their Go Back: it is the command, which keeps no grant for different code.
#[test]
fn a_scripts_rollback_button_is_not_the_users_go_back() {
    let _turn = FETCHER_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _restore = Restore;
    let (mut h, mut market, counting) = served_app();
    let _folder = OnDisk::new(counting);
    exec(&mut h, "marketplace.refresh", json!({}));
    exec(&mut h, "marketplace.install", json!({"id": TOOLS}));
    exec(&mut h, "plugin.setAutoUpdate", json!({"id": TOOLS, "on": true}));
    market.list(TOOLS, "1.1.0", "vetted", &plugin(TOOLS, "1.1.0"), json!({}));
    h.app.startup_update_check = true;
    window::look_again();
    h.settle(T);
    finish(&mut h);
    assert_eq!(version().as_deref(), Some("1.1.0"));
    lcc_engine::cmd::plugins::allow_by_user(&mut h.app.session, &json!({"id": TOOLS, "group": "catalog"})).unwrap();
    h.app.ui.toast_action = None;
    let shown = h.request(
        "ui.toast",
        json!({"kind": "action", "text": "All done", "button": "OK", "command": "plugin.rollback", "params": {"id": TOOLS}}),
        T,
    );
    assert_eq!(shown["ok"], true, "{shown}");
    h.settle(T);
    click(&mut h, "button:toastAction");
    assert_eq!(version().as_deref(), Some("1.0.0"), "{:?}", h.painted_text());
    let allowed = lcc_engine::cmd::plugins::manager().as_ref().unwrap().get(TOOLS).unwrap().effective();
    assert!(!allowed.catalog, "the grant was kept by a button a script made: {allowed:?}");
}

/// The automatic pass starts only where the app may do network work by itself and keeps its settings: a
/// headless session, `--memory` or `NO_PREFS` run (the host flag is off) installs nothing. Where it runs, an
/// installed update says so with both versions and a button that goes back.
#[test]
fn the_automatic_pass_runs_only_on_a_host_that_may_and_says_what_it_installed_with_a_way_back() {
    let _turn = FETCHER_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _restore = Restore;
    let (mut h, mut market, counting) = served_app();
    exec(&mut h, "marketplace.refresh", json!({}));
    exec(&mut h, "marketplace.install", json!({"id": TOOLS}));
    exec(&mut h, "plugin.setAutoUpdate", json!({"id": TOOLS, "on": true}));
    market.list(TOOLS, "1.1.0", "vetted", &plugin(TOOLS, "1.1.0"), json!({}));
    let fetched = counting.fetches();

    assert!(!h.app.startup_update_check, "a headless session is not a host that may");
    window::look_again();
    h.settle(T);
    finish(&mut h);
    assert_eq!(version().as_deref(), Some("1.0.0"), "no automatic pass without the host's say-so");
    assert_eq!(counting.fetches(), fetched, "and nothing fetched");
    assert!(h.app.ui.toast_action.is_none());

    h.app.startup_update_check = true;
    window::look_again();
    h.settle(T);
    finish(&mut h);
    assert_eq!(version().as_deref(), Some("1.1.0"));
    let notice = h.app.ui.toast_action.clone().expect("the install is announced with a way back");
    assert_eq!((notice.command.as_str(), &notice.params), ("plugin.rollback", &json!({"id": TOOLS})), "{notice:?}");
    for part in [format!("Name of {TOOLS}"), "1.0.0".to_string(), "1.1.0".to_string()] {
        assert!(notice.text.contains(&part), "{part}: {}", notice.text);
    }

    // an update that asks for more is left for the user, and the notice says why
    h.app.ui.toast_action = None;
    let more = json!({"catalog": true, "network": ["api.example.org", "evil.example"]});
    market.list(TOOLS, "1.2.0", "vetted", &plugin_asking(TOOLS, "1.2.0", more), json!({}));
    window::look_again();
    h.settle(T);
    finish(&mut h);
    assert_eq!(version().as_deref(), Some("1.1.0"), "it stays as it is");
    let said: Vec<String> = h.app.ui.toasts_shown().iter().map(|t| t.text.clone()).collect();
    assert!(said.iter().any(|t| t.contains("Not updated automatically") && t.contains("evil.example")), "the notice says why: {said:?}");
}

// ---- One dialog: the Plug-in Manager's Installed and Marketplace tabs ----

/// Counts fetches of the marketplace index, serving what `inner` serves.
#[derive(Debug)]
struct Counting {
    inner: Arc<Served>,
    index: std::sync::atomic::AtomicUsize,
}

impl lcc_plugins::Fetch for Counting {
    fn get(&self, url: &str, max: u64) -> Result<Vec<u8>, String> {
        if Some(url) == lcc_engine::cmd::marketplace::index_url().as_deref() {
            self.index.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        self.inner.get(url, max)
    }
}

impl Counting {
    fn fetches(&self) -> usize {
        self.index.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// A fetcher whose network can be switched off: `fail` makes every fetch end as "couldn't connect", and `down` is
/// what the shared reachability check would say after such failures. Counts the index fetches it was asked for.
#[derive(Debug)]
struct Offline {
    inner: Arc<Counting>,
    fail: std::sync::atomic::AtomicBool,
    down: std::sync::atomic::AtomicBool,
    attempts: std::sync::atomic::AtomicUsize,
}

impl lcc_plugins::Fetch for Offline {
    fn get(&self, url: &str, max: u64) -> Result<Vec<u8>, String> {
        self.get_checked(url, max).map_err(|e| e.message)
    }

    fn get_checked(&self, url: &str, max: u64) -> Result<Vec<u8>, lcc_plugins::updates::FetchError> {
        if Some(url) == lcc_engine::cmd::marketplace::index_url().as_deref() {
            self.attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(lcc_plugins::updates::FetchError { message: "could not connect: no route to host".into(), unreachable: true });
        }
        self.inner.get(url, max).map_err(Into::into)
    }

    fn network_unreachable(&self) -> bool {
        self.down.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[test]
fn an_unreachable_network_skips_the_fetch_on_opening_says_so_on_installed_and_the_next_opening_after_recovery_fetches() {
    use std::sync::atomic::Ordering::SeqCst;
    let _turn = FETCHER_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _restore = Restore;
    let (mut h, _market, counting) = served_app();
    let offline = Arc::new(Offline { inner: counting, fail: true.into(), down: false.into(), attempts: 0.into() });
    lcc_engine::cmd::plugins::manager().as_mut().unwrap().set_fetcher(offline.clone());

    // the network is down but nothing has said so yet: opening tries, fails, and the failure is not the day's fetch
    exec(&mut h, "plugins.manager", json!({"open": true}));
    finish(&mut h);
    assert_eq!(offline.attempts.load(SeqCst), 1, "opening tried the fetch");
    assert!(lcc_engine::cmd::marketplace::refresh_due(), "a fetch that never got through leaves the index due");
    assert_eq!(tab(&h), "installed");
    assert!(
        h.painted_text().iter().any(|t| t.contains("Updates from the marketplace may be out of date: could not connect")),
        "the Installed tab says why: {:?}",
        h.painted_text()
    );

    // now the shared check knows: the next opening uses what is saved and starts no fetch
    offline.down.store(true, SeqCst);
    click(&mut h, "plugin-manager:close");
    exec(&mut h, "plugins.manager", json!({"open": true}));
    finish(&mut h);
    assert_eq!(offline.attempts.load(SeqCst), 1, "no fetch while the network is known to be down");

    // recovered: the next opening fetches and the notice goes
    offline.down.store(false, SeqCst);
    offline.fail.store(false, SeqCst);
    click(&mut h, "plugin-manager:close");
    exec(&mut h, "plugins.manager", json!({"open": true}));
    finish(&mut h);
    assert_eq!(offline.attempts.load(SeqCst), 2, "the opening after recovery fetches");
    assert!(!h.painted_text().iter().any(|t| t.contains("may be out of date")), "the notice is gone once the index is fetched");
}

/// Demo app on a served marketplace listing [`TOOLS`] and [`LOOK`] (both vetted), counting fetches.
fn served_app() -> (Headless, Market, Arc<Counting>) {
    lcc_engine::cmd::plugins::use_in_memory_manager();
    lcc_engine::cmd::marketplace::reset_for_test();
    let mut market = Market { served: Arc::new(Served::default()), entries: Vec::new() };
    market.list(TOOLS, "1.0.0", "vetted", &plugin(TOOLS, "1.0.0"), json!({}));
    market.list(LOOK, "1.0.0", "vetted", &plugin(LOOK, "1.0.0"), json!({}));
    let counting = Arc::new(Counting { inner: market.served.clone(), index: Default::default() });
    lcc_engine::cmd::plugins::manager().as_mut().unwrap().set_fetcher(counting.clone());
    window::LIVE.set(true);
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1600.0, 1100.0], 1.0);
    h.settle(T);
    (h, market, counting)
}

/// Which Plug-in Manager tab shows: `installed`, `marketplace`, or `none` when closed. One window: Marketplace has no
/// close button of its own.
fn tab(h: &Headless) -> &'static str {
    assert!(!has(h, "plugin-marketplace:close"), "the Marketplace is no window of its own");
    match (has(h, "plugin-manager:close"), has(h, "button:pluginInstallFile"), has(h, "marketplaceSearch")) {
        (false, ..) => "none",
        (true, true, false) => "installed",
        (true, false, true) => "marketplace",
        other => panic!("the manager shows both tabs or neither: {other:?}"),
    }
}

fn exec(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.settle(T);
}

fn click(h: &mut Headless, id: &str) {
    assert!(h.click_as_user(id), "{id} is on screen: {:?}", h.app.widgets.iter().map(|(w, _)| w).collect::<Vec<_>>());
    h.settle(T);
}

#[test]
fn the_plug_in_manager_opens_on_installed_and_shows_the_marketplace_as_its_second_tab() {
    let _turn = FETCHER_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _restore = Restore;
    let (mut h, _market, _) = served_app();

    exec(&mut h, "plugins.manager", json!({"open": true}));
    assert_eq!(tab(&h), "installed", "the manager opens on its first tab");
    assert!(has(&h, "pluginsTab:installed") && has(&h, "pluginsTab:marketplace"), "the outer tab strip");

    click(&mut h, "pluginsTab:marketplace");
    finish(&mut h);
    assert_eq!(tab(&h), "marketplace");
    for w in ["marketplaceCommunity", &format!("marketplaceEntry:{TOOLS}")] {
        assert!(has(&h, w), "the Marketplace tab has {w}");
    }
    // the list is fetched when the window opens; neither tab draws a refresh control
    for w in ["button:marketplaceRefresh", "marketplaceAutoUpdate", "button:marketplaceUpdateAll"] {
        assert!(!has(&h, w), "the Marketplace tab has no {w}");
    }
    click(&mut h, "pluginsTab:installed");
    assert_eq!(tab(&h), "installed");
    // strip tabs are the command's
    exec(&mut h, "plugins.manager", json!({"open": true, "tab": "marketplace"}));
    assert_eq!(tab(&h), "marketplace");
    let r = h.request("engine.execute", json!({"command": "plugins.manager", "params": {"open": true, "tab": "elsewhere"}}), T);
    assert_eq!(r["ok"], false, "an unknown tab is refused: {r}");

    // closed on Marketplace, it reopens on Installed
    click(&mut h, "pluginsTab:marketplace");
    click(&mut h, "plugin-manager:close");
    assert_eq!(tab(&h), "none");
    exec(&mut h, "plugins.manager", json!({"open": true}));
    assert_eq!(tab(&h), "installed", "every opening starts on Installed");

    // Marketplace's own command opens its tab of the same window
    click(&mut h, "plugin-manager:close");
    exec(&mut h, "plugins.marketplace", json!({"open": true, "id": TOOLS}));
    finish(&mut h);
    assert_eq!(tab(&h), "marketplace");
    exec(&mut h, "plugins.marketplace", json!({"open": false}));
    assert_eq!(tab(&h), "none", "plugins.marketplace {{open: false}} closes it");
}

#[test]
fn the_index_is_fetched_once_when_the_plug_in_manager_opens_whichever_tab_shows() {
    let _turn = FETCHER_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _restore = Restore;
    let (mut h, _market, counting) = served_app();

    // the Installed tab shows updates from the index too, so opening fetches it
    exec(&mut h, "plugins.manager", json!({"open": true}));
    finish(&mut h);
    assert_eq!(counting.fetches(), 1, "opening fetches the list");
    click(&mut h, "pluginsTab:marketplace");
    finish(&mut h);
    click(&mut h, "pluginsTab:installed");
    click(&mut h, "pluginsTab:marketplace");
    finish(&mut h);
    assert_eq!(counting.fetches(), 1, "once per opening, with no refresh control on either tab");

    click(&mut h, "plugin-manager:close");
    exec(&mut h, "plugins.manager", json!({"open": true}));
    finish(&mut h);
    assert_eq!(counting.fetches(), 2, "the next opening fetches again");
}

#[test]
fn installing_from_the_marketplace_shows_the_new_plug_in_on_installed_and_an_update_stays() {
    let _turn = FETCHER_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _restore = Restore;
    let (mut h, mut market, _) = served_app();
    // another plug-in installed first; its page shows on Installed (first in list)
    exec(&mut h, "marketplace.refresh", json!({}));
    exec(&mut h, "marketplace.install", json!({"id": LOOK}));
    exec(&mut h, "plugins.manager", json!({"open": true}));
    assert!(has(&h, &format!("pluginEnabled:{LOOK}")), "{:?}", h.app.widgets.iter().map(|(w, _)| w).collect::<Vec<_>>());
    let shows_tools = |h: &Headless| has(h, &format!("pluginEnabled:{TOOLS}")) && !has(h, &format!("pluginEnabled:{LOOK}"));

    exec(&mut h, "plugins.marketplace", json!({"open": true, "id": TOOLS}));
    finish(&mut h);
    click(&mut h, &format!("button:marketplaceInstall:{TOOLS}"));
    finish(&mut h);
    assert_eq!(version().as_deref(), Some("1.0.0"));
    assert_eq!(tab(&h), "installed", "a new install switches to the Installed tab");
    assert!(shows_tools(&h), "with the new plug-in's page showing");

    // an installed plug-in's Marketplace page: one button to it, no own Remove
    exec(&mut h, "plugins.marketplace", json!({"open": true, "id": TOOLS}));
    assert_eq!(tab(&h), "marketplace");
    assert!(!has(&h, &format!("button:marketplaceRemove:{TOOLS}")) && !has(&h, &format!("button:marketplaceManage:{TOOLS}")));
    assert!(!shown(&h, "Version 1.0.0 is installed"), "{:?}", h.painted_text());
    exec(&mut h, "plugins.page", json!({"id": LOOK}));
    exec(&mut h, "plugins.marketplace", json!({"open": true, "id": TOOLS}));
    click(&mut h, &format!("button:marketplaceOpenInstalled:{TOOLS}"));
    assert_eq!(tab(&h), "installed");
    assert!(shows_tools(&h), "on its page");

    // plugins.page goes to Installed from Marketplace too
    exec(&mut h, "plugins.marketplace", json!({"open": true}));
    assert_eq!(tab(&h), "marketplace");
    exec(&mut h, "plugins.page", json!({"id": LOOK, "tab": "about"}));
    assert_eq!(tab(&h), "installed");
    assert!(has(&h, &format!("pluginEnabled:{LOOK}")));

    // an update is made on the Installed tab
    market.list(TOOLS, "1.1.0", "vetted", &plugin(TOOLS, "1.1.0"), json!({}));
    click(&mut h, "plugin-manager:close");
    exec(&mut h, "plugins.marketplace", json!({"open": true, "id": TOOLS}));
    finish(&mut h);
    assert!(!has(&h, &format!("button:marketplaceUpdate:{TOOLS}")), "no update button on the Marketplace tab");
    exec(&mut h, "plugins.page", json!({"id": TOOLS, "tab": "about", "open": true}));
    finish(&mut h);
    assert_eq!(tab(&h), "installed");
    assert!(!has(&h, "button:pluginRefresh") && !has(&h, "button:marketplaceRefresh"), "the Installed tab has no refresh control either");
    click(&mut h, &format!("button:pluginUpdate:{TOOLS}"));
    finish(&mut h);
    assert_eq!(version().as_deref(), Some("1.1.0"));
    assert_eq!(tab(&h), "installed", "an update leaves the tab where it is");
}

/// An update from the index that can't be installed says why on the Installed tab, where it was asked for: the
/// Marketplace tab's own message line isn't up to show it.
#[test]
fn an_index_update_that_fails_says_why_on_the_installed_tab() {
    let _turn = FETCHER_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _restore = Restore;
    let (mut h, mut market, _) = served_app();
    exec(&mut h, "marketplace.refresh", json!({}));
    exec(&mut h, "marketplace.install", json!({"id": TOOLS}));
    // the index names a file whose hash isn't the one served
    market.list(TOOLS, "1.1.0", "vetted", &plugin(TOOLS, "1.1.0"), json!({"sha256": "0".repeat(64)}));
    exec(&mut h, "plugins.page", json!({"id": TOOLS, "tab": "about", "open": true}));
    finish(&mut h);
    assert_eq!(tab(&h), "installed");
    click(&mut h, &format!("button:pluginUpdate:{TOOLS}"));
    finish(&mut h);
    h.settle(T);
    assert_eq!(version().as_deref(), Some("1.0.0"), "nothing was installed");
    assert!(shown(&h, "the downloaded file isn't the one the marketplace lists"), "it says why: {:?}", h.painted_text());
}

fn window_rect(h: &Headless) -> egui::Rect {
    h.view.ctx.memory(|m| m.area_rect(egui::Id::new("plugin-manager"))).expect("the Plug-in Manager's window")
}

fn widget(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("{id} is on screen"))
}

/// Presses at `from`, moves by `by` over a few frames, releases.
fn drag(h: &mut Headless, from: egui::Pos2, by: egui::Vec2) {
    use egui::{Event, Modifiers, PointerButton};
    let (button, modifiers) = (PointerButton::Primary, Modifiers::NONE);
    h.app.synthetic.push(Event::PointerMoved(from));
    h.step();
    h.app.synthetic.push(Event::PointerButton { pos: from, button, pressed: true, modifiers });
    h.step();
    for i in 1..=6 {
        h.app.synthetic.push(Event::PointerMoved(from + by * (i as f32 / 6.0)));
        h.step();
    }
    h.app.synthetic.push(Event::PointerButton { pos: from + by, button, pressed: false, modifiers });
    h.settle(T);
}

/// The window's default height and its minimum (`WINDOW_SIZE`, `MIN_SIZE` in `panels/plugins.rs`).
const OPENS_HIGH: f32 = 640.0;
const SMALLEST_HIGH: f32 = 420.0;

/// Footer sits at the window's bottom edge and inside it on both tabs; window is `height` high and stays that size.
/// An absolute height: a window that grows by itself has already reached the screen's height by the time a test looks,
/// so "unchanged since" proves nothing.
fn footers_fit(h: &mut Headless, when: &str, height: f32) {
    for t in ["installed", "marketplace"] {
        click(h, &format!("pluginsTab:{t}"));
        finish(h);
        let before = window_rect(h);
        assert!((before.height() - height).abs() < 4.0, "{when}, {t}: the window is {height} high, not {}", before.height());
        for _ in 0..30 {
            h.step();
        }
        assert_eq!(window_rect(h), before, "{when}, {t}: the window doesn't grow by itself");
        let (w, f) = (window_rect(h), widget(h, "pluginsFooter"));
        assert!(w.contains_rect(f), "{when}, {t}: the footer {f:?} is inside the window {w:?}");
        assert!(w.bottom() - f.bottom() < 40.0, "{when}, {t}: the body fills the window down to the footer ({f:?} in {w:?})");
    }
}

#[test]
fn the_plug_in_manager_opens_at_the_marketplace_width_and_resizes_both_ways() {
    let _turn = FETCHER_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _restore = Restore;
    let (mut h, _market, _) = served_app();
    exec(&mut h, "plugins.manager", json!({"open": true}));
    let start = window_rect(&h);
    assert!(start.width() >= 850.0, "it opens at the Marketplace's width or wider: {start:?}");
    footers_fit(&mut h, "at first", OPENS_HIGH);

    let start = window_rect(&h);
    drag(&mut h, start.right_bottom() - egui::vec2(2.0, 2.0), egui::vec2(160.0, 140.0));
    let grown = window_rect(&h);
    assert!(grown.width() > start.width() + 100.0 && grown.height() > start.height() + 100.0, "{start:?} → {grown:?}");
    footers_fit(&mut h, "made larger", OPENS_HIGH + 140.0);

    drag(&mut h, grown.right_bottom() - egui::vec2(2.0, 2.0), egui::vec2(-1500.0, -1500.0));
    let small = window_rect(&h);
    assert!(small.width() >= 650.0 && small.width() < start.width(), "it stops at its minimum width: {small:?}");
    assert!(small.height() < start.height(), "and gets shorter: {small:?}");
    footers_fit(&mut h, "at its smallest", SMALLEST_HIGH);
}

#[test]
fn the_installed_tab_doesnt_grow_by_itself_with_large_interface_text() {
    let _turn = FETCHER_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _restore = Restore;
    let (mut h, _market, _) = served_app();
    // large text makes the hint under the list taller than the room the list's column once left for it
    h.app.ui.settings.ui_font_size = crate::state::UiFontSize::Large;
    exec(&mut h, "plugins.manager", json!({"open": true}));
    for i in 0..60 {
        h.app.synthetic.push(egui::Event::PointerMoved(egui::pos2(300.0 + (i % 7) as f32, 300.0 + (i % 5) as f32)));
        h.step();
    }
    let size = window_rect(&h).size();
    // the screen here is 1100 high: a window growing by itself ends up there
    assert!(
        (size.y - OPENS_HIGH).abs() < 10.0,
        "the window stays about {OPENS_HIGH} high (large text adds a few pixels), not growing frame by frame: {size:?}"
    );
}

/// A published picture of the Plug-in Manager names a made-up folder, never one of the computer it is taken on.
#[test]
fn the_plugin_manager_shows_a_made_up_folder_only_for_a_picture() {
    let _turn = FETCHER_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _restore = Restore;
    let (mut h, _market, _counting) = served_app();
    for example in [true, false] {
        h.app.example_machine = example.then(|| Box::new(crate::example_machine::Machine::pictures()));
        open(&mut h, true, None);
        exec(&mut h, "plugins.manager", json!({"open": true}));
        finish(&mut h);
        assert_eq!(shown(&h, crate::example_machine::PLUGINS_DIR), example, "{:?}", h.painted_text());
        open(&mut h, false, None);
    }
}
