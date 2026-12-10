use lcc_pipeline::Overlay;
use serde_json::json;
use std::time::Duration;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn detail_edit() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h
}

fn begin_drag(h: &mut Headless, control: &str) {
    h.app.session.begin_interaction("Drag").unwrap();
    h.app.ui.dragging_control = Some(control.to_string());
}

fn end_drag(h: &mut Headless) {
    h.app.session.end_interaction().unwrap();
    h.app.ui.dragging_control = None;
}

#[test]
fn the_clipping_overlay_follows_j_and_alt_drags_on_the_tone_sliders() {
    let mut h = detail_edit();

    {
        let id = h.app.session.active().expect("active photo");
        let d = (*h.app.session.develop_of(id).unwrap_or_default()).clone();

        assert!(!h.app.ui.show_clipping);
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, false), Overlay::None);

        let r = h.request("ui.key", json!({"key": "j"}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert!(h.app.ui.show_clipping);
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, false), Overlay::Clipping(None));

        let r = h.request("ui.key", json!({"key": "j"}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert!(!h.app.ui.show_clipping);
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, false), Overlay::None);
    }

    {
        let id = h.app.session.active().expect("active photo");
        let d = (*h.app.session.develop_of(id).unwrap_or_default()).clone();

        for control in ["light.exposure", "light.highlights", "light.whites"] {
            begin_drag(&mut h, control);

            assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, false), Overlay::None);

            assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, true), Overlay::Clipping(Some(false)));
            end_drag(&mut h);

            assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, true), Overlay::None);
        }

        for control in ["light.shadows", "light.blacks"] {
            begin_drag(&mut h, control);

            assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, false), Overlay::None);

            assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, true), Overlay::Clipping(Some(true)));
            end_drag(&mut h);

            assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, true), Overlay::None);
        }
    }

    {
        let id = h.app.session.active().expect("active photo");
        let d = (*h.app.session.develop_of(id).unwrap_or_default()).clone();

        h.app.session.begin_interaction("Exposure").unwrap();
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, true), Overlay::None);
        h.app.ui.dragging_control = Some("mask.exposure".to_string());
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, true), Overlay::None);
        end_drag(&mut h);
    }

    {
        let id = h.app.session.active().expect("active photo");
        let d = (*h.app.session.develop_of(id).unwrap_or_default()).clone();

        h.app.ui.show_clipping = true;
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, false), Overlay::Clipping(None));

        begin_drag(&mut h, "light.exposure");
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, true), Overlay::Clipping(Some(false)));

        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, false), Overlay::Clipping(None));

        end_drag(&mut h);
        begin_drag(&mut h, "light.shadows");
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, true), Overlay::Clipping(Some(true)));

        end_drag(&mut h);
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, false), Overlay::Clipping(None));
    }
}

#[test]
fn alt_drags_on_the_sharpening_sliders_show_their_views() {
    use lcc_pipeline::SharpenView;
    let mut h = detail_edit();
    let id = h.app.session.active().expect("active photo");
    let d = (*h.app.session.develop_of(id).unwrap_or_default()).clone();
    for (control, view) in [
        ("detail.sharpenAmount", SharpenView::Amount),
        ("detail.sharpenRadius", SharpenView::Radius),
        ("detail.sharpenDetail", SharpenView::Detail),
        ("detail.sharpenMasking", SharpenView::Masking),
    ] {
        begin_drag(&mut h, control);
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, false), Overlay::None, "{control}");
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, true), Overlay::Sharpen(view), "{control}");
        end_drag(&mut h);
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, true), Overlay::None, "{control} after the drag");
    }
}

fn masking_edit() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "masking"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h
}

fn radial_mask_settings() -> lcc_develop::DevelopSettings {
    use lcc_develop::{Mask, MaskComponent, MaskOp, MaskShape};
    use lcc_geom::Point;
    let mut d = lcc_develop::DevelopSettings::default();
    d.masks.push(Mask {
        id: 1,
        visible: true,
        components: vec![MaskComponent {
            anchor: None,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.2, ry: 0.2, angle: 0.0, feather: 25.0, invert: false },
        }],
        ..Default::default()
    });
    d
}

#[test]
fn a_masks_tone_sliders_ask_for_their_clipping_preview() {
    let mut h = masking_edit();
    let d = radial_mask_settings();

    h.app.session.active_mask = Some(1);
    h.app.ui.mask_overlay = true;
    for control in ["exposure", "highlights", "whites"] {
        begin_drag(&mut h, control);
        assert!(crate::panels::detail::adjusting(&h.app), "{control}: the drag adjusts");
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, false), Overlay::None, "{control} without Alt");
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, true), Overlay::Clipping(Some(false)), "{control} with Alt");
        end_drag(&mut h);
    }
    for control in ["shadows", "blacks"] {
        begin_drag(&mut h, control);
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, true), Overlay::Clipping(Some(true)), "{control} with Alt");
        end_drag(&mut h);
    }

    let overlay_now = crate::panels::detail::view_overlay(&h.app, &d, false);
    assert!(matches!(overlay_now, Overlay::Mask { .. }), "the mask's region overlay is back, got {overlay_now:?}");
    h.app.ui.show_clipping = true;
    let overlay_j = crate::panels::detail::view_overlay(&h.app, &d, false);
    assert!(matches!(overlay_j, Overlay::Mask { .. }), "with nothing dragged the mask's region overlay keeps precedence over J, got {overlay_j:?}");
    begin_drag(&mut h, "blacks");
    assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, true), Overlay::Clipping(Some(true)), "the Alt preview over the J overlay");
    end_drag(&mut h);
}
