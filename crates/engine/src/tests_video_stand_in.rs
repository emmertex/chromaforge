//! A video whose file is not on this device (device sync at Thumbnails) shows the synced thumbnail as its poster, and
//! says plainly that it can't be played.

use std::path::PathBuf;

use lcc_catalog::{MediaKind, Op, Photo, PhotoId, Source, VideoMeta};
use lcc_video::test_util::write_clip;
use serde_json::json;

use crate::Session;
use crate::media::{RenderJob, StandIn};

/// A synced video (its file is on no disk) and its library folder.
struct Synced {
    s: Session,
    dir: lcc_testkit::TempDir,
    id: PhotoId,
}

impl Synced {
    fn new(tag: &str) -> Synced {
        let dir = lcc_testkit::TempDir::new(&format!("lcc-video-stand-in-{tag}"));
        let mut s = Session::new().with_fs();
        s.media.smart_dir = Some(crate::smart::dir(&dir));
        s.media.thumb_dir = Some(crate::smart::thumb_dir(&dir));
        s.media.attach_disk_cache(&dir.join("cache"), 1 << 30);
        let path = dir.join("Synced").join("clip.mp4").to_string_lossy().to_string();
        let mut p = Photo::new(PhotoId(1), Source::File { path }, "clip.mp4", "MP4", 64, 48, "");
        p.kind = MediaKind::Video;
        p.video = Some(VideoMeta {
            duration: 1.0,
            fps_num: 30,
            fps_den: 1,
            width: 64,
            height: 48,
            codec: "h264".into(),
            has_audio: false,
            poster_time: None,
            trim_in: 0.0,
            trim_out: None,
        });
        let id = p.id;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        Synced { s, dir, id }
    }

    fn photo(&self) -> Photo {
        (**self.s.catalog.photo(self.id).unwrap()).clone()
    }

    fn file(&self) -> PathBuf {
        self.dir.join("Synced").join("clip.mp4")
    }

    /// The thumbnail device sync brought: a light grey picture.
    fn thumbnail_arrives(&mut self) {
        let path = crate::smart::sharded_file_path(&crate::smart::thumb_dir(&self.dir), &self.photo());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let img = lcc_raster::Rgb32f::filled(64, 48, [0.6; 3]);
        std::fs::write(&path, crate::smart::encode_as(&img, None, &crate::smart::THUMB).unwrap()).unwrap();
        self.s.media.note_arrived(self.id);
    }

    /// The video's file: a dark clip.
    fn file_arrives(&mut self) {
        std::fs::create_dir_all(self.file().parent().unwrap()).unwrap();
        write_clip(&self.file(), 64, 48, 30, |_| 40, &[]);
        self.s.media.note_arrived(self.id);
        self.s.media.forget(self.id);
    }

    fn grid(&mut self) -> RenderJob {
        self.s.thumb_job(self.id, 256).unwrap()
    }
}

/// The brightness of what `job` renders, and what backed it.
fn run(s: &mut Session, job: RenderJob) -> Result<(u8, StandIn), String> {
    let r = job.run();
    s.accept(&r);
    let image = r.rendered?.image;
    let middle = image.data[image.data.len() / 2 + image.width / 2][0];
    Ok((middle, r.loaded.map_or(StandIn::Own, |l| l.stand_in)))
}

#[test]
fn a_video_with_only_a_synced_thumbnail_shows_it_in_the_grid_and_the_loupe() {
    let mut v = Synced::new("thumb");
    v.thumbnail_arrives();
    let job = v.grid();
    let (grey, from) = run(&mut v.s, job).expect("the grid's poster");
    assert!(grey > 150, "the thumbnail's grey: {grey}");
    assert_eq!(from, StandIn::SyncThumb);
    let job = v.s.loupe_job(v.id, 1200, 900, true).unwrap();
    assert!(run(&mut v.s, job).expect("the loupe's poster, with no error").0 > 150);
}

#[test]
fn a_thumbnail_that_arrives_later_is_shown() {
    let mut v = Synced::new("later");
    let job = v.grid();
    assert!(run(&mut v.s, job).is_err(), "nothing to show yet");
    v.thumbnail_arrives();
    let job = v.grid();
    assert!(run(&mut v.s, job).expect("the thumbnail").0 > 150);
}

#[test]
fn the_file_that_arrives_later_takes_the_thumbnails_place() {
    let mut v = Synced::new("file");
    v.thumbnail_arrives();
    let job = v.grid();
    let (asked, kept) = (job.key, job.cache.clone());
    let made = job.run();
    v.s.accept(&made);
    assert!(made.rendered.is_ok(), "{:?}", made.rendered.err());
    let stand_in = made.loaded.map(|l| l.backing()).unwrap();
    let under_stand_in = kept.map(|c| c.under(Some(crate::media::Made::of(stand_in)))).unwrap();
    v.file_arrives();
    let job = v.grid();
    assert_ne!(job.key, asked, "the cell asks again");
    assert_ne!(job.cache.as_ref().unwrap().asked(), under_stand_in, "the thumbnail's picture is not kept as the video's");
    let (dark, from) = run(&mut v.s, job).expect("the video's own poster");
    assert!(dark < 80, "the clip's dark frame: {dark}");
    assert_eq!(from, StandIn::Own);
    // a file that is there and damaged is not stood in for: the video placeholder, as ever
    std::fs::write(v.file(), b"not a movie").unwrap();
    v.s.media.forget(v.id);
    v.s.media.rendered.clear();
    let job = v.grid();
    assert_eq!(run(&mut v.s, job).map(|r| r.1), Ok(StandIn::Own));
}

#[test]
fn playing_a_video_whose_file_is_gone_says_so_plainly() {
    let mut v = Synced::new("play");
    v.thumbnail_arrives();
    v.s.execute("library.select", &json!({"ids": [v.id.0], "active": v.id.0})).unwrap();
    for (command, params) in [
        ("video.play", json!({})),
        ("video.togglePlay", json!({})),
        ("video.stepFrame", json!({"delta": 1})),
        ("video.seek", json!({"time": 0.5})),
        ("video.setTrim", json!({"in": 0.1})),
        ("video.resetTrim", json!({})),
        ("video.setPoster", json!({"time": 0.5})),
        ("video.captureFrame", json!({})),
    ] {
        let e = v.s.execute(command, &params).expect_err(command).to_string();
        // (no sync here: only a video sync never brought "isn't on this device", `a_synced_video_shows_its_thumbnail_…`)
        assert!(e.contains("File not found") && !e.contains("on this device"), "{command}: {e}");
        assert!(!e.contains("No such file") && !e.contains("I/O"), "{command}: {e}");
    }
    assert!(v.s.execute("video.get", &json!({})).is_ok(), "the clip's facts need no file");
}

/// A video of this device's own whose drive is unplugged keeps the grid thumbnail made while it was there, in the next
/// launch too; with a smart preview it is drawn from that, and the kept one is found again when the drive is back.
#[test]
fn a_video_whose_drive_is_unplugged_keeps_its_thumbnail() {
    for smart in [false, true] {
        let mut v = Synced::new(if smart { "drive-smart" } else { "drive" });
        v.file_arrives();
        if smart {
            let r = v.s.execute("library.smartPreviews", &json!({"ids": [v.id.0]})).unwrap();
            assert_eq!(r["built"], 1, "{r}");
        }
        let away = v.dir.join("unplugged.mp4");
        // (a launch: nothing in memory, the cache on disk)
        let launch = |v: &mut Synced| {
            let mut s = Session::new().with_fs();
            s.media.smart_dir = Some(crate::smart::dir(&v.dir));
            s.media.thumb_dir = Some(crate::smart::thumb_dir(&v.dir));
            s.media.attach_disk_cache(&v.dir.join("cache"), 1 << 30);
            s.catalog.apply(Op::AddPhoto { photo: Box::new(v.photo()) }).unwrap();
            v.s = s;
        };
        launch(&mut v);
        let job = v.grid();
        let kept = job.cache.as_ref().unwrap().asked();
        let (dark, from) = run(&mut v.s, job).expect("the clip's poster");
        assert!(dark < 80 && from == StandIn::Own, "{dark} {from:?}");
        let (cache, t) = (v.s.media.rendered.clone(), std::time::Instant::now());
        while cache.saved_dims(kept).is_none() {
            assert!(t.elapsed() < std::time::Duration::from_secs(30), "kept on disk");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        std::fs::rename(v.file(), &away).unwrap();
        launch(&mut v);
        v.s.media.availability.exists(&v.file().to_string_lossy());
        let job = v.grid();
        if !smart {
            assert_eq!(job.cache.as_ref().unwrap().asked(), kept, "the kept thumbnail is asked for");
        }
        let (dark, _) = run(&mut v.s, job).expect("a thumbnail while the drive is away");
        assert!(dark < 80, "smart {smart}: {dark}");

        std::fs::rename(&away, v.file()).unwrap();
        launch(&mut v);
        assert_eq!(v.grid().cache.as_ref().unwrap().asked(), kept, "smart {smart}: found again");
    }
}

/// The keeper builds a clip's proxies from the file alone: with the file gone, not from the thumbnail standing in.
#[test]
fn a_smart_preview_is_not_built_from_the_videos_thumbnail() {
    let mut v = Synced::new("build");
    v.thumbnail_arrives();
    let r = v.s.execute("library.smartPreviews", &json!({"ids": [v.id.0]})).unwrap();
    assert_eq!(r["built"], 0, "{r}");
    assert!(!crate::smart::sharded_file_path(&crate::smart::dir(&v.dir), &v.photo()).exists());
}
