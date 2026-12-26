//! What the gradient, slice and layer-mask writers keep.

use lcc_psd::descriptor::{Value, VersionedDescriptor};
use lcc_psd::grd::{self, GrdColor, GrdGradient, GrdStop};
use lcc_psd::slices::{SliceRecord, SlicesResource};
use lcc_psd::{
    Descriptor, LayerMask, LayerSpec, MaskData, MaskParameters, PixelData, PsdBuilder, PsdFile, Rect,
};

#[test]
fn every_stop_colour_model_is_written_as_itself() {
    let colors = [
        GrdColor::Rgb([1.0, 0.5, 0.0]),
        GrdColor::Hsb([200.0, 0.5, 0.25]),
        GrdColor::Cmyk([0.25, 0.5, 0.75, 1.0]),
        GrdColor::Lab([50.0, -20.0, 30.0]),
        GrdColor::Gray(0.25),
        GrdColor::Foreground,
        GrdColor::Background,
    ];
    let stops = colors.iter().enumerate().map(|(i, &color)| GrdStop { location: i as f32 / 8.0, midpoint: 0.5, color }).collect();
    let gradients = vec![GrdGradient { name: "all".into(), stops, ..Default::default() }];
    assert_eq!(grd::parse(&grd::write(&gradients)).unwrap(), gradients);
}

fn slice() -> SliceRecord {
    SliceRecord { id: 3, origin: 2, kind: 1, rect: [1, 2, 30, 40], name: "s".into(), ..Default::default() }
}

#[test]
fn a_slices_background_colour_survives_the_descriptor_form() {
    for color in [[255, 10, 20, 30], [0, 10, 20, 30], [128, 0, 0, 0], [0, 0, 0, 0]] {
        let r = SlicesResource { version: 7, slices: vec![SliceRecord { color, ..slice() }], ..Default::default() };
        let back = SlicesResource::from_bytes(&r.to_descriptor_bytes()).unwrap();
        assert_eq!(back.slices[0].color, color);
    }
}

/// Version 7 bytes: a `slices` descriptor.
fn v7(d: &Descriptor) -> Vec<u8> {
    [7u32.to_be_bytes().to_vec(), VersionedDescriptor::new(d.clone()).to_bytes()].concat()
}

/// A `GlbO` object is an object, as the gradient reader takes it.
#[test]
fn slices_stored_as_global_objects_are_read() {
    let bounds = Descriptor::new("Rct1").with("Top ", Value::Integer(2)).with("Rght", Value::Integer(30));
    let one = Descriptor::new("slice").with("sliceID", Value::Integer(3)).with("bounds", Value::GlobalObject(bounds.clone()));
    let d = Descriptor::new("null")
        .with("bounds", Value::GlobalObject(bounds))
        .with("slices", Value::List(vec![Value::GlobalObject(one)]));
    let r = SlicesResource::from_bytes(&v7(&d)).unwrap();
    assert_eq!(r.bounds, [2, 0, 0, 30]);
    assert_eq!(r.slices.len(), 1);
    assert_eq!((r.slices[0].id, r.slices[0].rect), (3, [0, 2, 30, 0]));
}

/// A NaN id names no slice, not slice 0.
#[test]
fn an_outset_entry_with_no_number_for_an_id_belongs_to_no_slice() {
    let r = SlicesResource { version: 6, slices: vec![SliceRecord { id: 0, ..slice() }], ..Default::default() };
    let entry = Descriptor::new("slice").with("sliceID", Value::Double(f64::NAN)).with("topOutset", Value::Integer(9));
    let tail = VersionedDescriptor::new(Descriptor::new("null").with("slices", Value::List(vec![Value::Descriptor(entry)])));
    let bytes = [r.to_bytes(), tail.to_bytes()].concat();
    assert_eq!(SlicesResource::from_bytes(&bytes).unwrap().slices[0].outsets, [0; 4]);
}

/// The flag bytes say what follows, so they are written from what is there.
#[test]
fn a_mask_built_with_parameters_reads_back_with_them() {
    let mut b = PsdBuilder::new(2, 2);
    b.push_layer(LayerSpec::new("a", 0, 0, 2, 2, PixelData::Rgba8(vec![7; 16])));
    let plain = LayerMask::new(Rect::from_xywh(0, 0, 2, 2), 0, 0);
    let parameters =
        MaskParameters { flags: 0, user_density: Some(200), user_feather: Some(1.5), vector_density: None, vector_feather: Some(2.0) };
    let with = LayerMask { parameters: Some(parameters), ..plain.clone() };
    let claims_but_has_none = LayerMask { flags: LayerMask::FLAG_PARAMETERS, ..plain };
    for mask in [with, claims_but_has_none] {
        let mut file = b.build().unwrap();
        file.layers_mut()[0].mask = MaskData::Mask(mask.clone());
        let back = PsdFile::from_bytes(&file.to_bytes().unwrap()).unwrap();
        let MaskData::Mask(m) = &back.layers()[0].mask else { panic!("{:?}", back.layers()[0].mask) };
        assert_eq!(m.parameters.map(|p| (p.user_density, p.user_feather, p.vector_density, p.vector_feather)),
            mask.parameters.map(|p| (p.user_density, p.user_feather, p.vector_density, p.vector_feather)));
        assert_eq!(m.flags & LayerMask::FLAG_PARAMETERS != 0, mask.parameters.is_some());
    }
}
