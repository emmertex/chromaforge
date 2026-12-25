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
    /// `PUT /assets/copy` answers 403 (a key without `asset.copy`).
    refuse_copy: bool,
    /// Assets with the favourite (a heart).
    hearted: BTreeSet<String>,
    /// Assets deleted for good: Immich answers 400 for them, not 404.
    deleted: BTreeSet<String>,
    /// Assets whose look-up fails with a server error.
    broken: BTreeSet<String>,
    /// The `stack` flag of each `PUT /assets/copy`.
    copy_stacks: Vec<bool>,
}

fn server() -> (String, Arc<Mutex<State>>) {
    let st = Arc::new(Mutex::new(State::default()));
    {
        let mut s = st.lock().unwrap();
        s.albums.insert("al-a".into(), BTreeSet::new());
        s.albums.insert("al-b".into(), BTreeSet::new());
        // the user's own album
        s.albums.insert("al-u".into(), BTreeSet::new());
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
                let names = [("al-a", "A"), ("al-b", "B"), ("al-u", "Mine")];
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
            ("GET", p) if p.starts_with("/api/assets/") && s.broken.contains(p.trim_start_matches("/api/assets/")) => {
                response("500 Internal Server Error", b"{}")
            }
            ("GET", p) if p.starts_with("/api/assets/") && s.deleted.contains(p.trim_start_matches("/api/assets/")) => {
                response("400 Bad Request", br#"{"message":"Not found or no asset.read access"}"#)
            }
            ("GET", p) if p.starts_with("/api/assets/") => {
                let id = p.trim_start_matches("/api/assets/");
                let trashed = s.trashed.iter().any(|x| x == id);
                let fav = s.hearted.contains(id);
                // (no `deviceId`: Immich 3.0 removed it)
                response("200 OK", format!(r#"{{"id":"{id}","isTrashed":{trashed},"isFavorite":{fav}}}"#).as_bytes())
            }
            ("PUT", p) if p.starts_with("/api/assets/") && p != "/api/assets/copy" => {
                let id = p.trim_start_matches("/api/assets/").to_string();
                let v: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
                match v["isFavorite"].as_bool() {
                    Some(true) => {
                        s.hearted.insert(id.clone());
                    }
                    Some(false) => {
                        s.hearted.remove(&id);
                    }
                    None => {}
                }
                response("200 OK", format!(r#"{{"id":"{id}","isTrashed":false}}"#).as_bytes())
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
            ("PUT", "/api/assets/copy") => {
                if s.refuse_copy {
                    return response("403 Forbidden", br#"{"message":"Missing permission: asset.copy"}"#);
                }
                let v: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
                s.copy_stacks.push(v["stack"] == true);
                let (from, to) = (v["sourceId"].as_str().unwrap_or_default().to_string(), v["targetId"].as_str().unwrap_or_default().to_string());
                if v["albums"] == true {
                    for set in s.albums.values_mut() {
                        if set.contains(&from) {
                            set.insert(to.clone());
                        }
                    }
                }
                response("204 No Content", b"")
            }
            _ => response("404 Not Found", br#"{"message":"Not found"}"#),
        }
    });
    (url, st)
}

fn svc(url: &str, album: &str, delete_removed: bool, client_retries: u32, upload_retries: u32) -> ImmichPublish {
    svc_sending(url, album, delete_removed, client_retries, upload_retries, SendMode::Rendered)
}

fn svc_sending(url: &str, album: &str, delete_removed: bool, client_retries: u32, upload_retries: u32, send: SendMode) -> ImmichPublish {
    let o = ServerOptions {
        retries: client_retries,
        backoff: Duration::from_millis(1),
        stall_timeout: Some(Duration::from_secs(5)),
        ..ServerOptions::default()
    };
    let mut photos = HashMap::new();
    // (the original already on Immich, for `both`: nothing to read from disk)
    let linked = (send != SendMode::Rendered).then(|| "orig-1".to_string());
    photos.insert(PhotoId(1), PhotoInfo { created: "2024-01-01T00:00:00.000Z".into(), original_name: "a.jpg".into(), linked, ..Default::default() });
    let settings = PublishSettings { account: String::new(), send, delete_removed };
    ImmichPublish::new(Client::new(url, lcc_credentials::Secret::new(KEY), &o).unwrap(), settings, album, OWN_DEVICE, photos)
        .with_upload_retry(upload_retries, Duration::from_millis(1))
}

fn publish(s: &mut ImmichPublish, bytes: &[u8], previous: Option<&str>) -> String {
    let up = Upload { photo: PhotoId(1), file_name: "a.jpg", bytes, sidecars: &[], previous };
    s.publish(&up).unwrap().remote_id
}

fn publish_full(s: &mut ImmichPublish, bytes: &[u8], previous: Option<&str>) -> lcc_publish::Published {
    let up = Upload { photo: PhotoId(1), file_name: "a.jpg", bytes, sidecars: &[], previous };
    s.publish(&up).unwrap()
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

/// Re-publishing in collection A gives the new render every place the old one had (B's album, the
/// user's own album), and the old one leaves them all: one asset per photo (issue #2501). The app
/// uploaded the old one, so it goes to the trash.
#[test]
fn republishing_moves_the_old_renders_places_to_the_new_one() {
    let (url, st) = server();
    let (mut a, mut b) = (svc(&url, "A", true, 0, 0), svc(&url, "B", true, 0, 0));
    let ra = publish(&mut a, b"\xff\xd8 v1 \xff\xd9", None);
    let rb = publish(&mut b, b"\xff\xd8 v1 \xff\xd9", None);
    assert_eq!(asset_of(&ra), asset_of(&rb));
    let old = asset_of(&ra);
    st.lock().unwrap().albums.get_mut("al-u").unwrap().insert(old.clone());
    let p = publish_full(&mut a, b"\xff\xd8 v2 new develop \xff\xd9", Some(&ra));
    let new = asset_of(&p.remote_id);
    assert_ne!(new, old, "a new asset for the new render");
    assert_eq!(p.replaced.as_deref(), Some(old.as_str()), "its places moved: B's link is to follow");
    let s = st.lock().unwrap();
    for al in ["al-a", "al-b", "al-u"] {
        assert!(s.albums[al].contains(&new), "{al} shows the new render");
        assert!(!s.albums[al].contains(&old), "{al} no longer shows the old one");
    }
    assert!(s.trashed.contains(&old), "the app's old render goes to the trash");
}

/// A server that refuses the copy (a key without `asset.copy`): as before, the old render only
/// leaves this album, and is spared while another album lists it.
#[test]
fn when_the_places_cannot_be_moved_the_old_render_another_collection_lists_is_spared() {
    let (url, st) = server();
    st.lock().unwrap().refuse_copy = true;
    let (mut a, mut b) = (svc(&url, "A", true, 0, 0), svc(&url, "B", true, 0, 0));
    let ra = publish(&mut a, b"\xff\xd8 v1 \xff\xd9", None);
    publish(&mut b, b"\xff\xd8 v1 \xff\xd9", None);
    let old = asset_of(&ra);
    let p = publish_full(&mut a, b"\xff\xd8 v2 \xff\xd9", Some(&ra));
    assert_eq!(p.replaced, None, "nothing moved");
    let s = st.lock().unwrap();
    assert!(!s.trashed.contains(&old), "B's render is not trashed");
    assert!(s.albums["al-b"].contains(&old));
    assert!(!s.albums["al-a"].contains(&old));
}

/// The old render of a link without the mark (imported from Lightroom's publish service) moves its
/// places to the new render and leaves every album, but is never trashed: it stays in the timeline.
#[test]
fn an_unmarked_old_render_leaves_every_album_but_is_not_trashed() {
    let (url, st) = server();
    let lr = b"\xff\xd8 Lightroom's render \xff\xd9";
    {
        let mut s = st.lock().unwrap();
        s.by_checksum.insert(lcc_hash::sha1_bytes(lr).to_base64(), "lr-1".into());
        s.albums.get_mut("al-a").unwrap().insert("lr-1".into());
        s.albums.get_mut("al-b").unwrap().insert("lr-1".into());
    }
    let mut a = svc(&url, "A", true, 0, 0);
    let p = publish_full(&mut a, b"\xff\xd8 v2 \xff\xd9", Some("r:lr-1"));
    let new = asset_of(&p.remote_id);
    assert_eq!(p.replaced.as_deref(), Some("lr-1"));
    let s = st.lock().unwrap();
    assert!(s.albums["al-a"].contains(&new) && s.albums["al-b"].contains(&new), "both albums show the new render");
    assert!(!s.albums["al-a"].contains("lr-1") && !s.albums["al-b"].contains("lr-1"), "the old one is in no album");
    assert!(s.trashed.is_empty(), "and not trashed: {:?}", s.trashed);
}

/// A photo collection B already published, up to date, joins A's album as the same asset: nothing
/// is uploaded, and the mark (the app uploaded it) comes along (issue #2501).
#[test]
fn a_photo_another_collection_published_is_reused_without_an_upload() {
    let (url, st) = server();
    let (mut a, mut b) = (svc(&url, "A", true, 0, 0), svc(&url, "B", true, 0, 0));
    let rb = publish(&mut b, b"\xff\xd8 v1 \xff\xd9", None);
    let uploads = st.lock().unwrap().upload_attempts;
    let p = a.reuse(PhotoId(1), None, &rb).unwrap().expect("reused");
    assert_eq!(p.remote_id, rb, "the same asset, the same mark");
    assert_eq!(p.replaced, None);
    let s = st.lock().unwrap();
    assert_eq!(s.upload_attempts, uploads, "no upload");
    assert!(s.albums["al-a"].contains(&asset_of(&rb)), "in A's album");
}

/// Reuse doesn't happen when the other collection's asset is in the trash, or when it holds what
/// another send mode sent: the photo is rendered and published as usual.
#[test]
fn a_trashed_or_differently_sent_asset_is_not_reused() {
    let (url, st) = server();
    let mut a = svc(&url, "A", true, 0, 0);
    st.lock().unwrap().trashed.push("gone-1".into());
    assert!(a.reuse(PhotoId(1), None, "r:gone-1").unwrap().is_none(), "in the trash");
    assert!(a.reuse(PhotoId(1), None, "o:orig-1").unwrap().is_none(), "an original only, and this service sends renders");
    assert!(a.reuse(PhotoId(1), None, "r:as-9+o:orig-1").unwrap().is_none(), "a render and an original");
    assert!(st.lock().unwrap().albums["al-a"].is_empty());
}

/// A's own older copy (published before one asset per photo) gives its places to the reused asset
/// and leaves them; the app uploaded it, so it goes to the trash.
#[test]
fn reusing_replaces_this_collections_own_older_copy() {
    let (url, st) = server();
    let (mut a, mut b) = (svc(&url, "A", true, 0, 0), svc(&url, "B", true, 0, 0));
    let ra = publish(&mut a, b"\xff\xd8 A's old render \xff\xd9", None);
    let rb = publish(&mut b, b"\xff\xd8 v2 \xff\xd9", None);
    let old = asset_of(&ra);
    st.lock().unwrap().albums.get_mut("al-u").unwrap().insert(old.clone());
    let p = a.reuse(PhotoId(1), Some(&ra), &rb).unwrap().expect("reused");
    assert_eq!(p.remote_id, rb);
    assert_eq!(p.replaced.as_deref(), Some(old.as_str()));
    let s = st.lock().unwrap();
    let shared = asset_of(&rb);
    assert!(s.albums["al-a"].contains(&shared) && s.albums["al-u"].contains(&shared));
    assert!(!s.albums["al-a"].contains(&old) && !s.albums["al-u"].contains(&old));
    assert!(s.trashed.contains(&old));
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

/// A heart given in Immich to the old render survives a re-publish of a photo that isn't a Pick: the
/// new render gets it. Without one, the new render's favourite is left as the upload set it.
#[test]
fn a_heart_given_in_immich_survives_a_republish() {
    let (url, st) = server();
    let mut a = svc(&url, "A", true, 0, 0);
    let r1 = publish(&mut a, b"\xff\xd8 v1 \xff\xd9", None);
    st.lock().unwrap().hearted.insert(asset_of(&r1));
    let r2 = publish(&mut a, b"\xff\xd8 v2 \xff\xd9", Some(&r1));
    assert!(st.lock().unwrap().hearted.contains(&asset_of(&r2)), "the new render has the heart");
    let r3 = publish(&mut a, b"\xff\xd8 v3 \xff\xd9", Some(&r2));
    st.lock().unwrap().hearted.clear();
    let r4 = publish(&mut a, b"\xff\xd8 v4 \xff\xd9", Some(&r3));
    assert!(st.lock().unwrap().hearted.is_empty(), "no heart, none given: {r4}");
}

/// An asset deleted for good (Immich's trash emptied) answers 400, not 404: the other collection's
/// copy can't be reused, and the photo is rendered and published as usual instead of failing.
#[test]
fn an_asset_deleted_for_good_is_not_reused_and_does_not_fail_the_photo() {
    let (url, st) = server();
    st.lock().unwrap().deleted.insert("gone-2".into());
    let mut a = svc(&url, "A", true, 0, 0);
    assert!(a.reuse(PhotoId(1), None, "r:gone-2+u:r").unwrap().is_none());
    // a failure that says nothing about the asset (the server) fails the photo, as a publish would: rendering anyway
    // could leave a second asset beside the other collection's
    st.lock().unwrap().broken.insert("as-7".into());
    assert!(a.reuse(PhotoId(1), None, "r:as-7+u:r").is_err());
    assert!(st.lock().unwrap().albums["al-a"].is_empty());
}

/// With `both`, the publish stacks the new render with the original itself, so the copy of places
/// leaves the stack alone (a copy within one stack would merge it into itself and delete it);
/// renders only, the new render joins the old one's stack.
#[test]
fn the_stack_is_copied_only_when_the_publish_does_not_stack_the_render_itself() {
    for (send, stack) in [(SendMode::Both, false), (SendMode::Rendered, true)] {
        let (url, st) = server();
        let mut a = svc_sending(&url, "A", true, 0, 0, send);
        let r1 = publish(&mut a, b"\xff\xd8 v1 \xff\xd9", None);
        publish(&mut a, b"\xff\xd8 v2 \xff\xd9", Some(&r1));
        assert_eq!(st.lock().unwrap().copy_stacks, vec![stack], "{send:?}");
    }
}
