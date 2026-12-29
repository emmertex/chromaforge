use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn fake_tiles() -> u16 {
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(256, 256, image::Rgba([220, 30, 30, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let png = png.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::new(s.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                }
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\n\r\n", png.len()).as_bytes());
                let _ = s.write_all(&png);
            });
        }
    });
    port
}

fn demo() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.settle(SETTLE);
    h
}

fn run(h: &mut Headless, id: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": id, "params": params}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    r["result"].clone()
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn map_on_fake_tiles() -> Headless {
    let port = fake_tiles();
    let mut h = demo();
    run(&mut h, "module.map", json!({}));
    run(
        &mut h,
        "map.addServer",
        json!({"name": "Fake", "url": format!("http://127.0.0.1:{port}/{{z}}/{{x}}/{{y}}.png"), "attribution": "© Fake Tiles"}),
    );
    run(&mut h, "map.view", json!({"lat": 48.85, "lon": 2.35, "zoom": 12}));
    h.settle(SETTLE);
    h
}

#[test]
fn tiles_draw_with_attribution_and_pins_cluster() {
    let mut h = map_on_fake_tiles();
    let img = h.snapshot(T);
    let canvas = widget(&h, "map:canvas").expect("the map canvas is on screen");
    assert!(widget(&h, "view:module:map").is_some() && widget(&h, "map:attribution").is_some() && widget(&h, "map:side").is_some());
    let p = canvas.center() + egui::vec2(-150.0, 120.0);
    let c = img.pixels[p.y as usize * img.width() + p.x as usize];
    assert!(c.r() > 180 && c.g() < 80 && c.b() < 80, "tile pixel {c:?}");
    let v = run(&mut h, "map.view", json!({}));
    assert!(v["tiles"]["loaded"].as_u64().unwrap() > 0, "{v}");
    assert_eq!(v["attribution"], "© Fake Tiles");

    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    run(&mut h, "map.geotag", json!({"ids": [ids[0], ids[1]], "lat": 48.8566, "lon": 2.3522}));
    run(&mut h, "map.geotag", json!({"ids": [ids[2]], "lat": 48.8600, "lon": 2.3400}));
    run(&mut h, "map.view", json!({"lat": 48.858, "lon": 2.346, "zoom": 15}));
    h.settle(SETTLE);
    let v = run(&mut h, "map.view", json!({}));
    assert_eq!(v["pins"].as_array().unwrap().len(), 2, "{v}");
    run(&mut h, "map.view", json!({"zoom": 6}));
    h.settle(SETTLE);
    let v = run(&mut h, "map.view", json!({}));
    let pins = v["pins"].as_array().unwrap();
    assert_eq!(pins.len(), 1, "{v}");
    assert_eq!(pins[0]["ids"].as_array().unwrap().len(), 3);
    h.request("ui.clickWidget", json!({"id": format!("map:pin:{}", pins[0]["ids"][0])}), T);
    h.settle(SETTLE);
    assert_eq!(h.app.session.selection.ids.len(), 3);
    let v = run(&mut h, "map.fit", json!({}));
    assert!(v["zoom"].as_f64().unwrap() > 10.0, "{v}");
    run(&mut h, "map.view", json!({"lat": 48.85, "lon": 2.35, "zoom": 12}));
    assert_eq!(run(&mut h, "map.view", json!({"zoomBy": 1}))["zoom"].as_f64(), Some(13.0));
    assert_eq!(run(&mut h, "map.view", json!({"zoomBy": -2}))["zoom"].as_f64(), Some(11.0));
    assert_eq!(run(&mut h, "map.view", json!({"zoomBy": -100}))["zoom"].as_f64(), Some(1.0), "clamped");
}

#[test]
fn dragging_from_the_filmstrip_and_moving_pins_geotags() {
    let mut h = map_on_fake_tiles();
    let id = h.app.session.visible_cloned()[0].0;
    assert!(h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).unwrap().meta.gps.is_none());
    let canvas = widget(&h, "map:canvas").unwrap();
    assert!(widget(&h, &format!("film:{id}")).is_some(), "the filmstrip shows the photo");
    let to = canvas.center();
    let r = h.request("ui.dragWidget", json!({"id": format!("film:{id}"), "toX": to.x, "toY": to.y, "steps": 12}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let gps = h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).unwrap().meta.gps.expect("dropped on the map: geotagged");
    assert!((gps.0 - 48.85).abs() < 0.01 && (gps.1 - 2.35).abs() < 0.01, "{gps:?}");
    let r = h.request("ui.dragWidget", json!({"id": format!("map:pin:{id}"), "dx": 100.0, "dy": 0.0, "steps": 12}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let moved = h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).unwrap().meta.gps.unwrap();
    assert!(moved.1 > gps.1 + 0.005 && (moved.0 - gps.0).abs() < 0.005, "{gps:?} → {moved:?}");
    run(&mut h, "edit.undo", json!({}));
    assert_eq!(h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).unwrap().meta.gps, Some(gps));
    run(&mut h, "map.geotagAt", json!({"ids": [id], "x": to.x, "y": to.y}));
}

#[test]
fn saved_locations_filter_and_tracks() {
    let dir = lcc_testkit::TempDir::new("lcc-map-ui");
    let mut h = map_on_fake_tiles();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    run(&mut h, "map.geotag", json!({"ids": [ids[0]], "lat": 48.8566, "lon": 2.3522}));
    run(&mut h, "map.saveLocation", json!({"name": "Home", "lat": 48.8566, "lon": 2.3522, "radius": 300, "private": true}));
    run(&mut h, "map.filter", json!({"filter": "location:Home"}));
    h.settle(SETTLE);
    let v = run(&mut h, "map.view", json!({}));
    assert_eq!(v["filter"], "location:Home");
    assert_eq!(v["pins"].as_array().unwrap().len(), 1);
    let r = h.request("engine.execute", json!({"command": "map.filter", "params": {"filter": "location:Nowhere"}}), T);
    assert_eq!(r["ok"], false);
    run(&mut h, "map.filter", json!({"filter": "untagged"}));
    h.settle(SETTLE);
    assert!(run(&mut h, "map.view", json!({}))["pins"].as_array().unwrap().is_empty());
    run(&mut h, "map.filter", json!({"filter": "all"}));
    let r = run(&mut h, "map.search", json!({"query": "home"}));
    assert_eq!(r["found"], "savedLocation");
    let r = h.request("engine.execute", json!({"command": "map.search", "params": {"query": "Paris"}}), T);
    assert_eq!(r["ok"], false, "{r}");
    std::fs::create_dir_all(&dir).unwrap();
    let gpx = dir.join("walk.gpx");
    std::fs::write(
        &gpx,
        r#"<gpx><trk><trkseg><trkpt lat="46.0" lon="7.0"><time>2026-05-01T10:00:00Z</time></trkpt>
        <trkpt lat="46.01" lon="7.02"><time>2026-05-01T10:10:00Z</time></trkpt></trkseg></trk></gpx>"#,
    )
    .unwrap();
    let r = run(&mut h, "map.loadTrack", json!({"path": gpx.to_string_lossy()}));
    assert_eq!((r["points"].as_u64(), r["timed"].as_bool()), (Some(2), Some(true)));
    let v = run(&mut h, "map.view", json!({}));
    assert!((v["lat"].as_f64().unwrap() - 46.005).abs() < 0.01, "{v}");
    h.settle(SETTLE);
    let _ = h.snapshot(T);
    for (cmd, p) in [
        ("map.loadTrack", json!({"path": "/no/such.gpx"})),
        ("map.view", json!({"lat": 1000})),
        ("map.style", json!({"id": "nope"})),
        ("map.addServer", json!({"name": "x", "url": "ftp://x", "attribution": "a"})),
        ("map.geocoder", json!({"provider": "magic"})),
        ("map.lookup", json!({})),
    ] {
        let r = h.request("engine.execute", json!({"command": cmd, "params": p}), T);
        assert_eq!(r["ok"], false, "{cmd}: {r}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hostile_map_json_is_sanitized() {
    use super::{MapPrefs, MapUi};
    let nums = ["0", "-0", "1e308", "-1e308", "90.0001", "-180.5", "1e-320", "22", "99999999999999999999", "-1"];
    let servers = [
        r#"[]"#,
        r#"[{"id":"x","name":"x","url":"file:///etc/passwd","attribution":"","maxZoom":19}]"#,
        r#"[{"id":"","name":"","url":"https://t/{z}/{x}/{y}.png","attribution":"","maxZoom":255}]"#,
        r#"[{"id":"osm","name":"dup","url":"https://t/{z}/{x}/{y}.png","attribution":"a","maxZoom":19,"kind":"satellite"}]"#,
        r#"{"not":"a list"}"#,
    ];
    let mut n = 0;
    for (i, lat) in nums.iter().enumerate() {
        for lon in nums.iter().step_by(3) {
            for zoom in nums.iter().skip(i % 3).step_by(2) {
                for (k, sv) in servers.iter().enumerate() {
                    let style = ["osm", "", "x", "\\u0000"][k % 4];
                    let text = format!(
                        r#"{{"lat":{lat},"lon":{lon},"zoom":{zoom},"style":"{style}","servers":{sv},"geocoder":"online","endpoint":"","onlineConsent":true,"cacheMb":{}}}"#,
                        nums[k]
                    );
                    let Ok(prefs) = serde_json::from_str::<MapPrefs>(&text) else { continue };
                    n += 1;
                    let mut m = MapUi { prefs, ..MapUi::default() };
                    m.sanitize();
                    let p = &m.prefs;
                    let max = f64::from(lcc_geo::mercator::MAX_ZOOM);
                    assert!(lcc_geo::LatLon::new(p.lat, p.lon).is_valid() && (1.0..=max).contains(&p.zoom), "{text}");
                    assert!(m.servers().iter().any(|s| s.id == p.style), "{text}");
                    assert!(p.servers.iter().all(|s| s.validate().is_ok()));
                    let _ = serde_json::to_string(p);
                }
            }
        }
    }
    assert!(n > 50, "only {n} variants parsed");
}

#[test]
#[ignore = "perf probe"]
fn map_50k_pins_frame_time() {
    use lcc_catalog::{Op, Photo, Source};
    use std::time::Instant;
    let port = fake_tiles();
    let mut h = demo();
    for i in 0..50_000u64 {
        let id = h.app.session.catalog.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: format!("/x/{i}.jpg") }, &format!("{i}.jpg"), "JPEG", 6000, 4000, "2026-01-01T00:00:00");
        let a = (i.wrapping_mul(2_654_435_761) % 10_000) as f64 / 10_000.0;
        let b = (i.wrapping_mul(40_503) % 10_007) as f64 / 10_007.0;
        p.meta.gps = Some((36.0 + 24.0 * a, -10.0 + 40.0 * b));
        h.app.session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    run(&mut h, "module.map", json!({}));
    run(&mut h, "map.addServer", json!({"name": "Fake", "url": format!("http://127.0.0.1:{port}/{{z}}/{{x}}/{{y}}.png"), "attribution": "© Fake"}));
    for zoom in [3.0, 5.0, 8.0, 12.0] {
        run(&mut h, "map.view", json!({"lat": 48.0, "lon": 10.0, "zoom": zoom}));
        h.settle(SETTLE);
        h.app.map.pins_cache = None;
        let t = Instant::now();
        let pins = h.app.map.pins(&mut h.app.session);
        let cluster_ms = t.elapsed().as_secs_f64() * 1e3;
        h.step();
        let frames = 30;
        let t = Instant::now();
        for _ in 0..frames {
            h.step();
        }
        let frame_ms = t.elapsed().as_secs_f64() * 1e3 / f64::from(frames);
        let t = Instant::now();
        for _ in 0..frames {
            drop(h.app.map.pins(&mut h.app.session));
        }
        let cached_us = t.elapsed().as_secs_f64() * 1e6 / f64::from(frames);
        println!(
            "map 50k zoom {zoom}: {} pins, {} drawn, cluster {cluster_ms:.1} ms, cached pins {cached_us:.1} µs, frame {frame_ms:.2} ms",
            pins.len(),
            h.app.map.drawn.len()
        );
    }
    run(&mut h, "module.library", json!({}));
    h.settle(SETTLE);
    let t = Instant::now();
    for _ in 0..30 {
        h.step();
    }
    println!("library 50k: frame {:.2} ms", t.elapsed().as_secs_f64() * 1e3 / 30.0);
}

#[test]
fn context_menu_geotags_where_it_was_opened() {
    let mut h = map_on_fake_tiles();
    let id = h.app.session.visible_cloned()[0].0;
    h.app.session.selection = lcc_engine::Selection::single(lcc_catalog::PhotoId(id));
    let canvas = widget(&h, "map:canvas").unwrap();
    let at = canvas.center() + egui::vec2(-120.0, -80.0);
    let r = h.request("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let item = widget(&h, "map:menu:geotag").expect("the context menu is open");
    for i in 1..=6 {
        let p = at + (item.center() - at) * (i as f32 / 6.0);
        h.request("ui.move", json!({"x": p.x, "y": p.y}), T);
        h.step();
    }
    assert!(widget(&h, "map:menu:geotag").is_some(), "the menu keeps its items under the pointer");
    let r = h.request("ui.clickWidget", json!({"id": "map:menu:geotag"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let gps = h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).unwrap().meta.gps.expect("geotagged from the menu");
    let want = super::view::screen_to_geo(&h.app.map, canvas, at);
    assert!((gps.0 - want.lat).abs() < 1e-4 && (gps.1 - want.lon).abs() < 1e-4, "{gps:?} vs {want:?}");
}

#[test]
fn a_long_press_opens_the_context_menu_where_it_was_pressed() {
    let mut h = map_on_fake_tiles();
    let canvas = widget(&h, "map:canvas").unwrap();
    let at = canvas.center() + egui::vec2(90.0, 60.0);
    let touch = |phase| egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos: at, force: None };
    h.events.push(touch(egui::TouchPhase::Start));
    h.events.push(egui::Event::PointerMoved(at));
    h.events.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    for _ in 0..90 {
        h.step();
    }
    h.events.push(touch(egui::TouchPhase::End));
    h.events.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.settle(SETTLE);
    let want = super::view::screen_to_geo(&h.app.map, canvas, at);
    let got = h.app.map.menu_at.expect("the long-press place is kept for the menu");
    assert!((got.lat - want.lat).abs() < 1e-6 && (got.lon - want.lon).abs() < 1e-6, "{got:?} vs {want:?}");
    assert!(widget(&h, "map:menu:geotag").is_some(), "the menu has its items");
}

#[test]
fn zooming_over_a_pin_keeps_zooming_and_suppresses_hover_preview() {
    let mut h = map_on_fake_tiles();
    let id = h.app.session.visible_cloned()[0].0;
    run(&mut h, "map.geotag", json!({"ids": [id], "lat": 48.85, "lon": 2.35}));
    h.settle(SETTLE);
    let pin = widget(&h, &format!("map:pin:{id}")).expect("the pin is on screen");
    let at = pin.center();
    h.events.push(egui::Event::PointerMoved(at));
    h.step();
    assert!(widget(&h, "map:hover").is_some(), "hovering a pin while idle shows its thumbnail preview");

    let z0 = h.app.map.prefs.zoom;
    h.events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, 200.0),
        phase: egui::TouchPhase::Move,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    assert!(h.app.map.prefs.zoom > z0 + 0.1, "scroll zooms in over a pin: {z0} -> {}", h.app.map.prefs.zoom);
    assert!(widget(&h, "map:hover").is_none(), "thumbnail preview is suppressed while zooming");

    for _ in 0..30 {
        h.step();
    }
    assert!(widget(&h, "map:hover").is_some(), "hover preview reappears when scroll zooming stops");

    let z1 = h.app.map.prefs.zoom;
    h.events.push(egui::Event::Zoom(0.5));
    h.step();
    assert!(h.app.map.prefs.zoom < z1 - 0.5, "trackpad pinch zooms out over a pin: {z1} -> {}", h.app.map.prefs.zoom);
    assert!(widget(&h, "map:hover").is_none(), "thumbnail preview is suppressed during pinch zoom");

    h.step();
    assert!(widget(&h, "map:hover").is_some(), "hover preview reappears when zooming stops");
}

#[test]
fn selecting_offscreen_photos_reveals_their_pins() {
    let mut h = map_on_fake_tiles();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    run(&mut h, "map.geotag", json!({"ids": [ids[0]], "lat": 48.8566, "lon": 2.3522}));
    run(&mut h, "map.geotag", json!({"ids": [ids[1]], "lat": -33.87, "lon": 151.21}));
    run(&mut h, "map.view", json!({"lat": 48.85, "lon": 2.35, "zoom": 12}));
    h.settle(SETTLE);
    run(&mut h, "library.select", json!({"ids": [ids[0]]}));
    h.settle(SETTLE);
    let v = run(&mut h, "map.view", json!({}));
    assert!((v["lat"].as_f64().unwrap() - 48.85).abs() < 0.01, "{v}");
    run(&mut h, "library.select", json!({"ids": [ids[1]]}));
    h.settle(SETTLE);
    let v = run(&mut h, "map.view", json!({}));
    assert!((v["lat"].as_f64().unwrap() + 33.87).abs() < 0.05 && (v["lon"].as_f64().unwrap() - 151.21).abs() < 0.05, "{v}");
    assert!((v["zoom"].as_f64().unwrap() - 12.0).abs() < 0.01, "reveal pans without zooming in: {v}");
    let v = run(&mut h, "map.reveal", json!({"force": true}));
    assert!((v["lat"].as_f64().unwrap() + 33.87).abs() < 0.05, "{v}");
    assert!(v["zoom"].as_f64().unwrap() > 12.0, "{v}");
    run(&mut h, "map.view", json!({"lat": 10.0, "lon": 10.0, "zoom": 5.0}));
    h.settle(SETTLE);
    run(&mut h, "library.select", json!({"ids": [ids[2]]}));
    h.settle(SETTLE);
    let v = run(&mut h, "map.view", json!({}));
    assert!((v["lat"].as_f64().unwrap() - 10.0).abs() < 0.01, "{v}");
    run(&mut h, "library.select", json!({"ids": []}));
    let v = run(&mut h, "map.reveal", json!({}));
    assert_eq!(v["lat"].as_f64().unwrap(), 10.0);
}

#[test]
fn the_side_panel_shows_and_edits_the_selection_metadata() {
    let mut h = map_on_fake_tiles();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    run(&mut h, "map.geotag", json!({"ids": ids, "lat": 48.8566, "lon": 2.3522}));
    run(&mut h, "library.select", json!({"ids": ids}));
    h.settle(SETTLE);
    for field in [
        "field:gps",
        "field:location",
        "field:city",
        "field:state",
        "field:country",
        "field:title",
        "field:headline",
        "field:caption",
        "field:keywords",
    ] {
        assert!(widget(&h, field).is_some(), "{field} is on the side panel");
    }
    h.request("ui.clickWidget", json!({"id": "field:city"}), T);
    h.settle(SETTLE);
    h.request("ui.text", json!({"text": "Paris"}), T);
    h.settle(SETTLE);
    h.request("ui.key", json!({"key": "Enter"}), T);
    h.settle(SETTLE);
    for id in ids {
        assert_eq!(h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).unwrap().meta.city, "Paris", "the edit reached every photo at the pin");
    }
    run(&mut h, "library.select", json!({"ids": []}));
    h.settle(SETTLE);
    assert!(widget(&h, "field:city").is_none(), "no fields without a selection");
}
#[test]
fn location_filter_filters_the_filmstrip() {
    let mut h = map_on_fake_tiles();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    run(&mut h, "map.geotag", json!({"ids": [ids[0]], "lat": 48.8566, "lon": 2.3522}));
    h.settle(SETTLE);
    let film = |h: &Headless, id: u64| widget(h, &format!("film:{id}")).is_some();
    assert!(film(&h, ids[0]) && film(&h, ids[1]), "no filter: every photo is in the strip");
    run(&mut h, "map.filter", json!({"filter": "untagged"}));
    h.settle(SETTLE);
    assert!(!film(&h, ids[0]) && film(&h, ids[1]), "Untagged hides the geotagged photo");
    run(&mut h, "map.filter", json!({"filter": "tagged"}));
    h.settle(SETTLE);
    assert!(film(&h, ids[0]) && !film(&h, ids[1]), "Tagged keeps only the geotagged photo");
    run(&mut h, "map.filter", json!({"filter": "visible"}));
    run(&mut h, "map.view", json!({"lat": 48.85, "lon": 2.35, "zoom": 12}));
    h.settle(SETTLE);
    assert!(film(&h, ids[0]) && !film(&h, ids[1]), "Visible on Map keeps the photo in view");
    run(&mut h, "map.view", json!({"lat": -33.87, "lon": 151.21, "zoom": 12}));
    h.settle(SETTLE);
    assert!(!film(&h, ids[0]) && !film(&h, ids[1]), "Visible on Map drops the photo out of view");
    run(&mut h, "map.filter", json!({"filter": "all"}));
    h.settle(SETTLE);
    assert!(film(&h, ids[0]) && film(&h, ids[1]), "None shows every photo again");
}

#[test]
fn info_and_key_boxes_follow_their_menu_toggles() {
    let mut h = map_on_fake_tiles();
    let cities = "1\tParis\tParis\t\t48.85\t2.35\tP\tPPLC\tFR\t\t11\n";
    let names = lcc_geo::geocode::GeoNames::parse(cities, Some("FR.11\tIle-de-France\n"), Some("FR\tFRA\t250\tFR\tFrance\n"));
    h.app.map.names = lcc_geo::geocode::GeoNamesCache::pinned(std::sync::Arc::new(names));
    h.app.map.centre_name = None;
    assert!(widget(&h, "map:info").is_none() && widget(&h, "map:key").is_none(), "both start hidden");
    assert_eq!(crate::menubar::checked(&h.app, "map.showInfo"), Some(false));

    run(&mut h, "map.showInfo", json!({}));
    run(&mut h, "map.showKey", json!({}));
    h.settle(SETTLE);
    assert_eq!(crate::menubar::checked(&h.app, "map.showInfo"), Some(true));
    assert_eq!(crate::menubar::checked(&h.app, "map.showKey"), Some(true));
    let canvas = widget(&h, "map:canvas").expect("canvas");
    for id in ["map:info", "map:key"] {
        let r = widget(&h, id).unwrap_or_else(|| panic!("{id} is drawn"));
        assert!(canvas.contains_rect(r), "{id} {r:?} inside {canvas:?}");
    }
    let rows: Vec<String> = h.app.map.info_rows().into_iter().map(|r| r.text).collect();
    assert!(rows.iter().any(|t| t.contains("Paris") && t.contains("France")), "{rows:?}");
    assert!(rows.iter().any(|t| t.contains("12.0")), "the zoom: {rows:?}");

    let saved = serde_json::to_string(&h.app.map.prefs).unwrap();
    let back: super::MapPrefs = serde_json::from_str(&saved).unwrap();
    assert!(back.show_info && back.show_key);
    assert!(!serde_json::from_str::<super::MapPrefs>("{}").unwrap().show_info, "off unless asked for");

    run(&mut h, "map.showInfo", json!({"on": false}));
    h.settle(SETTLE);
    assert!(widget(&h, "map:info").is_none() && widget(&h, "map:key").is_some());
}

/// The info box keeps the place it worked out for the centre until the centre moves, a lookup that found no name
/// included. A place-names download that finishes with the map standing still must make it ask again, or the box
/// stays empty until the user pans (`forget_centre_name`, called when a download's outcome is reported).
#[test]
fn info_box_reads_names_again_once_a_download_has_ended() {
    let mut h = map_on_fake_tiles();
    let place = |h: &mut Headless| h.app.map.info_rows().into_iter().map(|r| r.text).find(|t| t.contains("Paris"));
    h.app.map.centre_name = None;
    assert!(place(&mut h).is_none(), "no names yet, so no place");

    // the download finishes: the names are there now, but the centre has not moved
    let cities = "1\tParis\tParis\t\t48.85\t2.35\tP\tPPLC\tFR\t\t11\n";
    let names = lcc_geo::geocode::GeoNames::parse(cities, Some("FR.11\tIle-de-France\n"), Some("FR\tFRA\t250\tFR\tFrance\n"));
    h.app.map.names = lcc_geo::geocode::GeoNamesCache::pinned(std::sync::Arc::new(names));
    assert!(place(&mut h).is_none(), "the answer for this centre is kept until something says the names changed");

    h.app.map.forget_centre_name();
    let got = place(&mut h).expect("asked again, the box names the place without the map moving");
    assert!(got.contains("France"), "{got}");
}

#[test]
fn saved_locations_are_moved_resized_and_edited_on_the_map() {
    let mut h = map_on_fake_tiles();
    run(&mut h, "map.view", json!({"lat": 48.8566, "lon": 2.3522, "zoom": 16}));
    run(&mut h, "map.saveLocation", json!({"name": "Home", "lat": 48.8566, "lon": 2.3522, "radius": 100}));
    h.settle(SETTLE);
    let home = |h: &Headless| h.app.session.catalog.saved_location("Home").cloned().expect("Home is saved");
    assert!(widget(&h, "map:location:Home:centre").is_some(), "every saved location has a centre handle");
    assert!(widget(&h, "map:location:Home:radius").is_none(), "the radius handle shows on the active location only");

    let r = h.request("ui.dragWidget", json!({"id": "map:location:Home:centre", "dx": 80.0, "dy": 0.0, "steps": 12}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let moved = home(&h);
    assert!(moved.lon > 2.3522 + 0.0005 && (moved.lat - 48.8566).abs() < 0.0003, "{moved:?}");
    assert_eq!(moved.radius, 100.0);
    assert_eq!(h.app.map.active_location.as_deref(), Some("Home"), "the location just moved is the active one");

    let knob = widget(&h, "map:location:Home:radius").expect("the active location shows its radius handle");
    let r = h.request("ui.dragWidget", json!({"id": "map:location:Home:radius", "dx": 0.0, "dy": -40.0, "steps": 12}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let grown = home(&h);
    assert!(grown.radius > 120.0, "{grown:?} (knob was at {knob:?})");
    assert!((grown.lon - moved.lon).abs() < 1e-9, "resizing doesn't move it");

    run(&mut h, "edit.undo", json!({}));
    assert_eq!(home(&h).radius, 100.0);
    run(&mut h, "edit.undo", json!({}));
    assert!((home(&h).lon - 2.3522).abs() < 1e-9);
    h.settle(SETTLE);

    run(&mut h, "map.toggleLockMarkers", json!({}));
    h.settle(SETTLE);
    let before = home(&h);
    h.request("ui.dragWidget", json!({"id": "map:location:Home:centre", "dx": 60.0, "dy": 30.0, "steps": 12}), T);
    h.settle(SETTLE);
    assert_eq!(home(&h), before, "locked");
    run(&mut h, "map.toggleLockMarkers", json!({}));

    let canvas = widget(&h, "map:canvas").unwrap();
    let at = canvas.center() + egui::vec2(-200.0, 120.0);
    h.request("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}), T);
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "map:menu:newLocation"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let ed = h.app.map.editor.clone().expect("the Edit Location panel is open");
    let want = super::view::screen_to_geo(&h.app.map, canvas, at);
    assert!(ed.original.is_none() && (ed.centre.lat - want.lat).abs() < 1e-4 && (ed.centre.lon - want.lon).abs() < 1e-4, "{ed:?}");
    assert!(ed.radius >= 10.0, "a radius that suits the zoom: {}", ed.radius);
    assert!(widget(&h, "map:location:draft:centre").is_some() && widget(&h, "map:location:draft:radius").is_some(), "the draft has handles");
    assert_eq!(h.app.session.catalog.saved_locations().count(), 1, "nothing saved before Save");

    h.request("ui.dragWidget", json!({"id": "map:location:draft:radius", "dx": 0.0, "dy": -30.0, "steps": 10}), T);
    h.settle(SETTLE);
    assert!(h.app.map.editor.as_ref().unwrap().radius > ed.radius);
    assert_eq!(h.app.session.catalog.saved_locations().count(), 1);

    run(&mut h, "map.locationEditor", json!({"name": "home"}));
    h.request("ui.clickWidget", json!({"id": "button:mapLocationSave"}), T);
    h.settle(SETTLE);
    assert!(h.app.map.editor.as_ref().is_some_and(|e| e.error.is_some()), "the panel says why");
    assert_eq!(home(&h), before, "Home is untouched");
    run(&mut h, "map.locationEditor", json!({"name": "Work"}));
    h.request("ui.clickWidget", json!({"id": "button:mapLocationSave"}), T);
    h.settle(SETTLE);
    assert!(h.app.map.editor.is_none(), "saved: the panel closes");
    assert!(h.app.session.catalog.saved_location("Work").is_some());

    run(&mut h, "map.filter", json!({"filter": "location:Home"}));
    run(&mut h, "map.editLocation", json!({"name": "Home"}));
    run(&mut h, "map.locationEditor", json!({"name": "Casa", "private": true, "action": "save"}));
    assert!(h.app.session.catalog.saved_location("Home").is_none());
    let casa = h.app.session.catalog.saved_location("Casa").cloned().expect("renamed");
    assert!(casa.private && casa.radius == 100.0);
    assert_eq!(run(&mut h, "map.view", json!({}))["filter"], "location:Casa");
    run(&mut h, "map.editLocation", json!({"name": "Casa"}));
    run(&mut h, "map.locationEditor", json!({"name": "CASA", "action": "save"}));
    assert_eq!(h.app.session.catalog.saved_location("casa").map(|l| l.name.as_str()), Some("CASA"));
    run(&mut h, "map.editLocation", json!({"name": "Work"}));
    h.settle(SETTLE);
    h.request("ui.clickWidget", json!({"id": "button:mapLocationDelete"}), T);
    h.settle(SETTLE);
    assert!(h.app.session.catalog.saved_location("Work").is_none());
    run(&mut h, "edit.undo", json!({}));
    assert!(h.app.session.catalog.saved_location("Work").is_some());

    for (cmd, p) in [
        ("map.editLocation", json!({"name": "Nowhere"})),
        ("map.newLocation", json!({"lat": 1000})),
        ("map.locationEditor", json!({"action": "explode"})),
    ] {
        let r = h.request("engine.execute", json!({"command": cmd, "params": p}), T);
        assert_eq!(r["ok"], false, "{cmd}: {r}");
    }
    run(&mut h, "map.newLocation", json!({}));
    let r = h.request("engine.execute", json!({"command": "map.locationEditor", "params": {"radius": -5}}), T);
    assert_eq!(r["ok"], false, "{r}");
    run(&mut h, "map.locationEditor", json!({"action": "cancel"}));
    assert!(h.app.map.editor.is_none());
}

#[test]
fn photos_dropped_on_a_saved_location_in_the_list_take_its_centre() {
    let mut h = map_on_fake_tiles();
    run(&mut h, "map.saveLocation", json!({"name": "Home", "lat": 40.653957, "lon": -4.689763, "radius": 25}));
    h.settle(SETTLE);
    let id = h.app.session.visible_cloned()[0].0;
    assert!(h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).unwrap().meta.gps.is_none());
    let side = widget(&h, "map:side").expect("the side panel");
    h.request("ui.move", json!({"x": side.center().x, "y": side.center().y}), T);
    for _ in 0..30 {
        if widget(&h, "map:locationRow:Home").is_some_and(|r| side.contains(r.center())) {
            break;
        }
        h.request("ui.scroll", json!({"dy": -300.0}), T);
        h.settle(SETTLE);
    }
    let row = widget(&h, "map:locationRow:Home").expect("the location's row is on screen");
    let r = h.request("ui.dragWidget", json!({"id": format!("film:{id}"), "toX": row.center().x, "toY": row.center().y, "steps": 12}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let gps = h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).unwrap().meta.gps.expect("dropped on the row: geotagged");
    assert!((gps.0 - 40.653957).abs() < 1e-6 && (gps.1 + 4.689763).abs() < 1e-6, "{gps:?}");
    assert!(h.app.ui.dragging_photos.is_none(), "the drag ended");
    run(&mut h, "edit.undo", json!({}));
    assert!(h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).unwrap().meta.gps.is_none(), "one undo step");
}

fn scroll_side_to(h: &mut Headless, id: &str) -> egui::Rect {
    let side = widget(h, "map:side").expect("the side panel");
    h.request("ui.move", json!({"x": side.center().x, "y": side.center().y}), T);
    for _ in 0..30 {
        if let Some(r) = widget(h, id).filter(|r| side.contains_rect(*r)) {
            return r;
        }
        h.request("ui.scroll", json!({"dy": -300.0}), T);
        h.settle(SETTLE);
    }
    panic!("{id} never scrolled into the side panel");
}

#[test]
fn the_box_on_a_saved_location_row_shows_and_moves_the_selected_photos() {
    let mut h = map_on_fake_tiles();
    run(&mut h, "map.saveLocation", json!({"name": "Home", "lat": 40.653957, "lon": -4.689763, "radius": 25}));
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|i| i.0).collect();
    run(&mut h, "library.select", json!({"ids": [ids[0]]}));
    run(&mut h, "map.geotag", json!({"ids": [ids[0]], "lat": 40.653957, "lon": -4.689763}));
    let gps = |h: &Headless, id: u64| h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).and_then(|p| p.meta.gps);
    run(&mut h, "library.select", json!({"ids": ids}));
    h.settle(SETTLE);
    let l = run(&mut h, "map.locations", json!({}));
    assert_eq!(l["locations"][0]["selected"], 1, "{l}");
    scroll_side_to(&mut h, "map:locationHere:Home");
    let r = h.request("ui.clickWidget", json!({"id": "map:locationHere:Home"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.session.selection.ids.len(), 2, "the click hit the box, not the filmstrip");
    let g = gps(&h, ids[1]).expect("ticked: the selected photo is placed at the location");
    assert!((g.0 - 40.653957).abs() < 1e-6 && (g.1 + 4.689763).abs() < 1e-6, "{g:?}");
    assert_eq!(run(&mut h, "map.locations", json!({}))["locations"][0]["selected"], 2);
    assert_eq!(run(&mut h, "map.locations", json!({}))["locations"][0]["private"], false);
    scroll_side_to(&mut h, "map:locationHere:Home");
    h.request("ui.clickWidget", json!({"id": "map:locationHere:Home"}), T);
    h.settle(SETTLE);
    run(&mut h, "edit.undo", json!({}));
    assert!(gps(&h, ids[1]).is_none(), "one undo step");
    assert!(gps(&h, ids[0]).is_some(), "the photo that was already there keeps its position");
}

#[test]
fn a_grid_cell_badge_marks_photos_with_a_position_and_opens_the_map_on_them() {
    let mut h = map_on_fake_tiles();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    run(&mut h, "library.select", json!({"ids": [ids[0]]}));
    run(&mut h, "map.geotag", json!({"ids": [ids[0]], "lat": 48.8566, "lon": 2.3522}));
    run(&mut h, "map.view", json!({"lat": 10.0, "lon": 100.0, "zoom": 9}));
    run(&mut h, "library.select", json!({"ids": [ids[1]]}));
    run(&mut h, "module.library", json!({}));
    let r = h.request("ui.set", json!({"view": "squareGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let badge = format!("badge:gps:{}", ids[0]);
    assert!(widget(&h, &badge).is_some(), "the photo with a position has the badge");
    assert!(widget(&h, &format!("badge:gps:{}", ids[1])).is_none(), "the one without has none");
    let r = h.request("ui.clickWidget", json!({"id": badge}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.module, crate::module::ModuleId::Map, "the badge opens the Map");
    assert_eq!(h.app.session.selection.ids, vec![lcc_catalog::PhotoId(ids[0])], "on that photo");
    let c = h.app.map.centre();
    assert!((c.lat - 48.8566).abs() < 0.01 && (c.lon - 2.3522).abs() < 0.01, "centred on its pin: {c:?}");
    run(&mut h, "module.library", json!({}));
    run(&mut h, "view.gridCellStyle", json!({"badges": false}));
    h.settle(SETTLE);
    assert!(widget(&h, &format!("badge:gps:{}", ids[0])).is_none());
}

#[test]
fn a_pin_hover_card_steps_through_the_pins_photos_and_selects_one() {
    let mut h = map_on_fake_tiles();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "map.geotag", json!({"ids": ids, "lat": 48.85, "lon": 2.35}));
    run(&mut h, "library.select", json!({"ids": []}));
    h.settle(SETTLE);
    let pin = widget(&h, &format!("map:pin:{}", ids[0])).expect("the pin is on screen");
    h.events.push(egui::Event::PointerMoved(pin.center()));
    h.step();
    h.step();
    assert!(widget(&h, "map:hover").is_some(), "hovering the pin opens the card");
    let card = h.app.map.hover_card.clone().expect("the card's state");
    assert_eq!((card.ids.len(), card.index), (3, 0));
    let next = widget(&h, "map:hover:next").expect("a pin of three photos has arrows");
    let r = h.request("ui.clickWidget", json!({"id": "map:hover:next"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.map.hover_card.as_ref().map(|c| c.index), Some(1), "moving onto the card kept it; next: the second photo");
    assert!(widget(&h, "map:hover").is_some_and(|c| c.contains(next.center())));
    for _ in 0..2 {
        h.request("ui.clickWidget", json!({"id": "map:hover:prev"}), T);
        h.step();
    }
    assert_eq!(h.app.map.hover_card.as_ref().map(|c| c.index), Some(2));
    h.request("ui.clickWidget", json!({"id": "map:hover:photo"}), T);
    h.step();
    assert_eq!(h.app.session.selection.ids, vec![lcc_catalog::PhotoId(card.ids[2])]);
    let canvas = widget(&h, "map:canvas").expect("the canvas");
    h.events.push(egui::Event::PointerMoved(canvas.left_bottom() + egui::vec2(40.0, -40.0)));
    h.step();
    h.step();
    assert!(h.app.map.hover_card.is_none() && widget(&h, "map:hover").is_none(), "the card closes");
    run(&mut h, "map.geotag", json!({"ids": [ids[2]], "lat": 48.80, "lon": 2.20}));
    h.settle(SETTLE);
    let one = widget(&h, &format!("map:pin:{}", ids[2])).expect("the single pin");
    h.events.push(egui::Event::PointerMoved(one.center()));
    h.step();
    h.step();
    assert!(widget(&h, "map:hover").is_some() && widget(&h, "map:hover:next").is_none());
}

#[test]
fn one_filmstrip_click_centres_the_map_on_the_photo_and_keeps_the_zoom() {
    let mut h = map_on_fake_tiles();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    run(&mut h, "library.select", json!({"ids": [ids[0], ids[1]]}));
    run(&mut h, "map.geotag", json!({"ids": [ids[0]], "lat": 48.86, "lon": 2.37}));
    run(&mut h, "map.geotag", json!({"ids": [ids[1]], "lat": 40.42, "lon": -3.70}));
    run(&mut h, "library.select", json!({"ids": []}));
    run(&mut h, "map.filter", json!({"filter": "all"}));
    h.settle(SETTLE);
    let zoom = h.app.map.prefs.zoom;
    let near = |h: &Headless, lat: f64, lon: f64| {
        let c = h.app.map.centre();
        (c.lat - lat).abs() < 1e-4 && (c.lon - lon).abs() < 1e-4
    };
    let r = h.request("ui.clickWidget", json!({"id": format!("film:{}", ids[0])}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.map.glide.is_some(), "a pin a few hundred pixels away: the map glides");
    assert!(!near(&h, 48.86, 2.37), "not there in one frame");
    assert!(h.step_until(T, |h| h.app.map.glide.is_none()), "the glide ends");
    h.settle(SETTLE);
    assert!(near(&h, 48.86, 2.37), "centred on the photo: {:?}", h.app.map.centre());
    assert_eq!(h.app.map.prefs.zoom, zoom, "the zoom stays");
    assert_eq!(h.app.session.selection.ids, vec![lcc_catalog::PhotoId(ids[0])], "the click selects it too");
    h.request("ui.clickWidget", json!({"id": format!("film:{}", ids[1])}), T);
    h.step();
    assert!(h.app.map.glide.is_none() && near(&h, 40.42, -3.70), "Madrid from Paris at zoom 12: a jump");
    assert_eq!(h.app.map.prefs.zoom, zoom);
    h.request("ui.clickWidget", json!({"id": format!("film:{}", ids[2])}), T);
    h.settle(SETTLE);
    assert!(near(&h, 40.42, -3.70));
    let mut m = crate::map::MapUi::default();
    m.prefs.lat = 0.0;
    m.prefs.lon = 0.0;
    m.glide = Some(crate::map::Glide { from: (0.5, 0.5), to: (0.6, 0.5), start: 0.0, last: lcc_geo::LatLon::new(1.0, 1.0) });
    assert!(!crate::map::glide_step(&mut m, 0.1) && m.glide.is_none(), "a map moved by something else stops gliding");
}

#[test]
fn search_finds_saved_locations_whatever_the_accents_and_lists_several() {
    let mut h = map_on_fake_tiles();
    for (name, lat, lon) in [
        ("A\u{301}vila – Casa", 40.656, -4.700),
        ("A\u{301}vila – Finca", 40.700, -4.750),
        ("Madrid – Casa", 40.400, -3.700),
        ("Casa", 41.000, -3.000),
    ] {
        run(&mut h, "map.saveLocation", json!({"name": name, "lat": lat, "lon": lon, "radius": 50}));
    }
    let lat = |h: &mut Headless| run(h, "map.view", json!({}))["lat"].as_f64().unwrap();
    let r = run(&mut h, "map.search", json!({"query": "madrid"}));
    assert_eq!((r["found"].as_str(), r["name"].as_str()), (Some("savedLocation"), Some("Madrid – Casa")), "{r}");
    assert!((lat(&mut h) - 40.4).abs() < 1e-6);
    let r = run(&mut h, "map.search", json!({"query": "casa"}));
    assert_eq!(r["name"], "Casa", "{r}");
    for q in ["avila", "Ávila", "ÁVILA", "A\u{301}vila"] {
        let r = run(&mut h, "map.search", json!({"query": q}));
        assert_eq!(r["found"], "savedLocations", "{q:?}: {r}");
        assert_eq!(r["names"].as_array().unwrap().len(), 2, "{q:?}: {r}");
    }
    assert!((lat(&mut h) - 41.0).abs() < 1e-6);
    h.settle(SETTLE);
    let (list, search) = (widget(&h, "map:searchMatches").expect("matches listed"), widget(&h, "map:search").unwrap());
    assert!(list.top() >= search.bottom() && (list.right() - search.right()).abs() < 1.0, "{list:?} under {search:?}");
    let rows: Vec<egui::Rect> =
        ["A\u{301}vila – Casa", "A\u{301}vila – Finca"].iter().map(|n| widget(&h, &format!("map:searchMatch:{n}")).unwrap()).collect();
    assert!(rows.iter().all(|r| list.contains_rect(*r) && r.height() < 30.0), "{rows:?} in {list:?}");
    assert!(h.click_as_user("map:searchMatch:A\u{301}vila – Finca"));
    assert!((lat(&mut h) - 40.7).abs() < 1e-6);
    assert!(widget(&h, "map:searchMatches").is_none());
    assert!(h.app.map.location_matches.is_empty());
    run(&mut h, "map.search", json!({"query": "avila"}));
    h.settle(SETTLE);
    assert!(widget(&h, "map:searchMatches").is_some());
    h.request("ui.key", json!({"key": "Escape"}), T);
    h.settle(SETTLE);
    assert!(h.app.map.location_matches.is_empty());
    assert!((lat(&mut h) - 40.7).abs() < 1e-6);
    run(&mut h, "map.search", json!({"query": "avila"}));
    h.settle(SETTLE);
    assert!(widget(&h, "map:searchOnline").is_none());
    run(&mut h, "map.geocoder", json!({"endpoint": "http://127.0.0.1:9", "consent": true}));
    run(&mut h, "map.search", json!({"query": "avila"}));
    h.settle(SETTLE);
    let (list, online) = (widget(&h, "map:searchMatches").unwrap(), widget(&h, "map:searchOnline").expect("online row"));
    assert!(list.contains_rect(online), "{online:?} in {list:?}");
    assert!(h.click_as_user("map:searchOnline"));
    assert!(h.app.map.location_matches.is_empty());
    assert_eq!(run(&mut h, "map.search", json!({"query": "avila", "online": true}))["pending"], true);
    assert_eq!(h.app.ui.module, crate::module::ModuleId::Map);
}

#[test]
fn saved_location_names_that_would_overlap_are_left_out_until_there_is_room() {
    let mut h = map_on_fake_tiles();
    run(&mut h, "map.saveLocation", json!({"name": "Big place here", "lat": 40.656, "lon": -4.7050, "radius": 60}));
    run(&mut h, "map.saveLocation", json!({"name": "Small place here", "lat": 40.656, "lon": -4.6979, "radius": 30}));
    let shown = |h: &Headless, n: &str| widget(h, &format!("map:location:{n}:label")).is_some();
    run(&mut h, "map.view", json!({"lat": 40.656, "lon": -4.70, "zoom": 13}));
    h.settle(SETTLE);
    assert!(shown(&h, "Big place here") && !shown(&h, "Small place here"));
    let dot = widget(&h, "map:location:Small place here:centre").expect("its centre handle");
    h.request("ui.move", json!({"x": dot.center().x, "y": dot.center().y}), T);
    let tooltip = |h: &Headless| h.view.ctx.memory(|m| m.areas().visible_layer_ids().into_iter().any(|l| l.order == egui::Order::Tooltip));
    assert!(h.step_until(std::time::Duration::from_secs(5), tooltip), "a tooltip names the location");
    run(&mut h, "map.view", json!({"lat": 40.656, "lon": -4.70, "zoom": 16}));
    h.settle(SETTLE);
    assert!(shown(&h, "Big place here") && shown(&h, "Small place here"));
    h.app.map.active_location = Some("Small place here".into());
    run(&mut h, "map.view", json!({"lat": 40.656, "lon": -4.70, "zoom": 13}));
    h.settle(SETTLE);
    assert!(shown(&h, "Small place here") && !shown(&h, "Big place here"));
}

/// The Map module on fake tiles with the left edge switched on.
fn map_with_left_column() -> Headless {
    let mut h = map_on_fake_tiles();
    run(&mut h, "panel.toggle", json!({"edge": "left", "show": true}));
    h.settle(SETTLE);
    h
}

#[test]
fn the_left_column_shows_catalog_folders_and_collections_and_follows_the_edge_switch() {
    let mut h = map_with_left_column();
    let canvas_with = |h: &Headless| widget(h, "map:canvas").unwrap();
    let col = widget(&h, "map:left").expect("Map draws a left column");
    for p in ["catalog", "folders", "collections"] {
        assert!(widget(&h, &format!("classicPanel:{p}")).is_some(), "{p} is in the column");
    }
    assert!(widget(&h, "classicPanel:navigator").is_none(), "no Navigator yet");
    assert!(widget(&h, "button:leftBar-import").is_none() && widget(&h, "button:leftBar-export").is_none(), "no Import / Export bar");
    assert!(canvas_with(&h).left() >= col.right() - 0.5, "the map starts right of the column");
    run(&mut h, "panel.toggle", json!({"edge": "left", "show": false}));
    assert!(widget(&h, "map:left").is_none(), "hiding the left edge hides the column");
    assert!(canvas_with(&h).left() < col.right(), "the map takes the room back");
    run(&mut h, "panel.toggle", json!({"edge": "left", "show": true}));
    assert!(widget(&h, "map:left").is_some(), "showing it brings the column back");
}

#[test]
fn choosing_a_source_in_the_column_changes_the_photos_on_the_map() {
    let mut h = map_with_left_column();
    let all = h.app.session.visible_cloned().len();
    let r = h.request("ui.clickWidget", json!({"id": "source:picks"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let picks = h.app.session.visible_cloned().len();
    assert!(picks < all, "Picks shows fewer photos than All Photographs ({picks} vs {all})");
    let r = h.request("ui.clickWidget", json!({"id": "source:all"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.session.visible_cloned().len(), all);
}

#[test]
fn a_pin_still_drags_with_the_left_column_open() {
    let mut h = map_with_left_column();
    assert!(widget(&h, "map:left").is_some());
    let id = h.app.session.visible_cloned()[0].0;
    let canvas = widget(&h, "map:canvas").unwrap();
    let to = canvas.center();
    run(&mut h, "map.geotagAt", json!({"ids": [id], "x": to.x, "y": to.y}));
    h.settle(SETTLE);
    let gps = h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).unwrap().meta.gps.expect("geotagged");
    let r = h.request("ui.dragWidget", json!({"id": format!("map:pin:{id}"), "dx": 100.0, "dy": 0.0, "steps": 12}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let moved = h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).unwrap().meta.gps.unwrap();
    assert!(moved.1 > gps.1 + 0.005, "the pin dragged east: {gps:?} → {moved:?}");
}

#[test]
fn choosing_a_collection_in_the_column_changes_the_photos_on_the_map() {
    let mut h = map_with_left_column();
    let all = h.app.session.visible_cloned().len();
    let row =
        h.app.widgets.iter().map(|(w, _)| w.clone()).find(|w| w.starts_with("source:album:")).expect("the demo has a collection row in the column");
    let r = h.request("ui.clickWidget", json!({"id": row}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let shown = h.app.session.visible_cloned().len();
    assert!(shown > 0 && shown < all, "a collection shows its own photos ({shown} of {all})");
}

/// Column header hiding mode sets the left edge: column hidden + Auto Hide: a click at the window's left edge
/// reveals it; leaving hides it again.
#[test]
fn auto_hide_brings_the_maps_left_column_back_on_a_click_at_the_edge() {
    let mut h = map_with_left_column();
    run(&mut h, "panel.toggle", json!({"edge": "left", "show": false}));
    run(&mut h, "panel.autoHide", json!({"edge": "left", "on": true}));
    assert!(h.app.ui.auto_hide.left && !h.app.ui.auto_hide.right, "Auto Hide is set on the left edge only");
    assert!(widget(&h, "map:left").is_none(), "hidden: no column");
    h.request("ui.move", json!({"x": 1.0, "y": 450.0}), T);
    h.step();
    h.step();
    assert!(widget(&h, "map:left").is_none(), "hovering does not bring it back");
    h.request("ui.click", json!({"x": 1.0, "y": 450.0}), T);
    h.step();
    h.step();
    assert!(widget(&h, "map:left").is_some(), "a click at the left edge shows Map's column");
    h.request("ui.move", json!({"x": 900.0, "y": 450.0}), T);
    h.step();
    h.step();
    assert!(widget(&h, "map:left").is_none(), "leaving it hides the column again");
}

/// A Nominatim-like server on a local port: every request is counted and answered with one place. Returns the endpoint
/// (`…/reverse`) and the request counter.
fn fake_nominatim() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    fake_nominatim_replying(vec![200])
}

/// [`fake_nominatim`] where request `n` is answered with status `statuses[n]` (the last one repeats; anything but 200 is a
/// failure with no place).
fn fake_nominatim_replying(statuses: Vec<u16>) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let count = hits.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let mut r = BufReader::new(s.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let n = count.fetch_add(1, Ordering::SeqCst);
            let status = statuses.get(n).or(statuses.last()).copied().unwrap_or(500);
            let body = if status == 200 {
                r#"{"address": {"suburb": "Sub", "city": "Looked Up", "state": "S", "country": "C", "country_code": "fr"}}"#
            } else {
                "{}"
            };
            let _ = s.write_all(
                format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                    .as_bytes(),
            );
        }
    });
    (format!("http://127.0.0.1:{port}/reverse"), hits)
}

/// Step the app until its background map jobs are done (and their results applied).
fn finish_map_jobs(h: &mut Headless) {
    let t0 = std::time::Instant::now();
    while !h.app.map.jobs.is_empty() {
        assert!(t0.elapsed() < Duration::from_secs(30), "a map job never ended");
        std::thread::sleep(Duration::from_millis(20));
        h.step();
    }
    h.step();
}

/// Review of #2198: the Look Up button's online lookup asked the server about every selected photo with a position and
/// applied the answers over what was typed. It asks only about photos that have a field to fill, and keeps typed text.
#[test]
fn the_online_look_up_keeps_typed_text_and_only_asks_about_photos_with_something_to_fill() {
    let mut h = demo();
    run(&mut h, "module.map", json!({}));
    let ids: Vec<lcc_catalog::PhotoId> = h.app.session.visible_cloned().into_iter().take(2).collect();
    let set = |h: &mut Headless, id: lcc_catalog::PhotoId, fields: [&str; 5]| {
        let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
        meta.gps = Some((46.0 + id.0 as f64, 7.0));
        [meta.location, meta.city, meta.state, meta.country, meta.country_code] = fields.map(String::from);
        h.app.session.commit("test", lcc_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    };
    set(&mut h, ids[0], ["a", "b", "c", "d", "e"]);
    set(&mut h, ids[1], ["", "Typed City", "", "", ""]);
    let (endpoint, hits) = fake_nominatim();
    run(&mut h, "library.select", json!({"ids": [ids[0].0, ids[1].0]}));
    run(&mut h, "map.geocoder", json!({"provider": "online", "consent": true, "endpoint": endpoint}));
    assert_eq!(run(&mut h, "map.lookup", json!({}))["pending"], true);
    finish_map_jobs(&mut h);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1, "the complete photo's position was not sent");
    let m = |h: &Headless, id: lcc_catalog::PhotoId| h.app.session.catalog.photo(id).unwrap().meta.clone();
    let (a, b) = (m(&h, ids[0]), m(&h, ids[1]));
    assert_eq!((a.location.as_str(), a.city.as_str(), a.state.as_str(), a.country.as_str(), a.country_code.as_str()), ("a", "b", "c", "d", "e"));
    assert_eq!(
        (b.location.as_str(), b.city.as_str(), b.state.as_str(), b.country.as_str(), b.country_code.as_str()),
        ("Sub", "Typed City", "S", "C", "FR"),
        "typed text stays, the empty fields fill"
    );
    // with overwrite the looked-up place replaces the typed one: the choice goes through to the engine
    run(&mut h, "map.lookup", json!({"overwrite": true}));
    finish_map_jobs(&mut h);
    assert_eq!(m(&h, ids[1]).city, "Looked Up");
    assert_eq!(m(&h, ids[0]).city, "Looked Up");
}

/// A photo with a position `lat_of(id)` and these place fields (sublocation, city, state, country, country code).
fn place_photo(h: &mut Headless, id: lcc_catalog::PhotoId, fields: [&str; 5]) {
    let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
    meta.gps = Some((46.0 + id.0 as f64, 7.0));
    [meta.location, meta.city, meta.state, meta.country, meta.country_code] = fields.map(String::from);
    h.app.session.commit("test", lcc_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
}

fn city(h: &Headless, id: lcc_catalog::PhotoId) -> String {
    h.app.session.catalog.photo(id).unwrap().meta.city.clone()
}

/// The Look Up button and `map.reverseGeocode` online are one lookup (`online::lookup`): a server that fails after
/// answering once leaves the place it gave in the photo and says why it stopped, instead of dropping the lot. This
/// is the path users click.
#[test]
fn an_online_look_up_that_fails_part_way_keeps_the_places_it_found_and_says_so() {
    let mut h = demo();
    run(&mut h, "module.map", json!({}));
    let ids: Vec<lcc_catalog::PhotoId> = h.app.session.visible_cloned().into_iter().take(3).collect();
    for id in &ids {
        place_photo(&mut h, *id, ["", "", "", "", ""]);
    }
    let (endpoint, hits) = fake_nominatim_replying(vec![200, 500]);
    run(&mut h, "library.select", json!({"ids": ids.iter().map(|i| i.0).collect::<Vec<_>>()}));
    run(&mut h, "map.geocoder", json!({"provider": "online", "consent": true, "endpoint": endpoint}));
    h.app.ui.toasts.clear();
    assert_eq!(run(&mut h, "map.lookup", json!({}))["pending"], true);
    finish_map_jobs(&mut h);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2, "the third photo is not asked about after the failure");
    assert_eq!(city(&h, ids[0]), "Looked Up", "the place found before the failure is applied");
    assert_eq!((city(&h, ids[1]), city(&h, ids[2])), (String::new(), String::new()));
    let t = h.app.ui.toast().expect("it says it stopped");
    assert!(t.text.contains("stopped early") && t.text.contains("500"), "the message says it stopped and why: {:?}", t.text);
    assert_eq!(t.kind, crate::toast::ToastKind::Error);
    // the one change is one undo step
    run(&mut h, "edit.undo", json!({}));
    assert_eq!(city(&h, ids[0]), "");
}

/// The Look Up button's lookup is a row in the activity list that can be stopped: stopping it applies none of the
/// places, says nothing (the person asked for it), and the row is gone afterwards.
#[test]
fn stopping_the_look_up_row_applies_no_places_and_shows_no_error() {
    let mut h = demo();
    run(&mut h, "module.map", json!({}));
    let ids: Vec<lcc_catalog::PhotoId> = h.app.session.visible_cloned().into_iter().take(3).collect();
    for id in &ids {
        place_photo(&mut h, *id, ["", "", "", "", ""]);
    }
    let (endpoint, _) = fake_nominatim();
    run(&mut h, "library.select", json!({"ids": ids.iter().map(|i| i.0).collect::<Vec<_>>()}));
    run(&mut h, "map.geocoder", json!({"provider": "online", "consent": true, "endpoint": endpoint}));
    h.app.ui.toasts.clear();
    assert_eq!(run(&mut h, "map.lookup", json!({}))["pending"], true);
    let row = h.app.session.activity.list().into_iter().find(|t| t.kind == "geocode").expect("the lookup holds a row while it runs");
    assert!(row.cancellable, "the row has a stop button");
    h.app.session.activity.cancel(row.id).expect("the row can be stopped");
    finish_map_jobs(&mut h);
    assert!(ids.iter().all(|id| city(&h, *id).is_empty()), "a stopped lookup applies none of its places");
    assert!(h.app.ui.toasts.iter().all(|t| t.kind != crate::toast::ToastKind::Error), "stopping is not an error: {:?}", h.app.ui.toasts);
    assert!(h.app.session.activity.list().iter().all(|t| t.kind != "geocode"), "the row ends with the lookup");
}

/// A lookup whose very first request fails is an error and changes nothing, as in the engine.
#[test]
fn an_online_look_up_whose_first_request_fails_changes_nothing_and_says_why() {
    let mut h = demo();
    run(&mut h, "module.map", json!({}));
    let id = h.app.session.visible_cloned()[0];
    place_photo(&mut h, id, ["", "", "", "", ""]);
    let (endpoint, _) = fake_nominatim_replying(vec![500]);
    run(&mut h, "library.select", json!({"ids": [id.0]}));
    run(&mut h, "map.geocoder", json!({"provider": "online", "consent": true, "endpoint": endpoint}));
    h.app.ui.toasts.clear();
    run(&mut h, "map.lookup", json!({}));
    finish_map_jobs(&mut h);
    assert_eq!(city(&h, id), "");
    assert_eq!(h.app.ui.toast().map(|t| t.kind), Some(crate::toast::ToastKind::Error), "{:?}", h.app.ui.toasts);
}

/// The 500-photo cap of an online lookup is the engine's: 500 photos go, 501 are refused up front with a message that
/// says the limit (nothing is sent, nothing is silently left out), and photos with nothing to fill don't count.
#[test]
fn an_online_look_up_refuses_more_than_500_photos_instead_of_dropping_the_rest() {
    let mut h = demo();
    run(&mut h, "module.map", json!({}));
    let ids: Vec<lcc_catalog::PhotoId> = h.app.session.visible_cloned().into_iter().take(2).collect();
    place_photo(&mut h, ids[0], ["", "", "", "", ""]);
    place_photo(&mut h, ids[1], ["a", "b", "c", "d", "e"]);
    let (endpoint, hits) = fake_nominatim();
    run(&mut h, "map.geocoder", json!({"provider": "online", "consent": true, "endpoint": endpoint}));
    let ask = |n_needy: usize, n_complete: usize| -> Vec<u64> {
        let mut v = vec![ids[0].0; n_needy];
        v.extend(vec![ids[1].0; n_complete]);
        v
    };
    let try_lookup = |h: &mut Headless, ids: Vec<u64>| h.request("engine.execute", json!({"command": "map.lookup", "params": {"ids": ids}}), T);
    let refused = try_lookup(&mut h, ask(501, 0));
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(refused["error"].to_string().contains("500"), "{refused}");
    assert!(h.app.map.jobs.is_empty(), "nothing started");
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0, "nothing was sent");
    // 500 to fill (one request: the photos share a position) plus 300 that need nothing: allowed
    let ok = try_lookup(&mut h, ask(500, 300));
    assert_eq!(ok["ok"], true, "{ok}");
    finish_map_jobs(&mut h);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(city(&h, ids[1]), "b", "the complete photo is untouched");
}

/// A reply that changed no photo is told the same way whether it came from the click (all photos complete: nothing
/// sent) or from the background job (places that filled nothing); one that stopped early says so even if it filled some.
#[test]
fn a_look_up_that_changed_nothing_says_so_the_same_way_from_the_click_and_the_job() {
    use crate::map::Job;
    let mut h = demo();
    run(&mut h, "module.map", json!({}));
    let id = h.app.session.visible_cloned()[0];
    place_photo(&mut h, id, ["a", "b", "c", "d", "e"]);
    let none = crate::i18n::tr_format!("Filled the location of {n} photos", n = 0);
    // the job: a place for a photo that has every field already
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(Ok(json!({"provider": "given", "places": [{"id": id.0, "city": "Elsewhere"}]}))).unwrap();
    h.app.ui.toasts.clear();
    h.app.map.jobs.push(Job::Geocode(rx));
    h.step();
    h.step();
    assert_eq!(h.app.ui.toast().map(|t| t.text.clone()), Some(none.clone()));
    assert_eq!(city(&h, id), "b");
    // the click: every selected photo is complete, so nothing is sent and nothing changes
    let (endpoint, hits) = fake_nominatim();
    run(&mut h, "library.select", json!({"ids": [id.0]}));
    run(&mut h, "map.geocoder", json!({"provider": "online", "consent": true, "endpoint": endpoint}));
    let r = run(&mut h, "map.lookup", json!({}));
    assert_eq!((r["changed"].as_u64(), r.get("pending")), (Some(0), None), "{r}");
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    // a job that stopped early after filling a photo
    place_photo(&mut h, id, ["", "", "", "", ""]);
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(Ok(json!({"provider": "given", "stopped": "the server went away", "places": [{"id": id.0, "city": "Found"}]}))).unwrap();
    h.app.ui.toasts.clear();
    h.app.map.jobs.push(Job::Geocode(rx));
    h.step();
    h.step();
    let t = h.app.ui.toast().expect("a message");
    assert!(t.text.contains("the server went away") && t.kind == crate::toast::ToastKind::Error, "{:?}", t.text);
    assert_eq!(city(&h, id), "Found", "what it found is applied");
}

/// The applied background lookup does not wait for the selection: it is applied when the job finishes, whatever is
/// selected then.
#[test]
fn a_finished_look_up_is_applied_even_if_the_selection_was_cleared_meanwhile() {
    use crate::map::Job;
    let mut h = demo();
    run(&mut h, "module.map", json!({}));
    let id = h.app.session.visible_cloned()[0];
    place_photo(&mut h, id, ["", "", "", "", ""]);
    run(&mut h, "library.select", json!({"ids": []}));
    h.app.session.selection.active = None;
    assert!(h.app.session.selected().is_empty());
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(Ok(json!({"provider": "given", "places": [{"id": id.0, "city": "Found"}]}))).unwrap();
    h.app.ui.toasts.clear();
    h.app.map.jobs.push(Job::Geocode(rx));
    h.step();
    h.step();
    assert_eq!(city(&h, id), "Found", "{:?}", h.app.ui.toasts.iter().map(|t| &t.text).collect::<Vec<_>>());
}

/// A search the geocoding crate refuses before sending (here a server address that isn't a `…/reverse` one) is an error in
/// the panel's own words, not "No place found".
#[test]
fn a_place_search_that_cannot_be_sent_says_so_in_the_panels_words() {
    let mut h = demo();
    run(&mut h, "module.map", json!({}));
    run(&mut h, "map.geocoder", json!({"provider": "online", "consent": true, "endpoint": "http://127.0.0.1:9/not-the-reverse-endpoint"}));
    h.app.ui.toasts.clear();
    assert_eq!(run(&mut h, "map.search", json!({"query": "Paris", "online": true}))["pending"], true);
    finish_map_jobs(&mut h);
    let t = h.app.ui.toast().expect("the refusal is shown");
    assert!(t.text.contains("can't be sent") && !t.text.contains("No place found"), "{:?}", t.text);
    assert_eq!(
        t.text,
        crate::i18n::tr(
            "The place search can't be sent: check the search text (not empty, not very long) and the geocoding server address (https://…/reverse)"
        )
    );
    assert!(h.app.map.results.is_empty());
}
