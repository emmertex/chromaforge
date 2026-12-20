//! How fast one edit reaches a big selection's thumbnails (`cargo test -p lcc-ui-egui bulk_edit_timing -- --ignored
//! --nocapture`): 400 photos selected, Auto Sync on, one exposure change. Prints the time until every thumbnail on
//! screen shows the new settings and until every selected photo's thumbnail does.

use std::time::{Duration, Instant};

use lcc_catalog::{Op, PhotoId};
use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);
const PHOTOS: usize = 400;

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

fn keys(h: &Headless, ids: &[PhotoId]) -> Vec<Option<u64>> {
    ids.iter().map(|id| h.app.renderer.thumb(*id).map(|t| t.key)).collect()
}

#[test]
#[ignore = "a measurement, not a check"]
fn bulk_edit_timing() {
    let mut s = lcc_engine::Session::with_demo();
    let base: Vec<lcc_catalog::Photo> = s.catalog.photos().map(|p| (**p).clone()).collect();
    let mut n = 0;
    while s.catalog.len() < PHOTOS {
        let mut p = base[n % base.len()].clone();
        p.id = s.catalog.alloc_photo_id();
        p.file_name = format!("COPY{n:05}.JPG");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        n += 1;
    }
    let mut h = Headless::new(LccApp::new(s, Services { png: None, ..Default::default() }), [1600.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"module": "library", "view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let ids: Vec<PhotoId> = h.app.session.visible_cloned();
    exec(&mut h, "library.select", json!({"ids": ids.iter().map(|i| i.0).collect::<Vec<_>>(), "active": ids[0].0}));
    exec(&mut h, "develop.autoSync", json!({"on": true}));
    h.settle(Duration::from_secs(300));
    let before = keys(&h, &ids);
    let visible: Vec<usize> = (0..ids.len()).filter(|i| before[*i].is_some()).collect();
    let t0 = Instant::now();
    exec(&mut h, "develop.set", json!({"control": "light.exposure", "value": 0.7}));
    let (mut on_screen, mut all) = (None, None);
    let (mut steps, mut last_changed) = (0, 0);
    while t0.elapsed() < Duration::from_secs(300) && all.is_none() {
        h.step();
        let now = keys(&h, &ids);
        let changed = (0..ids.len()).filter(|i| now[*i].is_some() && now[*i] != before[*i]).count();
        if changed != last_changed {
            eprintln!("TRACE {:?} step {} (clock {:.2}s): {changed} of {} pictures are new", t0.elapsed(), steps, h.time(), ids.len());
            last_changed = changed;
        }
        steps += 1;
        if on_screen.is_none() && visible.iter().all(|i| now[*i] != before[*i]) {
            on_screen = Some(t0.elapsed());
        }
        if (0..ids.len()).all(|i| now[i].is_some() && now[i] != before[i]) {
            all = Some(t0.elapsed());
        }
    }
    let done = keys(&h, &ids).iter().zip(&before).filter(|(a, b)| a.is_some() && a != b).count();
    eprintln!(
        "TIMING {} photos ({} on screen): every thumbnail on screen new after {:?}; all {} new after {:?}",
        ids.len(),
        visible.len(),
        on_screen,
        done,
        all
    );
}
