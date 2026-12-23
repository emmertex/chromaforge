//! A view of several sources ([`Filter::any_of`]): a photo is in it when it is in one of them, each photo once.
//!
//! Scenarios:
//! - Given two collections that share a photo, then the view lists it once.
//! - Given a collection set, a smart collection and a collection, then the view holds what each holds alone.
//! - Given two folders, one inside the other, each with its own subfolders setting, then each photo once.
//! - The rest of the filter narrows the whole view; a term naming a gone collection holds nothing.
//! - Following an edit gives what asking again gives.
//! - A filter without terms is saved as before.

use crate::*;

fn photo(c: &mut Catalog, path: &str, rating: u8) -> PhotoId {
    let id = c.alloc_photo_id();
    let name = path.rsplit('/').next().unwrap_or(path);
    let mut p = Photo::new(id, Source::File { path: path.into() }, name, "JPEG", 4, 3, "2026-01-01");
    p.rating = rating;
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

fn album(c: &mut Catalog, name: &str, parent: Option<AlbumId>, folder: bool, photos: Vec<PhotoId>) -> AlbumId {
    let id = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album { parent, folder, photos, ..Album::new(id, name) } }).unwrap();
    id
}

fn smart(c: &mut Catalog, name: &str, rules: Filter) -> AlbumId {
    let id = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(rules)), ..Album::new(id, name) } }).unwrap();
    id
}

fn of_albums(ids: &[AlbumId]) -> Filter {
    Filter { any_of: ids.iter().map(|a| SourceTerm { album: Some(*a), ..Default::default() }).collect(), ..Default::default() }
}

fn sorted(mut v: Vec<PhotoId>) -> Vec<PhotoId> {
    v.sort();
    v
}

#[test]
fn two_collections_that_share_a_photo_list_it_once() {
    let mut c = Catalog::new();
    let p: Vec<PhotoId> = (0..4).map(|i| photo(&mut c, &format!("/p/{i}.jpg"), 0)).collect();
    let a = album(&mut c, "A", None, false, vec![p[0], p[1]]);
    let b = album(&mut c, "B", None, false, vec![p[1], p[2]]);
    let got = c.query(&of_albums(&[a, b]), &Sort::default());
    assert_eq!(sorted(got.clone()), vec![p[0], p[1], p[2]], "the photos of both, the shared one once, not the photo in neither");
    assert_eq!(got.len(), 3);
    assert_eq!(c.count(&of_albums(&[a, b])), 3, "the count is the union's");
}

#[test]
fn a_set_a_smart_collection_and_a_collection_each_hold_what_they_hold_alone() {
    let mut c = Catalog::new();
    let p: Vec<PhotoId> = (0..5).map(|i| photo(&mut c, &format!("/p/{i}.jpg"), if i == 3 { 5 } else { 0 })).collect();
    let set = album(&mut c, "Trips", None, true, vec![]);
    album(&mut c, "Paris", Some(set), false, vec![p[0]]);
    album(&mut c, "Rome", Some(set), false, vec![p[1]]);
    let five = smart(&mut c, "Five stars", Filter { rating: 5, ..Default::default() });
    let plain = album(&mut c, "Plain", None, false, vec![p[2]]);
    let alone = |c: &Catalog, a| sorted(c.query(&Filter { album: Some(a), ..Default::default() }, &Sort::default()));
    let mut want: Vec<PhotoId> = [alone(&c, set), alone(&c, five), alone(&c, plain)].concat();
    want.sort();
    want.dedup();
    assert_eq!(want, vec![p[0], p[1], p[2], p[3]], "the set's two collections, the smart collection's match and the collection");
    assert_eq!(sorted(c.query(&of_albums(&[set, five, plain]), &Sort::default())), want);
}

#[test]
fn two_folders_one_inside_the_other_list_each_photo_once_with_their_own_subfolder_setting() {
    let mut c = Catalog::new();
    let top = photo(&mut c, "/lib/2022/a.jpg", 0);
    let below = photo(&mut c, "/lib/2022/10/b.jpg", 0);
    let deeper = photo(&mut c, "/lib/2022/10/20/c.jpg", 0);
    let elsewhere = photo(&mut c, "/lib/2023/d.jpg", 0);
    let folder = |path: &str, only: bool| SourceTerm { library_folder: Some(path.into()), library_folder_only: only, ..Default::default() };
    // 2022 by itself, 2022/10 with its subfolders: 2022/10/20 comes in through 2022/10, `top` through 2022
    let f = Filter { any_of: vec![folder("/lib/2022", true), folder("/lib/2022/10", false)], ..Default::default() };
    assert_eq!(sorted(c.query(&f, &Sort::default())), vec![top, below, deeper]);
    // both with subfolders: the inner one adds nothing, and nothing is listed twice
    let f = Filter { any_of: vec![folder("/lib/2022", false), folder("/lib/2022/10", false)], ..Default::default() };
    let got = c.query(&f, &Sort::default());
    assert_eq!(got.len(), 3);
    assert!(!got.contains(&elsewhere));
    // both by themselves: the photos directly in each
    let f = Filter { any_of: vec![folder("/lib/2022", true), folder("/lib/2022/10", true)], ..Default::default() };
    assert_eq!(sorted(c.query(&f, &Sort::default())), vec![top, below]);
}

#[test]
fn the_rest_of_the_filter_narrows_the_whole_view_and_a_gone_collection_holds_nothing() {
    let mut c = Catalog::new();
    let p: Vec<PhotoId> = (0..3).map(|i| photo(&mut c, &format!("/p/{i}.jpg"), i as u8 * 2)).collect();
    let a = album(&mut c, "A", None, false, vec![p[0], p[1]]);
    let b = album(&mut c, "B", None, false, vec![p[2]]);
    let rated = Filter { rating: 2, ..of_albums(&[a, b]) };
    assert_eq!(sorted(c.query(&rated, &Sort::default())), vec![p[1], p[2]], "two stars or more, in A or B");
    let gone = of_albums(&[a, AlbumId(u64::MAX)]);
    assert_eq!(sorted(c.query(&gone, &Sort::default())), vec![p[0], p[1]], "the gone collection adds nothing and fails nothing");
    let none = Filter { any_of: vec![SourceTerm { only_none: true, ..Default::default() }], ..Default::default() };
    assert!(c.query(&none, &Sort::default()).is_empty(), "a term of no photo holds nothing");
    let listed = Filter {
        any_of: vec![SourceTerm { only: vec![p[2]], ..Default::default() }, SourceTerm { album: Some(a), ..Default::default() }],
        ..Default::default()
    };
    assert_eq!(sorted(c.query(&listed, &Sort::default())), p, "a list of photos joins a collection");
    let picks = Filter { any_of: vec![SourceTerm { flag: Some(Flag::Pick), ..Default::default() }], ..Default::default() };
    c.apply(Op::SetFlag { id: p[2], flag: Flag::Pick }).unwrap();
    assert_eq!(c.query(&picks, &Sort::default()), vec![p[2]]);
    for p in c.photos() {
        assert_eq!(picks.matches(p, &c), c.query(&picks, &Sort::default()).contains(&p.id), "one photo asked alone agrees with the query");
    }
}

#[test]
fn following_an_edit_gives_what_asking_again_gives() {
    let mut c = Catalog::new();
    let p: Vec<PhotoId> = (0..3).map(|i| photo(&mut c, &format!("/p/{i}.jpg"), 0)).collect();
    let a = album(&mut c, "A", None, false, vec![p[0]]);
    let five = smart(&mut c, "Five", Filter { rating: 5, ..Default::default() });
    let f = of_albums(&[a, five]);
    let was = c.query(&f, &Sort::default());
    let rev = c.revision;
    c.apply(Op::SetRating { id: p[2], rating: 5 }).unwrap();
    let touched = c.touched_since(rev).unwrap();
    let followed = c.follow(&was, &touched, &f, &Sort::default(), None);
    assert_eq!(followed, c.query(&f, &Sort::default()));
    assert_eq!(sorted(followed), vec![p[0], p[2]], "the photo that came to match the smart collection joins the view");
}

#[test]
fn a_filter_without_terms_is_saved_as_before_and_one_with_terms_comes_back() {
    let plain = serde_json::to_value(Filter::default()).unwrap();
    assert!(plain.get("anyOf").is_none(), "no new key in saved filters");
    let f = Filter {
        any_of: vec![SourceTerm { library_folder: Some("/x".into()), library_folder_only: true, ..Default::default() }],
        ..Default::default()
    };
    let back: Filter = serde_json::from_value(serde_json::to_value(&f).unwrap()).unwrap();
    assert_eq!(back, f);
}
