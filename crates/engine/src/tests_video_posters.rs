//! Video import facts and poster thumbnails (M14.2 import side, M14.3) on synthetic H.264 clips
//! made in-test (filmcraft-h264enc + Mp4Writer, as `crates/video/tests/clips.rs` does).

use std::path::Path;

use lcc_catalog::{MediaKind, Op};
use serde_json::json;

use crate::Session;

/// The test's folder in Temp, removed when the test ends.
fn temp_dir(tag: &str) -> lcc_testkit::TempDir {
    lcc_testkit::TempDir::new(&format!("lcc-video-posters-{tag}"))
}

use lcc_video::test_util::write_clip;

fn mean(img: &lcc_raster::Rgba8) -> f64 {
    let n = img.data.len().max(1) as f64;
    img.data.iter().map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>() / (3.0 * n)
}

fn import_one(s: &mut Session, path: &Path) -> lcc_catalog::PhotoId {
    let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    s.catalog.photos().next().unwrap().id
}

#[test]
fn import_fills_video_meta_dims_date_and_gps_in_one_undo_step() {
    let dir = temp_dir("import");
    let clip = dir.join("clip.mp4");
    write_clip(&clip, 64, 48, 30, |_| 120, &[("©day", "2026-05-01T10:20:30+02:00"), ("©xyz", "+48.8584+002.2945/")]);
    let mut s = Session::new().with_fs();
    let id = import_one(&mut s, &clip);
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.kind, MediaKind::Video);
    assert_eq!((p.width, p.height), (64, 48));
    let v = p.video.as_ref().expect("video meta");
    assert_eq!((v.width, v.height, v.codec.as_str(), v.has_audio), (64, 48, "h264", false));
    assert!((v.duration - 1.0).abs() < 0.05, "{}", v.duration);
    assert_eq!(v.fps(), Some(30.0));
    assert!(p.duration.is_some_and(|d| (d - 1.0).abs() < 0.05));
    assert_eq!(p.captured.as_deref(), Some("2026-05-01T10:20:30+02:00"));
    let (la, lo) = p.meta.gps.expect("gps");
    assert!((la - 48.8584).abs() < 1e-3 && (lo - 2.2945).abs() < 1e-3);
    // the whole-file hash, streamed: same as hashing the bytes at once (duplicates and Copy verification)
    let bytes = std::fs::read(&clip).unwrap();
    assert_eq!(p.content_hash.as_deref(), Some(lcc_preview::hash_bytes(&bytes).to_string().as_str()));
    assert_eq!(p.sha1.as_deref(), Some(lcc_hash::sha1_bytes(&bytes).to_hex().as_str()));
    // a byte-identical copy is a duplicate by content
    std::fs::copy(&clip, dir.join("copy.mp4")).unwrap();
    let r = s.execute("library.import", &json!({"paths": [dir.join("copy.mp4").to_string_lossy()]})).unwrap();
    assert_eq!(r["duplicates"][0]["reason"], "content", "{r}");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.len(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn video_dates_normalise_to_the_catalog_form() {
    assert_eq!(crate::files::video_date("2026-05-01T10:20:30Z").as_deref(), Some("2026-05-01T10:20:30+00:00"));
    assert_eq!(crate::files::video_date("2026-05-01T10:20:30+0200").as_deref(), Some("2026-05-01T10:20:30+02:00"));
    assert_eq!(crate::files::video_date("2026-05-01").as_deref(), Some("2026-05-01T00:00:00"));
    // a file whose only date is a year keeps the year it is, not an invented day; a zero date is none
    assert_eq!(crate::files::video_date("2026").as_deref(), Some("2026"));
    assert_eq!(crate::files::video_date("1900-01-01"), None);
    assert_eq!(crate::files::video_date("0000-00-00"), None);
    assert_eq!(crate::files::video_date("garbage"), None);
    assert_eq!(crate::files::video_date(""), None);
}

#[test]
fn thumbnail_is_the_graded_poster_and_a_new_poster_invalidates_it() {
    let dir = temp_dir("thumb");
    let clip = dir.join("ramp.mp4");
    // dark first half, bright second half: the default poster (10 %) is dark
    write_clip(&clip, 64, 48, 30, |k| if k < 15 { 60 } else { 200 }, &[]);
    let mut s = Session::new().with_fs();
    let id = import_one(&mut s, &clip);
    let thumb = |s: &mut Session| {
        let job = s.thumb_job(id, 256).unwrap();
        assert!(matches!(job.source, crate::media::SourceRef::Video { .. } | crate::media::SourceRef::Loaded(_)));
        let r = job.run();
        s.accept(&r);
        r.rendered.unwrap().image
    };
    let base = thumb(&mut s);
    assert_eq!(base.width * 3, base.height * 4, "the clip's aspect");
    let base_mean = mean(&base);

    // graded: +1 EV brightens the poster
    let mut d = (*s.catalog.photo(id).unwrap().develop).clone();
    d.light.exposure = 1.0;
    s.commit("Exposure", Op::SetDevelop { id, settings: std::sync::Arc::new(d), label: "Exposure".into(), edited: None }).unwrap();
    let brighter = mean(&thumb(&mut s));
    assert!(brighter > base_mean + 10.0, "{base_mean} → {brighter}");
    s.execute("edit.undo", &json!({})).unwrap();

    // a poster in the bright half: a new key, a new (brighter) thumbnail
    let k0 = s.thumb_job(id, 256).unwrap().cache.unwrap().asked();
    s.commit("Set Poster Frame", Op::SetVideoPoster { id, time: Some(0.8) }).unwrap();
    let k1 = s.thumb_job(id, 256).unwrap().cache.unwrap().asked();
    assert_ne!(k0, k1);
    let later = mean(&thumb(&mut s));
    assert!(later > base_mean + 20.0, "{base_mean} → {later}");
    // the loupe shows the same graded poster frame
    let loupe = s.loupe_job(id, 400, 300, true).unwrap().run().rendered.unwrap().image;
    assert!((mean(&loupe) - later).abs() < 8.0, "{} vs {later}", mean(&loupe));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_clip_imports_and_shows_a_placeholder() {
    let dir = temp_dir("corrupt");
    let clip = dir.join("broken.mov");
    std::fs::write(&clip, b"\0\0\0\x18ftypqt  garbage that is not a movie").unwrap();
    let mut s = Session::new().with_fs();
    let id = import_one(&mut s, &clip);
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.kind, MediaKind::Video);
    assert!(p.video.is_none());
    let r = s.thumb_job(id, 256).unwrap().run();
    let img = r.rendered.expect("a placeholder, not an error").image;
    assert!(img.width >= 16 && img.height >= 9);
    // a truncated real clip too
    let good = dir.join("good.mp4");
    write_clip(&good, 64, 48, 10, |_| 100, &[]);
    let bytes = std::fs::read(&good).unwrap();
    std::fs::write(dir.join("cut.mp4"), &bytes[..bytes.len() / 2]).unwrap();
    assert!(crate::media::video_poster(&dir.join("cut.mp4").to_string_lossy(), None, 128).is_ok());
    // a missing file is an error (offline), not a placeholder
    assert!(crate::media::video_poster(&dir.join("gone.mp4").to_string_lossy(), None, 128).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #672: a phone's MP4 often has its date only in `mvhd` (QuickTime CreateDate, UTC),
/// and a clip with no date at all takes the file's date, as photos do.
#[test]
fn undated_clips_take_the_movie_header_or_the_file_date() {
    let dir = temp_dir("mvhd-date");
    let clip = dir.join("phone.mp4");
    write_clip(&clip, 64, 48, 10, |_| 100, &[]);
    let mut bytes = std::fs::read(&clip).unwrap();
    let at = bytes.windows(4).position(|w| w == b"mvhd").unwrap();
    assert_eq!(bytes[at + 4], 0, "version 0 movie header");
    // 2026-05-01T10:20:30Z in seconds since 1904
    bytes[at + 8..at + 12].copy_from_slice(&3_860_475_630u32.to_be_bytes());
    std::fs::write(&clip, &bytes).unwrap();
    let mut s = Session::new().with_fs();
    let id = import_one(&mut s, &clip);
    // in this computer's zone, so it sorts by clock time among the photos taken with it
    let captured = s.catalog.photo(id).unwrap().captured.clone().unwrap();
    let d = lcc_meta::DateTime::parse_iso(&captured).unwrap();
    assert!(d.offset_minutes.is_some(), "{captured}");
    assert_eq!(d.unix_seconds(), 1_777_630_830, "{captured}");

    // a clip with no movie header is dated by its file time in this computer's zone, like every
    // other undated file (the zone-less UTC string it used to get sorted hours off among photos)
    let bare = dir.join("bare.mp4");
    write_clip(&bare, 64, 48, 10, |_| 100, &[]);
    let mtime = std::fs::metadata(&bare).unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let mut s = Session::new().with_fs();
    let id = import_one(&mut s, &bare);
    assert_eq!(s.catalog.photo(id).unwrap().captured.as_deref(), Some(lcc_catalog::dates::local(mtime as i64).unwrap().as_str()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn trimmed_clip_without_a_chosen_poster_shows_a_frame_inside_the_trim() {
    // dark first half, bright second half: the untrimmed default poster (10 %, 0.1 s) is dark; with
    // the trim starting at 0.6 s the default poster is pulled into the trim, and the grid thumbnail
    // must show that bright frame, the same time `video.get` reports
    let dir = temp_dir("trimposter");
    let clip = dir.join("ramp.mp4");
    write_clip(&clip, 64, 48, 30, |k| if k < 15 { 60 } else { 200 }, &[]);
    let mut s = Session::new().with_fs();
    let id = import_one(&mut s, &clip);
    let thumb = |s: &mut Session| {
        let job = s.thumb_job(id, 256).unwrap();
        let key = job.cache.as_ref().unwrap().asked();
        let r = job.run();
        s.accept(&r);
        (key, mean(&r.rendered.unwrap().image))
    };
    let (k0, dark) = thumb(&mut s);
    s.commit("Trim", Op::SetVideoTrim { id, trim_in: 0.6, trim_out: None }).unwrap();
    let (k1, bright) = thumb(&mut s);
    assert_ne!(k0, k1, "a trim that moves the default poster is new pixels");
    assert!(bright > dark + 20.0, "{dark} → {bright}");
    let v = s.catalog.photo(id).unwrap().video.clone().unwrap();
    assert_eq!(v.poster_time, None);
    assert!(lcc_video::poster_time(v.duration, v.trim_in, v.trim_out, v.poster_time) >= 0.6);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn catalog_poster_fraction_is_the_decoders() {
    // the catalog (L3) cannot depend on the decoder crate, so it keeps its own copy of the constant
    assert_eq!(lcc_catalog::DEFAULT_POSTER_FRACTION, lcc_video::DEFAULT_POSTER_FRACTION);
    for d in [0.0, 1.0, 37.5] {
        let m = lcc_catalog::VideoMeta {
            duration: d,
            fps_num: 30,
            fps_den: 1,
            width: 8,
            height: 6,
            codec: "h264".into(),
            has_audio: false,
            trim_in: 0.0,
            trim_out: None,
            poster_time: None,
        };
        assert_eq!(m.default_poster_time(), lcc_video::default_poster_time(d));
    }
}

/// The facts `lcc_video::probe` gives for a decodable 25 fps clip of `duration` seconds.
fn probed(duration: f64) -> lcc_video::VideoInfo {
    lcc_video::VideoInfo {
        duration,
        fps_num: 25,
        fps_den: 1,
        width: 320,
        height: 240,
        codec: "h264".into(),
        has_audio: true,
        created: None,
        gps: None,
        rotation: 0,
        hdr: false,
        decodable: true,
        coded_width: 320,
        coded_height: 240,
        par_num: 1,
        par_den: 1,
        interlaced: false,
    }
}

#[test]
fn import_and_first_use_probe_accept_the_same_clips() {
    // import (`apply_video_info`) and the first-use probe (`VideoInfo::from_probe`) are one conversion:
    // a clip is catalogued as a playable video exactly when the probe would accept it. Before, import
    // catalogued an undecodable clip or one with duration 0 or no frame rate, and every trim and poster
    // time of it was then refused as outside a zero-length clip.
    let cases: Vec<(&str, lcc_video::VideoInfo)> = vec![
        ("ok", probed(2.0)),
        ("shortest", probed(f64::MIN_POSITIVE)),
        ("zero duration", probed(0.0)),
        ("negative duration", probed(-1.0)),
        ("nan duration", probed(f64::NAN)),
        ("infinite duration", probed(f64::INFINITY)),
        ("no rate numerator", lcc_video::VideoInfo { fps_num: 0, ..probed(2.0) }),
        ("no rate denominator", lcc_video::VideoInfo { fps_den: 0, ..probed(2.0) }),
        ("undecodable", lcc_video::VideoInfo { decodable: false, codec: "vp8".into(), ..probed(2.0) }),
    ];
    for (what, v) in cases {
        let mut info = crate::media::ProbeInfo::default();
        crate::files::apply_video_info(&mut info, &v);
        let accepted = crate::video::VideoInfo::from_probe(&v);
        assert_eq!(info.video.is_some(), accepted.is_ok(), "{what}: {accepted:?}");
        if let (Some(m), Ok(a)) = (&info.video, &accepted) {
            assert_eq!(m, &a.to_meta(), "{what}");
            assert!(m.validate().is_ok() && m.duration > 0.0, "{what}");
        }
    }
    // a clip not catalogued as playable still imports with the container's own size and duration
    let mut info = crate::media::ProbeInfo::default();
    crate::files::apply_video_info(&mut info, &lcc_video::VideoInfo { decodable: false, ..probed(2.0) });
    assert_eq!((info.width, info.height, info.duration, info.video.is_none()), (320, 240, Some(2.0), true));
}

#[test]
fn a_clip_of_no_length_has_no_duration() {
    // `info.duration` follows the rule the stream facts do: finite and above zero. A zero (or less) is not a length a
    // listing should show or a sort should rank by
    for (what, d, want) in [
        ("zero", 0.0, None),
        ("negative zero", -0.0, None),
        ("negative", -1.0, None),
        ("nan", f64::NAN, None),
        ("infinite", f64::INFINITY, None),
        ("negative infinite", f64::NEG_INFINITY, None),
        ("smallest", f64::MIN_POSITIVE, Some(f64::MIN_POSITIVE)),
        ("ordinary", 2.0, Some(2.0)),
    ] {
        let mut info = crate::media::ProbeInfo::default();
        crate::files::apply_video_info(&mut info, &probed(d));
        assert_eq!(info.duration, want, "{what}");
        assert_eq!(info.duration.is_some(), info.video.is_some(), "{what}: a length is recorded for exactly the clips that are playable");
    }
}

#[test]
fn a_clips_location_is_kept_only_when_it_is_on_the_earth() {
    let gps_of = |gps: (f64, f64)| {
        let mut info = crate::media::ProbeInfo::default();
        crate::files::apply_video_info(&mut info, &lcc_video::VideoInfo { gps: Some(gps), ..probed(2.0) });
        info.meta.gps
    };
    // the edges themselves are places; a hair past them are not
    for kept in [(90.0, 0.0), (-90.0, 0.0), (0.0, 180.0), (0.0, -180.0), (90.0, 180.0), (-90.0, -180.0), (0.0, 0.0), (48.8584, 2.2945)] {
        assert_eq!(gps_of(kept), Some(kept), "{kept:?}");
    }
    let (bad_lat, bad_lon) = (
        [90.0001, -90.0001, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300],
        [180.0001, -180.0001, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300],
    );
    for b in bad_lat {
        assert_eq!(gps_of((b, 0.0)), None, "latitude {b}");
    }
    for b in bad_lon {
        assert_eq!(gps_of((0.0, b)), None, "longitude {b}");
    }
    // (a longitude is valid out to 180, a latitude only to 90)
    assert_eq!(gps_of((0.0, 120.0)), Some((0.0, 120.0)));
    assert_eq!(gps_of((120.0, 0.0)), None);
    let mut info = crate::media::ProbeInfo::default();
    crate::files::apply_video_info(&mut info, &probed(2.0));
    assert_eq!(info.meta.gps, None, "a clip with no location has none");
}
