use std::path::PathBuf;
use std::sync::Arc;

use lcc_catalog::PhotoId;
use lcc_preview::{Hash128, PreviewCache};
use lcc_raster::Rgba8;

use super::scaled;
use crate::Session;
use crate::media::RenderJob;

const RED: [u8; 4] = [200, 20, 20, 255];
const BLUE: [u8; 4] = [20, 20, 200, 255];

fn demo() -> (Session, PhotoId) {
    let mut s = Session::with_demo();
    s.media.phone_thumbs = false;
    let id = s.active().unwrap();
    (s, id)
}

/// The job as the computer's grid asks for it.
fn grid_job(s: &mut Session, id: PhotoId, edge: usize) -> RenderJob {
    let mut job = s.thumb_job(id, edge).unwrap();
    s.use_stored_sources(&mut job);
    job
}

fn asked(s: &mut Session, id: PhotoId, edge: usize) -> Hash128 {
    s.thumb_job(id, edge).unwrap().cache.unwrap().asked()
}

fn flat(w: usize, h: usize, colour: [u8; 4]) -> Arc<Rgba8> {
    Arc::new(Rgba8 { width: w, height: h, data: vec![colour; w * h] })
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lcc-thumb-source-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn the_512_wins_over_a_smaller_thumbnail_stored_too() {
    let (mut s, id) = demo();
    let (small, full) = (asked(&mut s, id, 256), asked(&mut s, id, 512));
    s.media.rendered.put(small, flat(256, 171, RED));
    s.media.rendered.put(full, flat(512, 342, BLUE));
    let job = grid_job(&mut s, id, 256);
    let r = job.run();
    assert!(r.loaded.is_none(), "nothing decoded");
    let img = r.rendered.unwrap().image;
    assert_eq!((img.width, img.data[0]), (256, BLUE));
    // a job that did not ask for it keeps the computer's rule: its own size
    assert_eq!(s.thumb_job(id, 256).unwrap().run().rendered.unwrap().image.data[0], RED);
}

#[test]
fn a_large_preview_serves_a_thumbnail_and_nothing_scaled_is_stored() {
    let (mut s, id) = demo();
    assert!(s.loupe_job(id, 800, 800, true).unwrap().run().rendered.is_ok());
    let job = grid_job(&mut s, id, 256);
    let r = job.run();
    assert!(r.loaded.is_none(), "made from the large preview");
    let img = r.rendered.unwrap().image;
    assert_eq!(img.width.max(img.height), 256);
    let (small, full) = (asked(&mut s, id, 256), asked(&mut s, id, 512));
    assert!(!s.media.rendered.has(small) && !s.media.rendered.has(full));
    // Build Previews' job still renders the 512 px one and keeps it
    assert!(s.thumb_job(id, 512).unwrap().run().loaded.is_some());
    assert!(s.media.rendered.has(full));
}

#[test]
fn another_look_hdr_and_too_small_pictures_are_not_a_source() {
    let (mut s, id) = demo();
    assert!(s.thumb_job(id, 512).unwrap().run().rendered.is_ok());
    assert!(s.loupe_job(id, 800, 800, true).unwrap().run().rendered.is_ok());
    s.execute("develop.set", &serde_json::json!({"values": {"light.exposure": 0.8}})).unwrap();
    assert!(grid_job(&mut s, id, 256).run().loaded.is_some(), "the edited photo renders its own look");
    // never enlarged: a 200 px view serves no 256 px cell
    s.execute("develop.set", &serde_json::json!({"values": {"light.exposure": -0.8}})).unwrap();
    assert!(s.loupe_job(id, 200, 200, true).unwrap().run().rendered.is_ok());
    assert_eq!(grid_job(&mut s, id, 256).stored_only().run().rendered.err().as_deref(), Some(crate::NOT_STORED));
    let k = asked(&mut s, id, 384);
    s.media.rendered.put(k, flat(384, 256, RED));
    // an HDR photo's large preview is not looked at (its 384 px thumbnail still is)
    let sdr = grid_job(&mut s, id, 256).stored.unwrap().others.len();
    let mut job = s.thumb_job(id, 256).unwrap();
    let mut hdr = (*job.settings).clone();
    hdr.hdr.enabled = true;
    job.settings = Arc::new(hdr);
    s.use_stored_sources(&mut job);
    assert_eq!((sdr, job.stored.unwrap().others.len()), (2, 1));
    // and a phone keeps its own rule
    s.media.phone_thumbs = true;
    assert!(grid_job(&mut s, id, 256).stored.is_none());
}

#[test]
fn a_file_cut_short_falls_back_to_the_raw_and_the_512_stays_out_of_memory() {
    let (mut s, id) = demo();
    let dir = temp("cut");
    let full = asked(&mut s, id, 512);
    let write = || {
        let c = PreviewCache::with_disk(64 << 20, &dir, 64 << 20);
        c.put(full, flat(512, 342, BLUE));
    };
    write();
    // whole: scaled from disk, and the 512 px picture is not kept in memory beside the small one
    s.media.rendered = Arc::new(PreviewCache::with_disk(64 << 20, &dir, 64 << 20));
    let r = grid_job(&mut s, id, 256).run();
    assert!(r.loaded.is_none());
    assert_eq!(r.rendered.unwrap().image.width, 256);
    assert!(s.media.rendered.get_in_memory(full).is_none());
    // cut short: the job renders from the original, with no error
    let hex = full.to_string();
    let file = dir.join(&hex[..2]).join(format!("{hex}.{}", lcc_preview::disk::EXT));
    let bytes = std::fs::read(&file).unwrap();
    std::fs::write(&file, &bytes[..bytes.len() - 40]).unwrap();
    s.media.rendered = Arc::new(PreviewCache::with_disk(64 << 20, &dir, 64 << 20));
    let r = grid_job(&mut s, id, 256).run();
    assert!(r.loaded.is_some(), "rendered");
    assert!(r.rendered.is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn scaling_mixes_in_linear_light_and_never_enlarges() {
    // black and white stripes one pixel wide: half the light, which is well above half the code value
    let data = (0..64 * 64).map(|i| if i % 2 == 0 { [0, 0, 0, 255] } else { [255, 255, 255, 255] }).collect();
    let big = Rgba8 { width: 64, height: 64, data };
    let small = scaled(&big, 16).unwrap();
    assert!((180..=196).contains(&small.data[8 * 16 + 8][0]), "{:?}", small.data[8 * 16 + 8]);
    assert_eq!(scaled(&big, 128).unwrap().width, 64);
}
