//! One stored picture under two names (issue #2295).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use lcc_raster::Rgba8;

use super::*;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-share-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn cache(tag: &str) -> (Arc<PreviewCache>, PathBuf) {
    let dir = temp_dir(tag);
    (Arc::new(PreviewCache::with_disk(1 << 26, &dir, 1 << 30)), dir)
}

fn picture(seed: u8) -> Arc<Rgba8> {
    let data = (0..96 * 64).map(|i| [(i % 96) as u8, (i / 96) as u8, seed, 255]).collect();
    Arc::new(Rgba8 { width: 96, height: 64, data })
}

fn key(name: &str) -> Hash128 {
    hash_bytes(name.as_bytes())
}

fn file(dir: &Path, k: Hash128) -> PathBuf {
    let hex = k.to_string();
    dir.join(&hex[..2]).join(format!("{hex}.{}", disk::EXT))
}

/// The file under `k` holds `img`, as the cache writes it.
fn holds(dir: &Path, k: Hash128, img: &Rgba8) -> bool {
    std::fs::read(file(dir, k)).ok() == encode_jpeg(img)
}

/// Whether two names are one stored file: a date set through one shows through the other.
fn one_file(a: &Path, b: &Path) -> bool {
    let set = |p: &Path, secs: u64| {
        std::fs::File::options().write(true).open(p).unwrap().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)).unwrap()
    };
    let at = |p: &Path| std::fs::metadata(p).unwrap().modified().unwrap();
    set(a, 1_000_000_000);
    set(b, 1_100_000_000);
    at(a) == at(b)
}

/// The names in the cache that are no picture: temporary files left behind.
fn leftovers(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for shard in std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.path().is_dir()) {
        for f in std::fs::read_dir(shard.path()).unwrap().flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            if name.contains(".tmp") {
                out.push(name);
            }
        }
    }
    out
}

fn drain(cache: &PreviewCache) {
    let t = std::time::Instant::now();
    while cache.queued_bytes() > 0 && t.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(cache.queued_bytes(), 0);
}

#[test]
fn an_alias_written_first_and_its_picture_are_one_file() {
    let (c, dir) = cache("alias-first");
    let img = picture(1);
    c.put_latest(c.generation(), key("alias"), key("real"), img.clone(), true);
    c.put_at(c.generation(), key("real"), img.clone());
    assert!(holds(&dir, key("alias"), &img) && holds(&dir, key("real"), &img));
    assert!(one_file(&file(&dir, key("alias")), &file(&dir, key("real"))));
    assert!(leftovers(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_picture_written_first_and_its_alias_are_one_file() {
    let (c, dir) = cache("real-first");
    let img = picture(2);
    c.put_at(c.generation(), key("real"), img.clone());
    c.put_latest(c.generation(), key("alias"), key("real"), img.clone(), false);
    drain(&c);
    assert!(holds(&dir, key("alias"), &img));
    assert!(one_file(&file(&dir, key("alias")), &file(&dir, key("real"))));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_slider_drag_ends_as_one_file_of_the_last_picture() {
    let (c, dir) = cache("drag");
    let g = c.generation();
    for i in 0..12u8 {
        let img = picture(i);
        let real = key(&format!("real {i}"));
        c.put_deferred_series(g, 1, real, img.clone());
        c.put_latest(g, key("alias"), real, img, false);
        std::thread::sleep(Duration::from_millis(20));
    }
    drain(&c);
    let last = picture(11);
    assert!(holds(&dir, key("alias"), &last) && holds(&dir, key("real 11"), &last));
    assert!(one_file(&file(&dir, key("alias")), &file(&dir, key("real 11"))));
    assert!((0..11).all(|i| !file(&dir, key(&format!("real {i}"))).exists()));
    assert!(leftovers(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A large preview's key has no size in it: what is under it may be another picture.
#[test]
fn an_old_file_under_the_same_name_is_never_linked_to() {
    let (c, dir) = cache("stale");
    let (old, new) = (picture(3), picture(4));
    c.put_at(c.generation(), key("real"), old.clone());
    // the alias of the new picture is written while the old one is still under its key
    c.put_latest(c.generation(), key("alias"), key("real"), new.clone(), true);
    assert!(holds(&dir, key("alias"), &new) && holds(&dir, key("real"), &old));
    c.put_at(c.generation(), key("real"), new.clone());
    assert!(holds(&dir, key("real"), &new));
    assert!(one_file(&file(&dir, key("alias")), &file(&dir, key("real"))));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn replacing_or_removing_one_name_leaves_the_other() {
    let (c, dir) = cache("one-name");
    let (a, b) = (picture(5), picture(6));
    let put = |img: &Arc<Rgba8>| {
        c.put_at(c.generation(), key("real"), img.clone());
        c.put_latest(c.generation(), key("alias"), key("real"), img.clone(), true);
    };
    put(&a);
    c.put_at(c.generation(), key("real"), b.clone());
    assert!(holds(&dir, key("real"), &b) && holds(&dir, key("alias"), &a), "replaced, not written into");
    put(&b);
    assert!(c.remove(key("real")));
    assert!(holds(&dir, key("alias"), &b));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn where_linking_is_not_possible_both_names_are_written() {
    let (c, dir) = cache("no-links");
    c.disk().unwrap().no_links.store(true, std::sync::atomic::Ordering::Relaxed);
    let img = picture(7);
    c.put_at(c.generation(), key("real"), img.clone());
    c.put_latest(c.generation(), key("alias"), key("real"), img.clone(), true);
    assert!(holds(&dir, key("alias"), &img) && holds(&dir, key("real"), &img));
    assert!(!one_file(&file(&dir, key("alias")), &file(&dir, key("real"))));
    assert!(leftovers(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_file_replaced_behind_the_caches_back_is_not_linked_to() {
    let (c, dir) = cache("replaced");
    let (img, other) = (picture(8), picture(9));
    c.put_at(c.generation(), key("real"), img.clone());
    let path = file(&dir, key("real"));
    let _ = std::fs::remove_file(&path);
    let mut bytes = encode_jpeg(&other).unwrap();
    bytes.push(0);
    std::fs::write(&path, bytes).unwrap();
    c.put_latest(c.generation(), key("alias"), key("real"), img.clone(), true);
    assert!(holds(&dir, key("alias"), &img));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pictures made one after another may get the address of one already let go: each is still
/// stored as itself, and the list of remembered files stays bounded.
#[test]
fn a_new_picture_is_never_taken_for_one_that_is_gone() {
    let (c, dir) = cache("reuse");
    for i in 0..1100u32 {
        let mut img = (*picture((i % 251) as u8)).clone();
        img.data[0] = [(i >> 8) as u8, i as u8, 0, 255];
        let d = c.disk().unwrap();
        let k = key(&format!("k{i}"));
        let img = Arc::new(img);
        assert!(d.put_shared(k, &img), "{i}");
        assert!(holds(&dir, k, &img), "{i}");
        assert!(d.remembered() <= share::MAX_RECENT);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn linking_an_already_linked_file_again_leaves_nothing_behind() {
    let (c, dir) = cache("relink");
    let d = c.disk().unwrap();
    let img = picture(10);
    for name in ["a", "b", "b", "a", "a", "b"] {
        assert!(d.put_shared(key(name), &img), "{name}");
        assert!(leftovers(&dir).is_empty(), "after {name}");
    }
    assert!(holds(&dir, key("a"), &img));
    assert!(one_file(&file(&dir, key("a")), &file(&dir, key("b"))));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_temporary_link_left_by_a_crash_is_the_caches_and_is_cleared() {
    let (c, dir) = cache("leftover");
    c.put_at(c.generation(), key("real"), picture(11));
    let real = file(&dir, key("real"));
    let tmp = real.with_extension("tmplinkThreadId7");
    std::fs::hard_link(&real, &tmp).unwrap();
    let shard = real.parent().unwrap().file_name().unwrap().to_str().unwrap();
    assert!(disk::is_cache_file(shard, tmp.file_name().unwrap().to_str().unwrap()));
    c.clear();
    assert!(!tmp.exists() && !real.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A thumbnail shown from the cache is also kept as the photo's latest picture: read in one
/// session, it is linked, not encoded again.
#[test]
fn a_picture_read_from_the_cache_is_linked_under_its_second_name() {
    let (c, dir) = cache("read");
    c.put_at(c.generation(), key("real"), picture(12));
    let before = std::fs::read(file(&dir, key("real"))).unwrap();
    let c = Arc::new(PreviewCache::with_disk(1 << 26, &dir, 1 << 30));
    let img = c.get(key("real")).unwrap();
    c.put_latest(c.generation(), key("kept"), key("real"), img, true);
    assert_eq!(std::fs::read(file(&dir, key("kept"))).unwrap(), before);
    assert!(one_file(&file(&dir, key("kept")), &file(&dir, key("real"))));
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the cache's files really take: each stored file once, however many names it has.
fn stored(dir: &Path) -> u64 {
    let mut seen = std::collections::HashSet::new();
    let mut sum = 0;
    for shard in std::fs::read_dir(dir).unwrap().flatten().filter(|e| e.path().is_dir()) {
        for f in std::fs::read_dir(shard.path()).unwrap().flatten() {
            if share::identity_at(&f.path()).is_none_or(|i| seen.insert(i.file)) {
                sum += std::fs::metadata(f.path()).unwrap().len();
            }
        }
    }
    sum
}

/// The size as a restart would count it.
fn counted_again(dir: &Path) -> u64 {
    disk::DiskCache::new(dir, 1 << 30).size()
}

/// `name` and its alias, two names of one file.
fn pair(c: &Arc<PreviewCache>, name: &str, img: &Arc<Rgba8>) -> (Hash128, Hash128) {
    let (real, alias) = (key(name), key(&format!("{name} latest")));
    c.put_at(c.generation(), real, img.clone());
    c.put_latest(c.generation(), alias, real, img.clone(), true);
    (real, alias)
}

#[test]
fn a_picture_with_two_names_counts_once_and_frees_with_its_last() {
    let (c, dir) = cache("count");
    let d = c.disk().unwrap();
    d.size();
    let (a, alias) = pair(&c, "a", &picture(1));
    let len = std::fs::metadata(file(&dir, a)).unwrap().len();
    assert_eq!((d.size(), stored(&dir), counted_again(&dir)), (len, len, len));
    assert_eq!(d.remove(a), Some(0), "the picture stays under the other name");
    assert_eq!((d.size(), counted_again(&dir)), (len, len));
    assert_eq!(d.remove(alias), Some(len));
    assert_eq!((d.size(), d.remove(alias)), (0, None));
}

#[test]
fn a_shared_picture_that_frees_nothing_still_counts_as_removed() {
    let (c, dir) = cache("removed");
    let (a, alias) = pair(&c, "a", &picture(1));
    drop(c);
    // (a fresh one: nothing in memory, so only the disk can say there was one)
    let c = PreviewCache::with_disk(1 << 26, &dir, 1 << 30);
    assert!(c.remove(a));
    assert!(c.remove(alias));
    assert!(!c.remove(alias));
}

#[test]
fn replacing_one_of_two_names_adds_the_new_picture_only() {
    let (c, dir) = cache("replace");
    let d = c.disk().unwrap();
    let (first, second) = (picture(1), picture(2));
    let (a, alias) = pair(&c, "a", &first);
    let one = d.size();
    c.put_at(c.generation(), a, second.clone());
    let two = std::fs::metadata(file(&dir, a)).unwrap().len();
    assert_eq!((d.size(), stored(&dir), counted_again(&dir)), (one + two, one + two, one + two));
    // the other name follows: the first picture's last name goes
    c.put_latest(c.generation(), alias, a, second, true);
    assert_eq!((d.size(), stored(&dir), counted_again(&dir)), (two, two, two));
}

#[test]
fn a_file_that_cant_be_asked_counts_in_full_and_no_links_is_as_before() {
    for no_links in [false, true] {
        let (c, dir) = cache(if no_links { "nolinks-count" } else { "noask" });
        let d = c.disk().unwrap();
        d.no_links.store(no_links, std::sync::atomic::Ordering::Relaxed);
        d.cannot_ask.store(!no_links, std::sync::atomic::Ordering::Relaxed);
        d.size();
        let (a, _) = pair(&c, "a", &picture(1));
        let len = std::fs::metadata(file(&dir, a)).unwrap().len();
        assert_eq!(d.size(), len * 2);
        assert_eq!(d.remove(a), Some(len));
        assert_eq!(d.size(), len);
    }
}

#[test]
fn a_full_cache_frees_whole_files_and_keeps_a_protected_one_under_both_names() {
    let (c, dir) = cache("full");
    let d = c.disk().unwrap();
    d.size();
    let pairs: Vec<_> = (0..10).map(|i| pair(&c, &format!("p{i}"), &picture(i))).collect();
    for (i, (real, _)) in pairs.iter().enumerate() {
        // (oldest first; both names have the file's date)
        let f = std::fs::File::options().write(true).open(file(&dir, *real)).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000 + i as u64)).unwrap();
    }
    drop(c);
    let c = PreviewCache::with_disk(1 << 26, &dir, 1 << 30);
    let d = c.disk().unwrap();
    let before = d.size();
    // the oldest file is protected under one name only
    d.keep_last([pairs[0].1]);
    d.set_budget(before * 3 / 4);
    d.prune();
    let target = before * 3 / 4 / 5 * 4;
    assert!(d.size() <= target && d.size() + before / 9 > target, "no further than needed: {} of {target}", d.size());
    assert_eq!((d.size(), counted_again(&dir)), (stored(&dir), stored(&dir)));
    let there = |k: Hash128| file(&dir, k).exists();
    assert!(there(pairs[0].0) && there(pairs[0].1), "protected by the alias: both stay");
    assert!(!there(pairs[1].0) && !there(pairs[1].1), "the oldest unprotected goes whole");
    assert!(pairs.iter().all(|(r, a)| there(*r) == there(*a)), "no file is left under one name");
}

#[test]
fn saving_does_not_wait_for_a_count_and_the_count_takes_it_in() {
    let (c, dir) = cache("claimed");
    let d = c.disk().unwrap();
    assert!(d.claim_count(), "as while another thread counts");
    pair(&c, "a", &picture(1));
    assert_eq!(d.known_size(), None, "saved without walking the folder");
    d.count_ended();
    assert_eq!(d.size(), stored(&dir));
}

#[test]
fn a_count_beside_writes_ends_right() {
    let (c, dir) = cache("beside");
    std::thread::scope(|s| {
        for t in 0..3u8 {
            let c = &c;
            s.spawn(move || {
                for i in 0..40u8 {
                    let (a, alias) = pair(c, &format!("{t}-{}", i % 10), &picture(t * 40 + i));
                    if i % 7 == 0 {
                        c.disk().unwrap().remove(a);
                    } else if i % 11 == 0 {
                        c.disk().unwrap().remove(alias);
                    }
                }
            });
        }
        // (far under its budget, a prune only counts the folder again)
        for _ in 0..40 {
            c.disk().unwrap().prune();
        }
    });
    assert_eq!(c.disk().unwrap().size(), stored(&dir));
}

#[test]
fn a_name_being_asked_about_can_still_be_replaced() {
    let (c, dir) = cache("asking");
    let (a, _) = pair(&c, "a", &picture(1));
    let held = share::open_to_ask(&file(&dir, a)).unwrap();
    let next = picture(2);
    c.put_at(c.generation(), a, next.clone());
    drop(held);
    assert!(holds(&dir, a, &next));
}

#[test]
fn what_is_saved_replaced_or_deleted_during_the_count_is_counted() {
    let (c, dir) = cache("during");
    let d = c.disk().unwrap();
    assert!(d.claim_count(), "as the count in the background");
    let (a, _) = pair(&c, "a", &picture(1));
    let (b, b_alias) = pair(&c, "b", &picture(2));
    let (one, _) = pair(&c, "one", &picture(3));
    let during = c.clone();
    // (after the folder was listed and asked, before it is summed)
    *d.during_count.lock().unwrap() = Some(Box::new(move || {
        pair(&during, "new", &picture(4));
        during.put_at(during.generation(), a, picture(5));
        let d = during.disk().unwrap();
        d.remove(b);
        d.remove(b_alias);
        d.remove(one);
    }));
    let size = d.size();
    assert!(file(&dir, key("new")).exists() && !file(&dir, b).exists(), "the changes were made during it");
    assert_eq!((size, d.size()), (stored(&dir), stored(&dir)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nothing_is_let_go_before_the_size_is_counted() {
    let (c, dir) = cache("uncounted");
    let d = c.disk().unwrap();
    d.set_budget(1);
    assert!(d.claim_count(), "as a count that never finishes");
    let first: Vec<_> = (0..3).map(|i| pair(&c, &format!("p{i}"), &picture(i))).collect();
    assert!(first.iter().all(|(r, a)| file(&dir, *r).exists() && file(&dir, *a).exists()), "far over the limit, nothing goes");
    d.count_ended();
    d.size();
    pair(&c, "later", &picture(9));
    assert!(first.iter().all(|(r, _)| !file(&dir, *r).exists()), "counted: the next save cleans up");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cleanup_stopped_between_two_names_keeps_the_picture_and_the_count() {
    let (c, dir) = cache("stopped");
    let d = c.disk().unwrap();
    d.size();
    let (a, alias) = pair(&c, "a", &picture(1));
    let len = d.size();
    d.set_budget(1);
    d.deletions_left.store(1, std::sync::atomic::Ordering::Relaxed);
    d.prune();
    let left: Vec<_> = [a, alias].into_iter().filter(|k| file(&dir, *k).exists()).collect();
    assert_eq!(left.len(), 1);
    assert_eq!((d.size(), stored(&dir), counted_again(&dir)), (len, len, len));
    assert!(PreviewCache::with_disk(1 << 26, &dir, 1 << 30).get(left[0]).is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A latest picture kept with a record is still one more name of its picture's file, and the record is
/// the one of that picture, also in the next session.
#[test]
fn a_latest_picture_with_a_record_is_linked_and_keeps_its_record() {
    let (c, dir) = cache("record");
    for (seed, record) in [(1, &b"first"[..]), (2, &b"second"[..])] {
        let img = picture(seed);
        assert!(c.put_at(c.generation(), key("real"), img.clone()));
        assert!(c.put_latest_with(c.generation(), key("alias"), key("real"), img.clone(), true, Some(record)));
        assert!(holds(&dir, key("alias"), &img));
        assert!(one_file(&file(&dir, key("alias")), &file(&dir, key("real"))));
        let next = PreviewCache::with_disk(1 << 26, &dir, 1 << 30);
        assert_eq!(next.get_latest_with(key("alias")).and_then(|(_, r)| r).as_deref(), Some(record));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
