//! The plug-in marketplace's commands: the index is fetched and listed by tier, platform and
//! search; an entry installs and updates through `plugin.install`'s path only when the file is
//! the one listed; the automatic pass installs only what asks for nothing new.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::Session;
use crate::cmd::marketplace;
use crate::cmd::plugins::tests::turn;
use crate::tests_plugin_installs::{Served, listed, signed, stamped_file};

/// The marketplace as the tests see it: a manager in memory whose fetcher serves from a map, an
/// empty store, and an index the test rewrites. Everything goes back as it was on drop.
struct Market {
    served: Arc<Served>,
    entries: Vec<Value>,
    was: Option<lcc_plugins::Manager>,
    ids: Vec<String>,
}

impl Market {
    fn new() -> Market {
        let served = Arc::new(Served::default());
        let mut m = lcc_plugins::Manager::in_memory();
        m.set_fetcher(served.clone());
        let was = crate::cmd::plugins::manager().replace(m);
        marketplace::reset_for_test();
        Market { served, entries: Vec::new(), was, ids: Vec::new() }
    }

    /// Lists `bytes` as entry `id` at `version` (replacing an earlier entry of that id), served
    /// from a release link; `more` overrides fields.
    fn list(&mut self, id: &str, version: &str, kind: &str, tier: &str, bytes: &[u8], more: Value) -> String {
        let url = format!("https://releases.test/{id}/{version}/module.wasm");
        self.served.0.lock().unwrap().insert(url.clone(), bytes.to_vec());
        let mut e = json!({"id": id, "name": format!("Name of {id}"), "version": version, "kind": kind, "tier": tier, "url": url,
            "sha256": lcc_plugins::marketplace::sha256_hex(bytes), "size": bytes.len(), "summary": "Does a thing", "author": "Ann",
            "platforms": ["macos", "windows", "linux", "android"]});
        for (k, v) in more.as_object().into_iter().flatten() {
            e[k] = v.clone();
        }
        self.entries.retain(|o| o["id"] != id);
        self.entries.push(e);
        if !self.ids.iter().any(|i| i == id) {
            self.ids.push(id.to_string());
        }
        self.publish();
        url
    }

    fn publish(&self) {
        let index = json!({"format": 1, "generated": "2026-11-23T04:17:09Z", "source": "https://market.test", "plugins": self.entries});
        self.served.0.lock().unwrap().insert(marketplace::index_url().unwrap(), index.to_string().into_bytes());
    }
}

impl Drop for Market {
    fn drop(&mut self) {
        for id in &self.ids {
            crate::filter_plugins::registry().remove(id);
        }
        *crate::cmd::plugins::manager() = self.was.take();
        marketplace::reset_for_test();
    }
}

/// A stamped plug-in module `id` at `version` asking for `permissions`.
fn plugin(id: &str, version: &str, permissions: Value) -> Vec<u8> {
    let m = json!({"id": id, "name": format!("Name of {id}"), "version": version, "permissions": permissions});
    std::fs::read(stamped_file(&format!("market-{id}-{version}"), Some(&m), &m).path()).unwrap()
}

fn filter(id: &str, version: &str) -> Vec<u8> {
    let manifest = format!(r#"{{"id":"{id}","name":"Filter {id}","version":"{version}","kind":"filter","params":{{}}}}"#);
    crate::tests_plugin_filters::module(&manifest, None)
}

fn entry<'a>(l: &'a Value, id: &str) -> Option<&'a Value> {
    l["entries"].as_array().unwrap().iter().find(|e| e["id"] == id)
}

fn ids(l: &Value) -> Vec<&str> {
    l["entries"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap()).collect()
}

#[test]
fn the_index_is_listed_by_tier_search_and_platform() {
    let _turn = turn();
    let mut s = Session::with_demo();
    let mut m = Market::new();
    assert_eq!(s.execute("marketplace.list", &json!({})).unwrap()["fetchedAt"], Value::Null, "nothing is fetched until asked");
    m.list(
        "test.market.vetted",
        "1.0.0",
        "plugin",
        "vetted",
        &plugin("test.market.vetted", "1.0.0", json!({"catalog": true})),
        json!({"permissions": ["catalog"], "review": {"by": "bob", "date": "2026-11-01"}, "tags": ["gps"]}),
    );
    m.list("test.market.look", "0.3", "filter", "community", &filter("test.market.look", "0.3"), json!({"summary": "A film look"}));
    m.list(
        "test.market.elsewhere",
        "1.0.0",
        "plugin",
        "community",
        &plugin("test.market.elsewhere", "1.0.0", json!({})),
        json!({"platforms": ["web"]}),
    );
    m.list(
        "test.market.future",
        "1.0.0",
        "plugin",
        "community",
        &plugin("test.market.future", "1.0.0", json!({})),
        json!({"requires": ["teleport"]}),
    );

    let l = s.execute("marketplace.refresh", &json!({})).unwrap();
    assert_eq!(ids(&l), ["test.market.vetted"], "community entries are hidden until asked for: {l}");
    assert_eq!(
        (&l["hiddenCommunity"], &l["total"], &l["community"], &l["source"]),
        (&json!(3), &json!(4), &json!(false), &json!("https://market.test"))
    );
    let v = entry(&l, "test.market.vetted").unwrap();
    assert_eq!((&v["tier"], &v["reviewedBy"], &v["installed"], &v["installable"]), (&json!("vetted"), &json!("bob"), &Value::Null, &json!(true)));

    assert_eq!(s.execute("marketplace.list", &json!({"community": true})).unwrap()["entries"].as_array().unwrap().len(), 4);
    s.execute("marketplace.setCommunity", &json!({"on": true})).unwrap();
    let all = s.execute("marketplace.list", &json!({})).unwrap();
    assert_eq!((all["entries"].as_array().unwrap().len(), &all["hiddenCommunity"]), (4, &json!(0)));
    assert_eq!(ids(&s.execute("marketplace.list", &json!({"query": "FILM look"})).unwrap()), ["test.market.look"]);
    assert_eq!(ids(&s.execute("marketplace.list", &json!({"query": "gps"})).unwrap()), ["test.market.vetted"]);
    assert!(ids(&s.execute("marketplace.list", &json!({"query": "nothing-has-this"})).unwrap()).is_empty());

    // where it can't be installed, it says so and installs nothing
    let elsewhere = entry(&all, "test.market.elsewhere").unwrap();
    assert_eq!((&elsewhere["supported"], &elsewhere["installable"]), (&json!(false), &json!(false)));
    let e = s.execute("marketplace.install", &json!({"id": "test.market.elsewhere"})).unwrap_err().to_string();
    assert!(e.contains("isn't available on this system"), "{e}");
    let future = entry(&all, "test.market.future").unwrap();
    assert_eq!((&future["missing"], &future["installable"]), (&json!(["teleport"]), &json!(false)));
    assert!(s.execute("marketplace.install", &json!({"id": "test.market.future"})).unwrap_err().to_string().contains("teleport"));
    assert!(s.execute("marketplace.install", &json!({"id": "test.market.unlisted"})).unwrap_err().to_string().contains("doesn't list"));

    // a fetch that fails keeps the last good list and says why
    m.served.0.lock().unwrap().insert(marketplace::index_url().unwrap(), b"{ not json".to_vec());
    assert!(s.execute("marketplace.refresh", &json!({})).is_err());
    let kept = s.execute("marketplace.list", &json!({})).unwrap();
    assert!(kept["error"].as_str().unwrap().contains("isn't JSON") && kept["entries"].as_array().unwrap().len() == 4, "{kept}");
}

#[test]
fn an_entry_installs_and_updates_only_as_the_file_the_index_names() {
    let _turn = turn();
    let mut s = Session::with_demo();
    let mut m = Market::new();
    let (id, look) = ("test.market.tools", "test.market.film");
    m.list(id, "1.0.0", "plugin", "vetted", &plugin(id, "1.0.0", json!({"catalog": true, "network": ["api.example.org"]})), json!({}));
    m.list(look, "1.9", "filter", "vetted", &filter(look, "1.9"), json!({}));
    s.execute("marketplace.refresh", &json!({})).unwrap();

    let r = s.execute("marketplace.install", &json!({"id": id})).unwrap();
    assert_eq!((&r["installed"], &r["plugin"]["version"], &r["from"]), (&json!(true), &json!("1.0.0"), &Value::Null), "{r}");
    let p = listed(&mut s, id).unwrap();
    assert_eq!(p["granted"], json!(lcc_plugins::Permissions::default()), "installing grants nothing: {p}");
    s.execute("marketplace.install", &json!({"id": look})).unwrap();
    let l = s.execute("marketplace.list", &json!({})).unwrap();
    assert_eq!((&entry(&l, id).unwrap()["installed"], &entry(&l, id).unwrap()["update"], &l["updates"]), (&json!("1.0.0"), &json!(false), &json!(0)));
    assert_eq!(ids(&s.execute("marketplace.list", &json!({"installed": true})).unwrap()).len(), 2);

    // the index moves on: nothing is pinned, the next fetch offers what is newest
    m.list(id, "1.1.0", "plugin", "vetted", &plugin(id, "1.1.0", json!({"catalog": true})), json!({}));
    m.list(look, "1.10", "filter", "vetted", &filter(look, "1.10"), json!({}));
    let l = s.execute("marketplace.refresh", &json!({"updates": true})).unwrap();
    assert_eq!((ids(&l).len(), &l["updates"]), (2, &json!(2)), "{l}");
    let done = s.execute("marketplace.updateAll", &json!({})).unwrap();
    assert_eq!((done["updated"].as_array().unwrap().len(), &done["waiting"]), (2, &json!([])), "{done}");
    assert_eq!(listed(&mut s, id).unwrap()["version"], "1.1.0");
    assert_eq!(listed(&mut s, look).unwrap()["version"], "1.10", "1.10 is above 1.9");
    assert_eq!(s.execute("marketplace.updateAll", &json!({})).unwrap()["updated"], json!([]), "nothing more to install");

    // a file that isn't the one listed is never installed
    let url = m.list(id, "2.0.0", "plugin", "vetted", &plugin(id, "2.0.0", json!({})), json!({}));
    s.execute("marketplace.refresh", &json!({})).unwrap();
    m.served.0.lock().unwrap().insert(url.clone(), plugin(id, "2.0.0", json!({"metadataWrite": true})));
    let e = s.execute("marketplace.install", &json!({"id": id})).unwrap_err().to_string();
    assert!(e.contains("isn't the one the marketplace lists"), "{e}");
    // the hash matches, the file is another version, another plug-in, another kind, or no module
    for (bytes, kind, why) in [
        (plugin(id, "2.0.1", json!({})), "plugin", "not test.market.tools 2.0.0"),
        (plugin("test.market.other", "2.0.0", json!({})), "plugin", "not test.market.tools 2.0.0"),
        (filter(id, "2.0.0"), "plugin", "listed as a plug-in but the file is a pixel filter"),
        (plugin(id, "2.0.0", json!({})), "filter", "listed as a pixel filter but the file is a plug-in"),
        (b"\0asm\x01\0\0\0 not a module".to_vec(), "plugin", ""),
        (Vec::new(), "plugin", ""),
    ] {
        m.list(id, "2.0.0", kind, "vetted", &bytes, json!({}));
        s.execute("marketplace.refresh", &json!({})).unwrap();
        let e = s.execute("marketplace.install", &json!({"id": id})).unwrap_err().to_string();
        assert!(e.contains(why), "{why:?}: {e}");
        assert_eq!(listed(&mut s, id).unwrap()["version"], "1.1.0", "nothing was installed");
    }
    assert!(listed(&mut s, "test.market.other").is_none());
}

#[test]
fn another_signer_over_an_installed_plug_in_asks_first() {
    let _turn = turn();
    let mut s = Session::with_demo();
    let mut m = Market::new();
    let id = "test.market.signed";
    let (v1, fp1) = signed(&plugin(id, "1.0.0", json!({})), 7);
    let (v2, fp2) = signed(&plugin(id, "2.0.0", json!({})), 9);
    m.list(id, "1.0.0", "plugin", "vetted", &v1, json!({"signer": fp1}));
    s.execute("marketplace.refresh", &json!({})).unwrap();
    s.execute("marketplace.install", &json!({"id": id})).unwrap();
    assert_eq!(listed(&mut s, id).unwrap()["signer"], fp1, "the first signed install pins its key");

    m.list(id, "2.0.0", "plugin", "vetted", &v2, json!({"signer": fp2}));
    s.execute("marketplace.refresh", &json!({})).unwrap();
    let asked = s.execute("marketplace.install", &json!({"id": id})).unwrap();
    assert_eq!(
        (&asked["installed"], &asked["needs"], &asked["signer"], &asked["pinned"]),
        (&json!(false), &json!("signer"), &json!(fp2), &json!(fp1)),
        "{asked}"
    );
    assert_eq!(listed(&mut s, id).unwrap()["version"], "1.0.0");
    let waiting = s.execute("marketplace.updateAll", &json!({})).unwrap();
    assert!(waiting["waiting"][0]["why"].as_str().unwrap().contains(&fp2) && waiting["updated"] == json!([]), "{waiting}");
    let done = s.execute("marketplace.install", &json!({"id": id, "acceptSigner": fp2})).unwrap();
    assert_eq!((&done["installed"], &done["from"]), (&json!(true), &json!("1.0.0")), "{done}");
    assert_eq!(listed(&mut s, id).unwrap()["signer"], fp2);

    // a signature that doesn't hold up is never "unsigned"
    let mut broken = signed(&plugin(id, "3.0.0", json!({})), 9).0;
    let last = broken.len() - 1;
    broken[last] ^= 1;
    m.list(id, "3.0.0", "plugin", "vetted", &broken, json!({}));
    s.execute("marketplace.refresh", &json!({})).unwrap();
    assert!(s.execute("marketplace.install", &json!({"id": id, "acceptUnsigned": true})).is_err());
    assert_eq!(listed(&mut s, id).unwrap()["version"], "2.0.0");
}

/// A signed file over a plug-in installed unsigned has no key to be checked against: the automatic
/// pass leaves it for the user rather than pinning the key and keeping what was allowed.
#[test]
fn the_automatic_pass_leaves_a_signed_version_of_an_unsigned_plug_in() {
    let _turn = turn();
    let mut s = Session::with_demo();
    let mut m = Market::new();
    let id = "test.market.nowsigned";
    m.list(id, "1.0.0", "plugin", "vetted", &plugin(id, "1.0.0", json!({})), json!({}));
    s.execute("marketplace.refresh", &json!({})).unwrap();
    s.execute("marketplace.install", &json!({"id": id})).unwrap();
    s.execute("plugin.setAutoUpdate", &json!({"id": id, "on": true})).unwrap();
    let (v2, fp) = signed(&plugin(id, "2.0.0", json!({})), 7);
    m.list(id, "2.0.0", "plugin", "vetted", &v2, json!({"signer": fp}));
    let r = s.execute("marketplace.autoUpdate", &json!({})).unwrap();
    assert_eq!(r["updated"], json!([]), "{r}");
    assert!(r["waiting"][0]["why"].as_str().is_some_and(|w| w.contains("was installed unsigned")), "{r}");
    let now = listed(&mut s, id).unwrap();
    assert_eq!((now["version"].as_str(), now["signer"].clone()), (Some("1.0.0"), Value::Null), "{now}");
    // a command without the yes is asked for it, not answered with a raw error
    let asked = s.execute("marketplace.install", &json!({"id": id})).unwrap();
    assert_eq!(
        (&asked["installed"], &asked["needs"], &asked["signer"], &asked["pinned"]),
        (&json!(false), &json!("signer"), &json!(fp), &Value::Null),
        "{asked}"
    );
    assert!(asked["reason"].as_str().is_some_and(|w| w.contains("was installed unsigned")), "{asked}");
    // the user's own yes pins it
    s.execute("marketplace.install", &json!({"id": id, "acceptSigner": fp})).unwrap();
    assert_eq!(listed(&mut s, id).unwrap()["signer"], fp);
}

#[test]
fn the_automatic_pass_installs_only_what_asks_for_nothing_new() {
    let _turn = turn();
    let mut s = Session::with_demo();
    let mut m = Market::new();
    let (id, look, manual) = ("test.market.auto", "test.market.autolook", "test.market.manual");
    let (v1, fp) = signed(&plugin(id, "1.0.0", json!({"catalog": true})), 7);
    m.list(id, "1.0.0", "plugin", "community", &v1, json!({"signer": fp}));
    m.list(look, "1.0", "filter", "community", &filter(look, "1.0"), json!({}));
    m.list(manual, "1.0.0", "plugin", "vetted", &plugin(manual, "1.0.0", json!({})), json!({}));
    s.execute("marketplace.refresh", &json!({})).unwrap();
    for i in [id, look, manual] {
        s.execute("marketplace.install", &json!({"id": i})).unwrap();
    }
    assert!(!marketplace::auto_update_wanted(), "off by default: the app fetches nothing by itself");
    // one setting per installed plug-in (a pixel filter has none), off until turned on
    s.execute("plugin.setAutoUpdate", &json!({"id": id, "on": true})).unwrap();
    assert!(s.execute("plugin.setAutoUpdate", &json!({"id": look, "on": true})).unwrap_err().to_string().contains("pixel filter"));
    assert!(marketplace::auto_update_wanted());

    // same permissions, same signer: installed unasked; the one never switched on, and the filter, are left alone
    m.list(id, "1.1.0", "plugin", "community", &signed(&plugin(id, "1.1.0", json!({"catalog": true})), 7).0, json!({"signer": fp}));
    m.list(look, "1.1", "filter", "community", &filter(look, "1.1"), json!({}));
    m.list(manual, "1.1.0", "plugin", "vetted", &plugin(manual, "1.1.0", json!({})), json!({}));
    let r = s.execute("marketplace.autoUpdate", &json!({})).unwrap();
    let mut updated: Vec<&str> = r["updated"].as_array().unwrap().iter().map(|u| u["id"].as_str().unwrap()).collect();
    updated.sort_unstable();
    assert_eq!((updated, &r["waiting"]), (vec![id], &json!([])), "{r}");
    assert_eq!(
        (listed(&mut s, manual).unwrap()["version"].clone(), listed(&mut s, look).unwrap()["version"].clone()),
        (json!("1.0.0"), json!("1.0"))
    );
    let l = s.execute("marketplace.list", &json!({"community": true})).unwrap();
    assert_eq!(
        (&entry(&l, id).unwrap()["autoUpdate"], &entry(&l, manual).unwrap()["autoUpdate"], &entry(&l, manual).unwrap()["update"]),
        (&json!(true), &json!(false), &json!(true))
    );
    // Update All takes what the pass left, the filter too
    let r = s.execute("marketplace.updateAll", &json!({})).unwrap();
    let mut updated: Vec<&str> = r["updated"].as_array().unwrap().iter().map(|u| u["id"].as_str().unwrap()).collect();
    updated.sort_unstable();
    assert_eq!(updated, vec![look, manual], "{r}");

    // a version that asks for more waits for the user, once
    m.list(id, "1.2.0", "plugin", "community", &signed(&plugin(id, "1.2.0", json!({"catalog": true, "network": ["evil.example"]})), 7).0, json!({}));
    let r = s.execute("marketplace.autoUpdate", &json!({})).unwrap();
    assert_eq!(r["updated"], json!([]), "{r}");
    assert!(r["waiting"][0]["why"].as_str().unwrap().contains("network evil.example"), "{r}");
    assert_eq!(listed(&mut s, id).unwrap()["version"], "1.1.0");
    let l = s.execute("marketplace.list", &json!({"community": true})).unwrap();
    assert_eq!(entry(&l, id).unwrap()["waiting"]["version"], "1.2.0", "{l}");
    assert_eq!(
        s.execute("marketplace.autoUpdate", &json!({})).unwrap(),
        json!({"updated": [], "waiting": [], "busy": [], "refreshed": true, "refreshError": null}),
        "not tried again"
    );
    // another signer waits too
    m.list(id, "1.3.0", "plugin", "community", &signed(&plugin(id, "1.3.0", json!({"catalog": true})), 9).0, json!({}));
    let r = s.execute("marketplace.autoUpdate", &json!({})).unwrap();
    assert!(r["waiting"][0]["why"].as_str().unwrap().contains("signed by"), "{r}");
    assert_eq!(listed(&mut s, id).unwrap()["version"], "1.1.0");
    // the user's own install goes ahead with their answer, and nothing waits any more
    let fp9 = signed(b"", 9).1;
    s.execute("marketplace.install", &json!({"id": id, "acceptSigner": fp9})).unwrap();
    let l = s.execute("marketplace.list", &json!({"community": true})).unwrap();
    assert_eq!((&entry(&l, id).unwrap()["installed"], &entry(&l, id).unwrap()["waiting"]), (&json!("1.3.0"), &Value::Null));

    // the setting is the plug-in's own: off again, nothing is wanted; the retired global command has no alias
    s.execute("plugin.setAutoUpdate", &json!({"id": id, "on": false})).unwrap();
    assert!(!marketplace::auto_update_wanted());
    assert!(s.execute("plugin.setAutoUpdate", &json!({"id": id})).is_err() && s.execute("marketplace.setCommunity", &json!({"on": "yes"})).is_err());
    assert!(matches!(s.execute("marketplace.setAutoUpdate", &json!({"on": true})), Err(crate::EngineError::UnknownCommand(_))));
    assert!(s.commands().iter().all(|c| c.id != "marketplace.setAutoUpdate"));
}

/// A plug-in installed from the marketplace at 1.0.0 (signed, same key throughout), automatic updates on.
fn auto_plugin(s: &mut Session, m: &mut Market, id: &str) -> String {
    let (v1, fp) = signed(&plugin(id, "1.0.0", json!({})), 7);
    m.list(id, "1.0.0", "plugin", "community", &v1, json!({"signer": fp}));
    s.execute("marketplace.refresh", &json!({})).unwrap();
    s.execute("marketplace.install", &json!({"id": id})).unwrap();
    s.execute("plugin.setAutoUpdate", &json!({"id": id, "on": true})).unwrap();
    fp
}

fn list_version(m: &mut Market, id: &str, version: &str, fp: &str) {
    m.list(id, version, "plugin", "community", &signed(&plugin(id, version, json!({})), 7).0, json!({"signer": fp}));
}

/// An automatic install says so in the plug-in's log and names the version it replaced; going back
/// from it (`plugin.rollback`) is remembered: that version stays on offer to the user but the
/// automatic pass never installs it again, and the next one after it goes in.
#[test]
fn the_automatic_pass_never_reinstalls_a_version_the_user_went_back_from() {
    let _turn = turn();
    let mut s = Session::with_demo();
    let dir = crate::tests_plugin_installs::folder("auto-declined");
    let mut m = Market::new();
    let mut with_folder = lcc_plugins::Manager::open(&dir).unwrap();
    with_folder.set_fetcher(m.served.clone());
    *crate::cmd::plugins::manager() = Some(with_folder);
    let id = "test.market.declined";
    let fp = auto_plugin(&mut s, &mut m, id);

    list_version(&mut m, id, "1.1.0", &fp);
    let r = s.execute("marketplace.autoUpdate", &json!({})).unwrap();
    assert_eq!((&r["updated"][0]["version"], &r["updated"][0]["was"]), (&json!("1.1.0"), &json!("1.0.0")), "{r}");
    let log = s.execute("plugin.log", &json!({"id": id})).unwrap().to_string();
    assert!(log.contains("updated automatically from 1.0.0 to 1.1.0"), "{log}");

    s.execute("plugin.rollback", &json!({"id": id})).unwrap();
    assert_eq!(listed(&mut s, id).unwrap()["version"], "1.0.0");
    let r = s.execute("marketplace.autoUpdate", &json!({})).unwrap();
    assert_eq!((&r["updated"], &r["waiting"], &r["busy"]), (&json!([]), &json!([]), &json!([])), "{r}");
    assert_eq!(listed(&mut s, id).unwrap()["version"], "1.0.0", "the version the user went back from stays off");
    let l = s.execute("marketplace.list", &json!({"community": true})).unwrap();
    assert_eq!(entry(&l, id).unwrap()["update"], true, "it is still on offer to the user: {l}");

    // the record outlives a restart of the manager
    *crate::cmd::plugins::manager() = Some(lcc_plugins::Manager::open(&dir).unwrap());
    crate::cmd::plugins::manager().as_mut().unwrap().set_fetcher(m.served.clone());
    let r = s.execute("marketplace.autoUpdate", &json!({})).unwrap();
    assert_eq!(r["updated"], json!([]), "{r}");
    assert_eq!(listed(&mut s, id).unwrap()["version"], "1.0.0");

    // a later version is not the one declined
    list_version(&mut m, id, "1.2.0", &fp);
    let r = s.execute("marketplace.autoUpdate", &json!({})).unwrap();
    assert_eq!(r["updated"][0]["version"], "1.2.0", "{r}");
}

/// A plug-in with a call running is not updated under it, and is not left "waiting" for another
/// version either: the next pass after the call ends installs it.
#[test]
fn the_automatic_pass_leaves_a_busy_plug_in_for_the_next_pass() {
    let _turn = turn();
    let mut s = Session::with_demo();
    let mut m = Market::new();
    let id = "test.market.busy";
    let fp = auto_plugin(&mut s, &mut m, id);
    crate::cmd::plugins::manager().as_mut().unwrap().set_enabled(id, true).unwrap();
    let held = crate::cmd::plugins::manager().as_mut().unwrap().begin(id, json!({}), Vec::new()).unwrap();

    list_version(&mut m, id, "1.1.0", &fp);
    let r = s.execute("marketplace.autoUpdate", &json!({})).unwrap();
    assert_eq!((&r["updated"], &r["waiting"]), (&json!([]), &json!([])), "{r}");
    assert_eq!(r["busy"][0]["id"], id, "{r}");
    assert_eq!(listed(&mut s, id).unwrap()["version"], "1.0.0");
    let l = s.execute("marketplace.list", &json!({"community": true})).unwrap();
    assert_eq!(entry(&l, id).unwrap()["waiting"], Value::Null, "busy is not a reason to wait for another version: {l}");

    let _ = crate::cmd::plugins::manager().as_mut().unwrap().end(held, None);
    let r = s.execute("marketplace.autoUpdate", &json!({})).unwrap();
    assert_eq!(r["updated"][0]["version"], "1.1.0", "{r}");
}

/// A signed, stamped plug-in `id` at `version` whose manifest names the feed `https://feed.test/<id>.json`,
/// asking for `permissions`.
fn feed_plugin(id: &str, version: &str, permissions: Value) -> Vec<u8> {
    let m = json!({"id": id, "name": format!("Name of {id}"), "version": version, "requires": ["updates"],
        "updateUrl": format!("https://feed.test/{id}.json"), "permissions": permissions});
    signed(&std::fs::read(stamped_file(&format!("market-feed-{id}-{version}"), Some(&m), &m).path()).unwrap(), 7).0
}

/// Serves the feed of plug-in `id` offering `file` as `version`, declaring `declared` permission groups.
fn serve_feed(m: &Market, id: &str, version: &str, file: &[u8], declared: Value) {
    let url = format!("https://feed.test/{id}/{version}.wasm");
    let entry = json!({"id": id, "version": version, "url": url, "sha256": lcc_plugins::marketplace::sha256_hex(file),
        "permissions": declared, "notes": "Better."});
    let mut served = m.served.0.lock().unwrap();
    served.insert(format!("https://feed.test/{id}.json"), json!({"format": 1, "e": entry}).to_string().into_bytes());
    served.insert(url, file.to_vec());
}

fn install_file(s: &mut Session, name: &str, bytes: &[u8]) {
    let file = lcc_testkit::TempFile::new("lcc-engine-market-feed", name);
    std::fs::write(&file, bytes).unwrap();
    s.execute("plugin.install", &json!({"path": file.path()})).unwrap();
}

/// an installed plug-in's update comes from its own feed when it has one (the
/// feed's offer, not the index's version), else from the index; one the index doesn't list keeps
/// its feed. `plugin.list`, `marketplace.list` and `marketplace.updateAll` all see the same three.
#[test]
fn an_update_comes_from_the_feed_when_the_plugin_has_one_else_the_index() {
    let _turn = turn();
    let mut s = Session::with_demo();
    let mut m = Market::new();
    let (both, idx, solo) = ("test.market.both", "test.market.idxonly", "test.market.feedonly");
    install_file(&mut s, "both.wasm", &feed_plugin(both, "1.0.0", json!({"catalog": true})));
    install_file(&mut s, "solo.wasm", &feed_plugin(solo, "1.0.0", json!({"catalog": true})));
    m.list(idx, "1.0.0", "plugin", "vetted", &plugin(idx, "1.0.0", json!({})), json!({}));
    s.execute("marketplace.refresh", &json!({})).unwrap();
    s.execute("marketplace.install", &json!({"id": idx})).unwrap();
    // the index lists `both` at 1.5.0 and `idx` at 1.1.0; the feeds offer `both` and `solo` 2.0.0
    m.list(both, "1.5.0", "plugin", "vetted", &feed_plugin(both, "1.5.0", json!({"catalog": true})), json!({}));
    m.list(idx, "1.1.0", "plugin", "vetted", &plugin(idx, "1.1.0", json!({})), json!({}));
    for id in [both, solo] {
        serve_feed(&m, id, "2.0.0", &feed_plugin(id, "2.0.0", json!({"catalog": true})), json!(["catalog"]));
    }
    s.execute("marketplace.refresh", &json!({})).unwrap();
    // before any feed was checked, the index's newer version is not offered over `both`'s feed
    assert_eq!(marketplace::update_candidates(false), vec![(idx.to_string(), marketplace::Source::Index)]);
    crate::cmd::plugins::check_updates(None, true).unwrap();
    let mut found = marketplace::update_candidates(false);
    found.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        found,
        vec![
            (both.to_string(), marketplace::Source::Feed),
            (solo.to_string(), marketplace::Source::Feed),
            (idx.to_string(), marketplace::Source::Index)
        ]
    );
    // the Installed tab and an agent read one source
    let plugins = s.execute("plugin.list", &json!({})).unwrap();
    let up = |id: &str| plugins["plugins"].as_array().unwrap().iter().find(|p| p["id"] == id).unwrap()["updates"].clone();
    assert_eq!((up(both)["source"].clone(), up(both)["offer"]["version"].clone()), (json!("feed"), json!("2.0.0")), "{}", up(both));
    assert_eq!((up(idx)["source"].clone(), up(idx)["offer"]["version"].clone()), (json!("index"), json!("1.1.0")), "{}", up(idx));
    assert_eq!(up(solo)["source"], json!("feed"));
    let l = s.execute("marketplace.list", &json!({})).unwrap();
    assert_eq!((&entry(&l, both).unwrap()["update"], &entry(&l, both).unwrap()["updateSource"]), (&json!(true), &json!("feed")));
    assert_eq!(entry(&l, idx).unwrap()["updateSource"], json!("index"));
    assert_eq!(l["feedOnly"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap()).collect::<Vec<_>>(), vec![solo], "{l}");
    assert_eq!(l["updates"], json!(3), "feed-only counts too: {l}");
    let only = s.execute("marketplace.list", &json!({"updates": true})).unwrap();
    assert_eq!(ids(&only), vec![both, idx], "{only}");
    // Update All installs each from its own source: the feed's 2.0.0, not the index's 1.5.0
    let r = s.execute("marketplace.updateAll", &json!({})).unwrap();
    assert_eq!(r["waiting"], json!([]), "{r}");
    assert_eq!(listed(&mut s, both).unwrap()["version"], "2.0.0");
    assert_eq!(listed(&mut s, solo).unwrap()["version"], "2.0.0");
    assert_eq!(listed(&mut s, idx).unwrap()["version"], "1.1.0");
    assert!(marketplace::update_candidates(false).is_empty());
    for id in [both, solo, idx] {
        s.execute("plugin.uninstall", &json!({"id": id})).unwrap();
    }
}

/// the automatic pass installs a feed update only for a plug-in whose own box is on
/// and only when the file asks for nothing new; one left for the user says why, once.
#[test]
fn the_automatic_pass_covers_feed_plugins_too() {
    let _turn = turn();
    let mut s = Session::with_demo();
    let m = Market::new();
    let (on, off) = ("test.market.feedauto", "test.market.feedmanual");
    for id in [on, off] {
        install_file(&mut s, &format!("{id}.wasm"), &feed_plugin(id, "1.0.0", json!({"catalog": true})));
        serve_feed(&m, id, "1.1.0", &feed_plugin(id, "1.1.0", json!({"catalog": true})), json!(["catalog"]));
    }
    m.publish();
    s.execute("plugin.setAutoUpdate", &json!({"id": on, "on": true})).unwrap();
    assert!(marketplace::auto_update_wanted());
    let r = s.execute("marketplace.autoUpdate", &json!({})).unwrap();
    assert_eq!(r["updated"].as_array().unwrap().iter().map(|u| u["id"].as_str().unwrap()).collect::<Vec<_>>(), vec![on], "{r}");
    assert_eq!((listed(&mut s, on).unwrap()["version"].clone(), listed(&mut s, off).unwrap()["version"].clone()), (json!("1.1.0"), json!("1.0.0")));
    // a version asking for more waits for the user, and isn't tried again
    serve_feed(&m, on, "1.2.0", &feed_plugin(on, "1.2.0", json!({"catalog": true, "metadataWrite": true})), json!(["catalog", "metadataWrite"]));
    crate::cmd::plugins::check_updates(Some(on), false).unwrap();
    let r = s.execute("marketplace.autoUpdate", &json!({})).unwrap();
    assert_eq!(r["updated"], json!([]), "{r}");
    assert!(r["waiting"][0]["why"].as_str().unwrap().contains("asks for more"), "{r}");
    assert_eq!(listed(&mut s, on).unwrap()["version"], "1.1.0");
    let waiting = listed(&mut s, on).unwrap()["updates"]["waiting"].clone();
    assert_eq!(waiting["version"], "1.2.0", "the Installed tab's page reads it: {waiting}");
    assert_eq!(s.execute("marketplace.autoUpdate", &json!({})).unwrap()["waiting"], json!([]), "not tried again");
    for id in [on, off] {
        s.execute("plugin.uninstall", &json!({"id": id})).unwrap();
    }
}

/// A fetcher that never gets through, or answers badly.
#[derive(Debug)]
struct Down {
    unreachable: bool,
}

impl lcc_plugins::Fetch for Down {
    fn get(&self, url: &str, _: u64) -> Result<Vec<u8>, String> {
        Err(format!("{url}: no answer"))
    }

    fn get_checked(&self, url: &str, max: u64) -> Result<Vec<u8>, lcc_plugins::updates::FetchError> {
        self.get(url, max).map_err(|message| lcc_plugins::updates::FetchError { message, unreachable: self.unreachable })
    }
}

/// a fetch that never reached the host isn't the day's fetch (the next opportunity tries again), while a
/// host that answered badly is; a fetch the user cancelled is neither, and leaves the index as it was.
#[test]
fn a_fetch_that_never_got_through_leaves_the_index_due_and_a_bad_answer_does_not() {
    let _turn = turn();
    let m = Market::new();
    let served = m.served.clone();
    assert!(marketplace::refresh_due());
    let mut manager = crate::cmd::plugins::manager();
    manager.as_mut().unwrap().set_fetcher(Arc::new(Down { unreachable: true }));
    drop(manager);
    let e = marketplace::refresh().unwrap_err();
    assert!(e.contains("no answer"), "{e}");
    assert!(marketplace::refresh_due() && marketplace::last_fetch_offline(), "no network: due again at the next opportunity, not every half hour");
    assert!(marketplace::index_notice().is_some_and(|n| n.contains("no answer")), "the Installed tab can say why");
    crate::cmd::plugins::manager().as_mut().unwrap().set_fetcher(Arc::new(Down { unreachable: false }));
    marketplace::refresh().unwrap_err();
    assert!(!marketplace::refresh_due(), "a host that answered badly: that was the day's fetch");

    // cancelled: nothing recorded, the saved index (here none) is not replaced by an error
    marketplace::reset_for_test();
    crate::cmd::plugins::manager().as_mut().unwrap().set_fetcher(served);
    m.publish();
    let cancelled = std::sync::atomic::AtomicBool::new(true);
    assert!(marketplace::refresh_until(&cancelled).unwrap_err().contains("cancelled"));
    assert!(marketplace::refresh_due() && marketplace::index_notice().is_none(), "a cancelled fetch records nothing");
}

/// the automatic pass installs the index's updates only from an index it fetched in this pass; with a failed fetch the
/// feeds are still checked and updated.
#[test]
fn the_automatic_pass_after_a_failed_fetch_still_updates_from_feeds_but_not_from_the_saved_index() {
    let _turn = turn();
    let mut s = Session::with_demo();
    let mut m = Market::new();
    let (idx, feed) = ("test.market.autoindex", "test.market.autofeed");
    m.list(idx, "1.0.0", "plugin", "vetted", &plugin(idx, "1.0.0", json!({})), json!({}));
    s.execute("marketplace.refresh", &json!({})).unwrap();
    s.execute("marketplace.install", &json!({"id": idx})).unwrap();
    install_file(&mut s, &format!("{feed}.wasm"), &feed_plugin(feed, "1.0.0", json!({})));
    for id in [idx, feed] {
        s.execute("plugin.setAutoUpdate", &json!({"id": id, "on": true})).unwrap();
    }
    // the index now lists 1.1.0 (and is saved), then its host goes down while the feed has 1.1.0 too
    m.list(idx, "1.1.0", "plugin", "vetted", &plugin(idx, "1.1.0", json!({})), json!({}));
    s.execute("marketplace.refresh", &json!({})).unwrap();
    serve_feed(&m, feed, "1.1.0", &feed_plugin(feed, "1.1.0", json!({})), json!([]));
    let index_url = marketplace::index_url().unwrap();
    let index_body = m.served.0.lock().unwrap().remove(&index_url).unwrap();
    let r = s.execute("marketplace.autoUpdate", &json!({})).unwrap();
    assert_eq!((r["refreshed"].clone(), r["refreshError"].is_string()), (json!(false), true), "{r}");
    assert_eq!(r["updated"].as_array().unwrap().iter().map(|u| u["id"].as_str().unwrap()).collect::<Vec<_>>(), vec![feed], "{r}");
    assert_eq!(listed(&mut s, idx).unwrap()["version"], "1.0.0", "the saved index is not trusted while its host is down");
    // the host is back: the next pass fetches it and installs the index's update
    m.served.0.lock().unwrap().insert(index_url, index_body);
    let r = s.execute("marketplace.autoUpdate", &json!({})).unwrap();
    assert_eq!(r["refreshed"], true, "{r}");
    assert_eq!(listed(&mut s, idx).unwrap()["version"], "1.1.0", "{r}");
    for id in [idx, feed] {
        s.execute("plugin.uninstall", &json!({"id": id})).unwrap();
    }
}
