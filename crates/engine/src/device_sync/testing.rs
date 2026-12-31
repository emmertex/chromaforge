//! Building sync catalogues in process, without the network: the engine's own sync tests and other crates'
//! tests (feature `test-support`) use them.
// (some are for the engine's own tests only)
#![cfg_attr(not(test), allow(dead_code))]
// (test set-up: a step that fails fails the test)
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use serde_json::json;

use crate::Session;

pub(crate) fn write_png(path: &std::path::Path, seed: usize) {
    write_png_sized(path, seed, [16, 12]);
}

/// A PNG of `size` pixels whose content `seed` sets.
fn write_png_sized(path: &std::path::Path, seed: usize, size: [usize; 2]) {
    let [w, h] = size;
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 9 + seed) as u8, (i / w * 13) as u8, 7 + (seed >> 8) as u8, 255]).collect();
    let img = lcc_raster::Rgba8 { width: w, height: h, data };
    let bytes = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// A session with a sync identity and its catalogue's replica loaded, without starting the service.
pub(crate) fn offline(dir: &std::path::Path, name: &str) -> (Session, lcc_peer::Peer) {
    let mut s = Session::new().with_fs();
    s.set_secret_store(std::sync::Arc::new(crate::remote::MemorySecrets::default()));
    let store = dir.join(format!("{name}.json"));
    let st = lcc_peer::Store::load_or_create(&store, name).unwrap();
    st.save(&store).unwrap();
    s.device_sync.store_path = Some(store);
    s.open_library(dir.join(format!("{name}-lib")), false).unwrap();
    super::ensure_lib(&mut s);
    let peer = lcc_peer::Peer { device_id: st.identity.device_id, name: name.into(), public_key: String::new(), paired_at: 0, address: None };
    (s, peer)
}

/// Everything `from` has for `to`, through JSON as on the wire.
pub(crate) fn hand_over(from: &mut Session, fp: &lcc_peer::Peer, to: &mut Session, tp: &lcc_peer::Peer) {
    for _ in 0..50 {
        let mut lf = from.device_sync.lib.take().unwrap();
        super::catalog::scan(from, &mut lf);
        let (batch, out) = super::catalog::prepare(from, &lf, &tp.device_id);
        from.device_sync.lib = Some(lf);
        let batch: lcc_sync::proto::Batch = serde_json::from_slice(&serde_json::to_vec(&batch).unwrap()).unwrap();
        let mut lt = to.device_sync.lib.take().unwrap();
        super::catalog::scan(to, &mut lt);
        super::catalog::apply(to, &mut lt, fp, &batch).unwrap();
        // (as `Job::Apply` does: what the pills and counts show may have changed)
        if !batch.items.is_empty() {
            lt.generation = lt.generation.wrapping_add(1);
        }
        to.device_sync.lib = Some(lt);
        from.device_sync.lib.as_mut().unwrap().replica.confirmed(&tp.device_id, &out);
        if !out.more {
            return;
        }
    }
}

pub(crate) fn swap(a: &mut Session, ap: &lcc_peer::Peer, b: &mut Session, bp: &lcc_peer::Peer) {
    for _ in 0..3 {
        hand_over(a, ap, b, bp);
        hand_over(b, bp, a, ap);
    }
}

/// `a` starts a whole-catalogue group that `b` joins.
pub(crate) fn offline_group(a: &mut Session, ap: &lcc_peer::Peer, b: &mut Session, bp: &lcc_peer::Peer) {
    let la = a.device_sync.lib.as_mut().unwrap();
    la.replica.start_group("g", lcc_sync::Mode::Catalogue, Some(ap.device_id.clone()), &ap.name, super::now_ms()).unwrap();
    la.replica.invited.insert(bp.device_id.clone());
    let g = la.replica.group.clone().unwrap();
    let lb = b.device_sync.lib.as_mut().unwrap();
    lb.replica.join_group(&g, &bp.name, super::now_ms()).unwrap();
    for s in [&mut *a, &mut *b] {
        let mut l = s.device_sync.lib.take().unwrap();
        super::catalog::register_all(s, &mut l);
        s.device_sync.lib = Some(l);
    }
    swap(a, ap, b, bp);
}

pub(crate) fn key_of(s: &Session, id: u64) -> Option<String> {
    super::record::key_of(s.catalog.photo(lcc_catalog::PhotoId(id))?, &s.catalog)
}

pub(crate) fn hub(waker: Option<super::Waker>) -> super::Hub {
    super::Hub::new("me".into(), crate::activity::Activity::default(), waker)
}

/// `a` owns a collection of `n` photos and allows previews; `b` takes it at `take`. Returns the first photo's id at
/// `a`, its key, and its id at `b` once `b` lists it.
pub(crate) fn shared_n(
    dir: &std::path::Path,
    take: &str,
    n: usize,
) -> (Session, lcc_peer::Peer, Session, lcc_peer::Peer, u64, String, lcc_catalog::PhotoId) {
    shared_n_sized(dir, take, n, [16, 12])
}

/// [`shared_n`] with photos of `size` pixels.
#[allow(clippy::type_complexity)]
fn shared_n_sized(
    dir: &std::path::Path,
    take: &str,
    n: usize,
    size: [usize; 2],
) -> (Session, lcc_peer::Peer, Session, lcc_peer::Peer, u64, String, lcc_catalog::PhotoId) {
    let paths: Vec<String> = (0..n)
        .map(|i| {
            let src = dir.join(format!("photo{i}.png"));
            write_png_sized(&src, 7 + 31 * i, size);
            src.to_string_lossy().to_string()
        })
        .collect();
    shared_files(dir, take, paths)
}

/// [`shared_n`] of the files at `paths`.
#[allow(clippy::type_complexity)]
fn shared_files(
    dir: &std::path::Path,
    take: &str,
    paths: Vec<String>,
) -> (Session, lcc_peer::Peer, Session, lcc_peer::Peer, u64, String, lcc_catalog::PhotoId) {
    let (mut a, ap) = offline(dir, "a");
    let (mut b, bp) = offline(dir, "b");
    let imported = a.execute("library.import", &json!({"paths": paths})).unwrap();
    let all: Vec<u64> = imported["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    let ia = all[0];
    let trip = a.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    a.selection = crate::Selection::single(lcc_catalog::PhotoId(ia));
    a.execute("album.addPhotos", &json!({"id": trip, "ids": all})).unwrap();
    offline_group(&mut a, &ap, &mut b, &bp);
    a.execute("sync.allow", &json!({"album": trip, "allow": "preview"})).unwrap();
    let cid = a.device_sync.lib.as_ref().unwrap().replica.collection_of_album(trip).unwrap().to_string();
    swap(&mut a, &ap, &mut b, &bp);
    b.execute("sync.take", &json!({"collection": cid, "take": take})).unwrap();
    swap(&mut a, &ap, &mut b, &bp);
    let key = key_of(&a, ia).unwrap();
    let ib = *b.device_sync.lib.as_ref().unwrap().keys.get(&key).expect("b lists the photo");
    (a, ap, b, bp, ia, key, ib)
}

/// A photo's thumbnail or smart preview as the keeper would have built it, `w` × `h` pixels.
pub(crate) fn proxy_bytes(w: usize, h: usize, thumb: bool) -> Vec<u8> {
    let img = lcc_scenes::demo_library()[0].render(w, h);
    if thumb { crate::smart::encode_as(&img, None, &crate::smart::THUMB).unwrap() } else { crate::smart::encode(&img, None).unwrap() }
}

/// What `b` asks `peer` for now.
pub(crate) fn wants_of(b: &mut Session, peer: &str) -> Vec<super::Want> {
    let mut l = b.device_sync.lib.take().unwrap();
    let w = super::catalog::wants(b, &mut l, peer);
    b.device_sync.lib = Some(l);
    w
}

/// Writes `bytes` where `w` goes and tells `b` it arrived whole, as the exchange thread does.
pub(crate) fn deliver(b: &mut Session, w: &super::Want, bytes: &[u8]) {
    std::fs::create_dir_all(w.dest.parent().unwrap()).unwrap();
    std::fs::write(&w.dest, bytes).unwrap();
    let h = std::sync::Arc::new(hub(None));
    super::answer_job(b, &h, super::Job::Got { key: w.key.clone(), depth: w.depth, original: None });
}

/// A catalogue that holds only the thumbnails of `n` photos of `size` pixels: it takes a collection at Thumbnails from a
/// device (`a`, kept online) that has their originals, and every thumbnail has arrived. Its sync engine
/// has a hub (no service runs: nothing is sent), so asking for a preview works as in the app. Returns the
/// catalogue's session (its library in `dir`) and its photos (key, id), sorted by key.
pub fn thumbnail_only(dir: &std::path::Path, n: usize, size: [usize; 2]) -> (Session, Vec<(String, lcc_catalog::PhotoId)>) {
    let (mut b, photos) = awaiting_thumbnails(dir, n, size);
    deliver_thumbnails(&mut b, &proxy_bytes(64, 40, true));
    (b, photos)
}

/// [`thumbnail_only`] before the first thumbnail has come: the photos are listed, and no file of theirs is here.
pub fn awaiting_thumbnails(dir: &std::path::Path, n: usize, size: [usize; 2]) -> (Session, Vec<(String, lcc_catalog::PhotoId)>) {
    let (a, _ap, mut b, _bp, _ia, _key, _ib) = shared_n_sized(dir, "thumbnails", n, size);
    let a_id = a.device_sync.lib.as_ref().expect("a's replica").replica.device.clone();
    b.device_sync.hub = Some(std::sync::Arc::new(hub(None)));
    b.device_sync.lib.as_mut().expect("b's replica").online.push(a_id);
    let photos = photos_of(&b);
    (b, photos)
}

/// The thumbnails [`awaiting_thumbnails`] waits for arrive, each as the file `bytes`.
pub fn deliver_thumbnails(b: &mut Session, bytes: &[u8]) {
    let a_id = b.device_sync.lib.as_ref().and_then(|l| l.online.first().cloned()).expect("the device with the originals");
    for w in wants_of(b, &a_id) {
        deliver(b, &w, bytes);
    }
}

/// A smart thumbnail as the device with the originals sends it.
pub fn thumbnail_file() -> Vec<u8> {
    proxy_bytes(64, 40, true)
}

/// The original of photo `key` arrives at [`thumbnail_only`]'s catalogue.
pub fn deliver_original(b: &mut Session, key: &str, id: lcc_catalog::PhotoId) {
    let dest = original_path(b, id);
    deliver(b, &super::Want { key: key.to_string(), depth: lcc_sync::pill::Depth::Full, dest }, b"the original");
}

/// Photo `id` is an Immich link-only photo whose original is then fetched into `file`, as `immich.fetchOriginal` does.
pub fn fetch_immich_original(s: &mut Session, id: lcc_catalog::PhotoId, file: &std::path::Path) {
    let p = s.catalog.photo(id).expect("the photo").clone();
    s.apply_system(lcc_catalog::Op::SetContent {
        id,
        width: p.width,
        height: p.height,
        file_size: p.file_size,
        content_hash: p.content_hash.clone(),
        preview_only: Some(crate::remote::LINK_ONLY.to_string()),
        preview_checked: String::new(),
    })
    .expect("link-only");
    std::fs::write(file, b"the original").expect("the fetched file");
    crate::cmd::immich::adopt_original(s, id, "account", file).expect("adopted");
}

/// The device stops taking the collections of photo `key`.
pub fn take_nothing(s: &mut Session, key: &str) {
    let lib = s.device_sync.lib.as_ref().expect("a replica");
    let ids: Vec<String> = lib.replica.collections_of(key).map(|c| c.id.clone()).collect();
    for id in ids {
        s.execute("sync.take", &serde_json::json!({"collection": id, "take": "none"})).expect("sync.take");
    }
}

/// The device with the originals answers that it lacks photo `key`.
pub fn answer_not_here(s: &mut Session, key: &str) {
    let peer = s.device_sync.lib.as_ref().and_then(|l| l.online.first().cloned()).expect("the device with the originals");
    let h = std::sync::Arc::new(hub(None));
    super::answer_job(s, &h, super::Job::Missing { peer, key: key.to_string() });
}

/// Photo `id`'s original file is deleted behind the app's back.
pub fn lose_original(s: &mut Session, id: lcc_catalog::PhotoId) {
    let path = original_path(s, id);
    std::fs::remove_file(&path).expect("the original was there");
    s.media.availability.removed(&path.to_string_lossy());
}

fn original_path(s: &Session, id: lcc_catalog::PhotoId) -> std::path::PathBuf {
    match s.catalog.photo(id).map(|p| &p.source) {
        Some(lcc_catalog::Source::File { path }) => path.into(),
        other => panic!("photo {} has no file: {other:?}", id.0),
    }
}

/// The device of [`thumbnail_only`] that imported the photos and holds their originals, in the same group.
pub fn holding_originals(dir: &std::path::Path, n: usize, size: [usize; 2]) -> (Session, Vec<(String, lcc_catalog::PhotoId)>) {
    let (a, ..) = shared_n_sized(dir, "thumbnails", n, size);
    let photos = photos_of(&a);
    (a, photos)
}

fn photos_of(s: &Session) -> Vec<(String, lcc_catalog::PhotoId)> {
    let lib = s.device_sync.lib.as_ref().expect("a replica");
    let mut photos: Vec<(String, lcc_catalog::PhotoId)> = lib.keys.iter().map(|(k, id)| (k.clone(), *id)).collect();
    photos.sort();
    photos
}

/// A catalogue that takes the files at `paths` from another device at Thumbnails and lists them, with nothing arrived
/// yet. Returns its session (its library in `dir`), its photos and the other device's id.
pub fn listed_at_thumbnails(dir: &std::path::Path, paths: Vec<String>) -> (Session, Vec<lcc_catalog::PhotoId>, String) {
    let (a, _ap, b, _bp, _ia, _key, _ib) = shared_files(dir, "thumbnails", paths);
    let a_id = a.device_sync.lib.as_ref().expect("a's replica").replica.device.clone();
    let photos = b.device_sync.lib.as_ref().expect("b's replica").keys.values().copied().collect();
    (b, photos, a_id)
}

/// Every thumbnail `b` waits for from `peer` arrives, holding `bytes`.
pub fn thumbnails_arrive(b: &mut Session, peer: &str, bytes: &[u8]) {
    for w in wants_of(b, peer) {
        deliver(b, &w, bytes);
    }
}

/// The original of photo `id` arrives: `from`'s bytes, at the photo's own path.
pub fn original_arrives(b: &mut Session, id: lcc_catalog::PhotoId, from: &std::path::Path) {
    let lib = b.device_sync.lib.as_ref().expect("b's replica");
    let key = lib.ids.get(&id).expect("a synced photo").clone();
    let Some(lcc_catalog::Source::File { path }) = b.catalog.photo(id).map(|p| p.source.clone()) else { panic!("a file") };
    std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
    std::fs::copy(from, path).unwrap();
    let h = std::sync::Arc::new(hub(None));
    super::answer_job(b, &h, super::Job::Got { key, depth: lcc_sync::pill::Depth::Full, original: None });
}

/// The photos waiting for their preview because they were opened, latest first (`Lib::opened`).
pub fn opened(s: &Session) -> Vec<String> {
    s.device_sync.lib.as_ref().map(|l| l.opened.clone()).unwrap_or_default()
}

/// Forgets the photos opened so far (a test starts counting from here).
pub fn forget_opened(s: &mut Session) {
    if let Some(l) = s.device_sync.lib.as_mut() {
        l.opened.clear();
    }
}

/// A pairings file at `path` holding one paired device, `device_id` named `name` (its key is this device's own:
/// nothing connects to it).
pub fn write_pairings_with_one_device(path: &std::path::Path, device_id: &str, name: &str) {
    let mut store = lcc_peer::Store::load_or_create(path, "Test device").expect("a new pairings file");
    let public_key = store.identity.public_key().expect("the public key");
    store.add_peer(lcc_peer::Peer { device_id: device_id.into(), name: name.into(), public_key, paired_at: 1, address: None });
    store.save(path).expect("the pairings file is saved");
}

/// What the pairings file at `path` holds of the listening port and the first paired device's address.
pub fn saved_port_and_address(path: &std::path::Path) -> (Option<u16>, Option<String>) {
    let store = lcc_peer::Store::load_or_create(path, "").expect("the pairings file");
    (store.listen_port, store.peers.first().and_then(|p| p.address.clone()))
}
