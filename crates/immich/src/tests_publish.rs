//! The Immich publish service against a fake server that keeps one asset per checksum (as Immich
//! does) and real album membership: what it may trash (review 9f4f G3, G4). Like Immich 3.0 and later,
//! the server never says which device uploaded an asset; the remote id remembers it (issue #2552).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lcc_catalog::PhotoId;
use lcc_publish::{PublishService, Upload};

use super::*;
use crate::client::{Client, ServerOptions};
use crate::publish::{ImmichPublish, PhotoInfo, PublishSettings, SendMode, render_is_own};

const OWN_DEVICE: &str = "desktop-publish";

#[derive(Default)]
struct State {
    by_checksum: HashMap<String, String>,
    pending: Option<String>,
    next: u32,
    trashed: Vec<String>,
    albums: BTreeMap<String, BTreeSet<String>>,
    /// `POST /assets` requests received, and how many of the next ones answer 503.
    upload_attempts: u32,
    fail_uploads: u32,
}

fn server() -> (String, Arc<Mutex<State>>) {
    let st = Arc::new(Mutex::new(State::default()));
    {
        let mut s = st.lock().unwrap();
        s.albums.insert("al-a".into(), BTreeSet::new());
        s.albums.insert("al-b".into(), BTreeSet::new());
    }
    let st2 = st.clone();
    let (url, _) = serve(move |req| {
        let mut s = st2.lock().unwrap();
        let (path, query) = req.target.split_once('?').unwrap_or((req.target.as_str(), ""));
        let ids = || -> Vec<String> {
            let v: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
            v["ids"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect()
        };
        match (req.method.as_str(), path) {
            ("GET", "/api/albums") => {
                let with = query.strip_prefix("assetId=");
                let names = [("al-a", "A"), ("al-b", "B")];
                let list: Vec<String> = names
                    .iter()
                    .filter(|(id, _)| with.is_none_or(|w| s.albums.get(*id).is_some_and(|set| set.contains(w))))
                    .map(|(id, n)| format!(r#"{{"id":"{id}","albumName":"{n}","assetCount":0}}"#))
                    .collect();
                response("200 OK", format!("[{}]", list.join(",")).as_bytes())
            }
            ("POST", "/api/assets/bulk-upload-check") => {
                let v: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
                let sum = v["assets"][0]["checksum"].as_str().unwrap_or_default().to_string();
                match s.by_checksum.get(&sum).cloned() {
                    Some(id) => response(
                        "200 OK",
                        format!(r#"{{"results":[{{"id":"x","action":"reject","reason":"duplicate","assetId":"{id}"}}]}}"#).as_bytes(),
                    ),
                    None => {
                        s.pending = Some(sum);
                        response("200 OK", br#"{"results":[{"id":"x","action":"accept"}]}"#)
                    }
                }
            }
            ("POST", "/api/assets") => {
                s.upload_attempts += 1;
                if s.fail_uploads > 0 {
                    s.fail_uploads -= 1;
                    return response("503 Service Unavailable", b"{}");
                }
                s.next += 1;
                let id = format!("as-{}", s.next);
                if let Some(sum) = s.pending.take() {
                    s.by_checksum.insert(sum, id.clone());
                }
                response("201 Created", format!(r#"{{"id":"{id}","status":"created"}}"#).as_bytes())
            }
            ("DELETE", "/api/assets") => {
                let ids = ids();
                s.trashed.extend(ids);
                response("204 No Content", b"")
            }
            ("GET", p) if p.starts_with("/api/assets/") => {
                let id = p.trim_start_matches("/api/assets/");
                let trashed = s.trashed.iter().any(|x| x == id);
                // (no `deviceId`: Immich 3.0 removed it)
                response("200 OK", format!(r#"{{"id":"{id}","isTrashed":{trashed}}}"#).as_bytes())
            }
            (m, p) if p.starts_with("/api/albums/") && p.ends_with("/assets") => {
                let al = p.trim_start_matches("/api/albums/").trim_end_matches("/assets").to_string();
                let ids = ids();
                let set = s.albums.entry(al).or_default();
                for i in &ids {
                    if m == "PUT" {
                        set.insert(i.clone());
                    } else {
                        set.remove(i);
                    }
                }
                let out: Vec<String> = ids.iter().map(|i| format!(r#"{{"id":"{i}","success":true}}"#)).collect();
                response("200 OK", format!("[{}]", out.join(",")).as_bytes())
            }
            ("POST", "/api/stacks") => response("201 Created", b"{}"),
            _ => response("404 Not Found", br#"{"message":"Not found"}"#),
        }
    });
    (url, st)
}

fn svc(url: &str, album: &str, delete_removed: bool, client_retries: u32, upload_retries: u32) -> ImmichPublish {
    let o = ServerOptions {
        retries: client_retries,
        backoff: Duration::from_millis(1),
        stall_timeout: Some(Duration::from_secs(5)),
        ..ServerOptions::default()
    };
    let mut photos = HashMap::new();
    photos.insert(PhotoId(1), PhotoInfo { created: "2024-01-01T00:00:00.000Z".into(), original_name: "a.jpg".into(), ..Default::default() });
    let settings = PublishSettings { account: String::new(), send: SendMode::Rendered, delete_removed };
    ImmichPublish::new(Client::new(url, lcc_credentials::Secret::new(KEY), &o).unwrap(), settings, album, OWN_DEVICE, photos)
        .with_upload_retry(upload_retries, Duration::from_millis(1))
}

fn publish(s: &mut ImmichPublish, bytes: &[u8], previous: Option<&str>) -> String {
    let up = Upload { photo: PhotoId(1), file_name: "a.jpg", bytes, sidecars: &[], previous };
    s.publish(&up).unwrap().remote_id
}

fn asset_of(remote: &str) -> String {
    crate::publish::parse_remote(remote).0.unwrap().to_string()
}

/// Removing a photo from collection A with "delete removed" must not trash the render collection B
/// still lists: the two collections' renders are the same bytes, so the server holds one asset.
#[test]
fn removing_from_one_collection_spares_a_render_another_still_lists() {
    let (url, st) = server();
    let render = b"\xff\xd8 same render bytes \xff\xd9";
    let (mut a, mut b) = (svc(&url, "A", true, 0, 0), svc(&url, "B", true, 0, 0));
    let ra = publish(&mut a, render, None);
    let rb = publish(&mut b, render, None);
    assert_eq!(asset_of(&ra), asset_of(&rb), "precondition: one shared asset");
    assert!(render_is_own(&ra) && !render_is_own(&rb), "A uploaded it, B found it by checksum");
    let asset = asset_of(&ra);
    a.remove(&ra).unwrap();
    let s = st.lock().unwrap();
    assert!(s.albums["al-b"].contains(&asset), "B still lists it");
    assert!(!s.trashed.contains(&asset), "and it is not in the trash");
    assert!(!s.albums["al-a"].contains(&asset), "it left A's album");
}

/// Re-publishing in collection A (a new render) must not trash the old render while B lists it.
#[test]
fn republishing_spares_the_old_render_another_collection_still_lists() {
    let (url, st) = server();
    let (mut a, mut b) = (svc(&url, "A", true, 0, 0), svc(&url, "B", true, 0, 0));
    let ra = publish(&mut a, b"\xff\xd8 v1 \xff\xd9", None);
    let rb = publish(&mut b, b"\xff\xd8 v1 \xff\xd9", None);
    assert_eq!(asset_of(&ra), asset_of(&rb));
    let old = asset_of(&ra);
    let ra2 = publish(&mut a, b"\xff\xd8 v2 new develop \xff\xd9", Some(&ra));
    assert_ne!(ra2, ra, "a new asset for the new render");
    let s = st.lock().unwrap();
    assert!(!s.trashed.contains(&old), "B's render is not trashed");
    assert!(s.albums["al-b"].contains(&old));
}

/// When nobody else lists it, the old render is trashed on a re-publish and a removed one on
/// "delete removed" (the guards above only spare what is shared).
#[test]
fn a_render_nobody_else_lists_is_trashed_when_replaced_or_removed() {
    let (url, st) = server();
    let mut a = svc(&url, "A", true, 0, 0);
    let r1 = publish(&mut a, b"\xff\xd8 v1 \xff\xd9", None);
    assert!(render_is_own(&r1), "the app uploaded it: {r1}");
    let r2 = publish(&mut a, b"\xff\xd8 v2 \xff\xd9", Some(&r1));
    assert!(st.lock().unwrap().trashed.contains(&asset_of(&r1)), "the replaced render goes to the trash");
    a.remove(&r2).unwrap();
    assert!(st.lock().unwrap().trashed.contains(&asset_of(&r2)), "a removed render goes to the trash with delete-removed on");
}

/// An unchanged re-publish keeps the render it just kept: the old and the new are one asset.
#[test]
fn an_unchanged_republish_does_not_trash_its_own_render() {
    let (url, st) = server();
    let mut a = svc(&url, "A", true, 0, 0);
    let r1 = publish(&mut a, b"\xff\xd8 same \xff\xd9", None);
    let r2 = publish(&mut a, b"\xff\xd8 same \xff\xd9", Some(&r1));
    assert_eq!(r1, r2, "the same asset, still marked as the app's own");
    let s = st.lock().unwrap();
    assert!(s.trashed.is_empty(), "nothing was trashed: {:?}", s.trashed);
    assert!(s.albums["al-a"].contains(&asset_of(&r2)), "still in the album");
}

/// "Delete removed" decides: off, a removed render only leaves the album.
#[test]
fn delete_removed_off_only_takes_the_render_out_of_the_album() {
    let (url, st) = server();
    let mut a = svc(&url, "A", false, 0, 0);
    let r = publish(&mut a, b"\xff\xd8 x \xff\xd9", None);
    a.remove(&r).unwrap();
    let s = st.lock().unwrap();
    assert!(s.trashed.is_empty());
    assert!(!s.albums["al-a"].contains(&asset_of(&r)));
}

/// An asset the app did not upload (it matched the user's own by checksum, or the phone's) is never
/// trashed, whatever the setting: removing and replacing leave it.
#[test]
fn an_asset_the_app_did_not_upload_is_never_trashed() {
    let (url, st) = server();
    // the phone uploaded these bytes first
    let phone = b"\xff\xd8 v1 \xff\xd9";
    st.lock().unwrap().by_checksum.insert(lcc_hash::sha1_bytes(phone).to_base64(), "phone-1".into());
    let mut a = svc(&url, "A", true, 0, 0);
    let r1 = publish(&mut a, phone, None);
    assert_eq!(asset_of(&r1), "phone-1");
    assert!(!render_is_own(&r1), "a checksum match is not the app's: {r1}");
    let r2 = publish(&mut a, b"\xff\xd8 v2 \xff\xd9", Some(&r1));
    assert!(st.lock().unwrap().trashed.is_empty(), "the phone's asset is not trashed on re-publish");
    a.remove(&r1).unwrap();
    assert!(st.lock().unwrap().trashed.is_empty(), "nor on removal");
    assert!(render_is_own(&r2), "the new render is the app's");
}

/// A remote id without the mark (published before it, or imported from Lightroom's publish
/// service) is never trashed: nothing says the app uploaded it.
#[test]
fn a_render_published_before_the_mark_is_never_trashed() {
    let (url, st) = server();
    let mut a = svc(&url, "A", true, 0, 0);
    let r1 = publish(&mut a, b"\xff\xd8 v1 \xff\xd9", None);
    let old = format!("r:{}", asset_of(&r1));
    let r2 = publish(&mut a, b"\xff\xd8 v2 \xff\xd9", Some(&old));
    assert!(st.lock().unwrap().trashed.is_empty(), "the unmarked render is not trashed on re-publish");
    assert!(!st.lock().unwrap().albums["al-a"].contains(&asset_of(&r1)), "but it leaves the album");
    a.remove(&format!("r:{}", asset_of(&r2))).unwrap();
    assert!(st.lock().unwrap().trashed.is_empty(), "nor on removal");
}

/// An upload is tried once plus the retries asked for: no more.
#[test]
fn an_upload_is_tried_once_plus_the_retries_asked_for() {
    for retries in [0u32, 2] {
        let (url, st) = server();
        st.lock().unwrap().fail_uploads = 100;
        let mut a = svc(&url, "A", true, 0, retries);
        let up = Upload { photo: PhotoId(1), file_name: "a.jpg", bytes: b"\xff\xd8 r \xff\xd9", sidecars: &[], previous: None };
        assert!(a.publish(&up).is_err());
        assert_eq!(st.lock().unwrap().upload_attempts, 1 + retries, "retries = {retries}");
    }
}
