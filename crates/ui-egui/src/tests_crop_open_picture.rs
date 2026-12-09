//! Opening the Crop tool on a cropped photo: the picture on screen at that moment shows the cropped
//! photo, so it goes where the crop lies inside the whole photo the tool lays out, until the uncropped
//! render lands (the user, 6 Dec: the crop flickered between crops 3-5 times).

use egui::{Rect, pos2, vec2};
use lcc_pipeline::geometry::Frame;

use crate::panels::detail::{crop_view, stand_in_quad};
use crate::state::Zoom;

/// Where the loupe puts the cropped picture while the Crop tool shows the whole photo, for a crop turned by `angle`.
fn picture_and_crop_box(angle: f64) -> ([egui::Pos2; 4], [egui::Pos2; 4]) {
    let mut s = lcc_engine::Session::with_demo();
    let id = *s.visible_cloned().first().expect("a demo photo");
    let mut d = (*s.catalog.photo(id).expect("the photo").develop).clone();
    d.crop.geometry.rect = lcc_geom::Rect { x0: 0.2, y0: 0.1, x1: 0.7, y1: 0.9 };
    d.crop.geometry.angle = angle;
    s.set_develop(id, d.clone(), "Crop").expect("the crop is stored");
    // the loupe's render from before the tool opened is of the cropped photo; the tool asks for the whole one
    let (have, whole) = (s.placement_of(id, true).expect("cropped"), s.placement_of(id, false).expect("whole"));
    let uv = lcc_engine::placement::stand_in_uv(&have, &whole).expect("the cropped picture maps into the whole photo");
    let p = s.catalog.photo(id).expect("the photo").clone();
    let frame = Frame::with_lens(p.width as usize, p.height as usize, &d, false, None);
    let area = Rect::from_min_size(pos2(40.0, 30.0), vec2(900.0, 600.0));
    let view = crop_view(&frame, d.crop.geometry, false, area, None, Zoom::Fit, 1.0, (0.5, 0.5));
    let picture = stand_in_quad(Some(&view), view.bounds(), &uv).expect("the picture has a place");
    let cropped_frame = Frame { crop: d.crop.geometry, ..frame };
    let crop_box = cropped_frame.crop_quad_norm().map(|c| view.map.screen(c));
    (picture, crop_box)
}

/// The cropped picture lies on the crop box, not over the whole photo.
#[test]
fn the_cropped_picture_lies_on_the_crop_box_inside_the_whole_photo() {
    for angle in [0.0, 8.0, -5.0] {
        let (picture, crop_box) = picture_and_crop_box(angle);
        for (got, want) in picture.iter().zip(crop_box) {
            assert!(got.distance(want) < 0.5, "angle {angle}: the picture's corners are {picture:?}, the crop box's {crop_box:?}");
        }
    }
}
