//! Which PSD merged images are read with transparency: the flat reader agrees with the document reader
//! ([`lcc_psd::PsdFile::merged_has_alpha`]) on the files the app writes and on the other places the flag can sit.

use lcc_psd::resources::ImageResource;
use lcc_psd::tagged::TaggedBlock;
use lcc_psd::{LayerSpec, PixelData, PsdBuilder, PsdFile, Version};

/// A 4 × 2 RGB document, left half covered, right half transparent.
fn pixels(depth: u16, alpha_right: bool) -> PixelData {
    let px = |x: usize| if x >= 2 && alpha_right { [0u8; 4] } else { [200, 100, 50, 255] };
    let v: Vec<u8> = (0..8).flat_map(|i| px(i % 4)).collect();
    if depth == 16 { PixelData::Rgba16(v.into_iter().map(|b| u16::from(b) * 257).collect()) } else { PixelData::Rgba8(v) }
}

fn builder(depth: u16, version: Version, layer: bool, transparent: bool) -> PsdBuilder {
    let mut b = PsdBuilder::new(4, 2).depth(depth).version(version);
    if layer {
        b.push_layer(LayerSpec::new("a", 0, 0, 4, 2, pixels(depth, transparent)));
    }
    b.composite(pixels(depth, transparent));
    b
}

/// The two readers' answers for `bytes`: the alpha the flat decode gives (first row), and the document reader's flag.
fn read(bytes: &[u8]) -> (Option<Vec<f32>>, bool) {
    let d = lcc_codecs::decode(bytes, Default::default()).unwrap();
    let alpha = d.alpha.map(|a| a.data[..4].to_vec());
    (alpha, PsdFile::from_bytes(bytes).unwrap().merged_has_alpha())
}

const HALF: [f32; 4] = [1.0, 1.0, 0.0, 0.0];

#[test]
fn the_apps_files_keep_their_transparency_at_both_depths_layered_or_flat() {
    for depth in [16u16, 8] {
        for version in [Version::Psd, Version::Psb] {
            for layer in [true, false] {
                let case = format!("{depth}-bit {version:?}, layers: {layer}");
                let bytes = builder(depth, version, layer, true).to_bytes().unwrap();
                assert_eq!(read(&bytes), (Some(HALF.to_vec()), true), "{case}");
                // nothing transparent: no extra channel, no alpha
                let bytes = builder(depth, version, layer, false).to_bytes().unwrap();
                assert_eq!(read(&bytes), (None, false), "opaque, {case}");
            }
        }
    }
}

#[test]
fn a_saving_merged_transparency_block_marks_alpha_and_a_named_channel_alone_does_not() {
    // a positive layer count, as 32-bit Photoshop writes, with and without the marker block
    for marker in [None, Some(*b"Mtrn"), Some(*b"Mt16")] {
        let mut f = builder(8, Version::Psd, true, true).build().unwrap();
        f.layer_info.as_mut().unwrap().merged_alpha = false;
        f.global_blocks.extend(marker.map(|key| TaggedBlock::new(key, Vec::new())));
        let want = marker.map(|_| HALF.to_vec());
        assert_eq!(read(&f.to_bytes().unwrap()), (want, marker.is_some()), "{marker:?}");
    }
    // a flat document's extra channel that has a name is a saved selection
    for id in [1006u16, 1045, 1053] {
        let mut f = builder(8, Version::Psd, false, true).build().unwrap();
        f.resources.push(ImageResource::new(id, vec![0, 0, 0, 2]));
        assert_eq!(read(&f.to_bytes().unwrap()), (None, false), "resource {id}");
    }
}

#[test]
fn a_cut_or_damaged_layer_section_is_an_error_or_a_picture_never_a_panic() {
    let bytes = builder(16, Version::Psd, true, true).to_bytes().unwrap();
    for end in 0..bytes.len() {
        let _ = lcc_codecs::decode(&bytes[..end], Default::default());
    }
    for at in 26..bytes.len() {
        for v in [0, 0x7F, 0xFF] {
            let mut b = bytes.clone();
            b[at] = v;
            let _ = lcc_codecs::decode(&b, Default::default());
        }
    }
}

/// A 4 × 1 document of one colour at alpha 0, 1, a quarter and opaque, stored as the app's writer stores a
/// merged image (RGB matted against white).
fn faded(depth: u16, mode: lcc_psd::ColorMode, px: &[[u8; 4]; 4]) -> Vec<u8> {
    let spp = if mode == lcc_psd::ColorMode::Grayscale { 2 } else { 4 };
    let v: Vec<u8> = px.iter().flat_map(|p| if spp == 2 { vec![p[0], p[3]] } else { p.to_vec() }).collect();
    let wide = || v.iter().map(|&b| u16::from(b) * 257).collect::<Vec<u16>>();
    let data = match (spp, depth) {
        (2, 16) => PixelData::GrayA16(wide()),
        (2, _) => PixelData::GrayA8(v.clone()),
        (_, 16) => PixelData::Rgba16(wide()),
        _ => PixelData::Rgba8(v.clone()),
    };
    let mut b = PsdBuilder::new(4, 1).color_mode(mode).depth(depth);
    b.composite(data);
    b.to_bytes().unwrap()
}

const FADE: [u8; 4] = [0, 1, 64, 255];

fn fade(color: [u8; 3]) -> [[u8; 4]; 4] {
    FADE.map(|a| [color[0], color[1], color[2], a])
}

/// The pixels the flat reader makes of the same colour stored opaque: what straight colour decodes to.
fn opaque_pixel(depth: u16, mode: lcc_psd::ColorMode, color: [u8; 3]) -> [f32; 3] {
    let bytes = faded(depth, mode, &[[color[0], color[1], color[2], 255]; 4]);
    lcc_codecs::decode(&bytes, Default::default()).unwrap().image.data[0]
}

#[test]
fn the_white_matte_comes_off_a_partly_transparent_rgb_image() {
    use lcc_psd::ColorMode::Rgb;
    let color = [0u8, 128, 255];
    for depth in [8u16, 16] {
        let bytes = faded(depth, Rgb, &fade(color));
        let d = lcc_codecs::decode(&bytes, Default::default()).unwrap();
        // the quarter-covered and opaque pixels read as the colour itself
        let reference = PsdFile::from_bytes(&bytes).unwrap().composite_rgba8().unwrap().data;
        for x in [2usize, 3] {
            let [r, g, b, _] = <[u8; 4]>::try_from(&reference[x * 4..x * 4 + 4]).unwrap();
            // (8-bit matting quantizes: the straight colour is the document reader's, to the step)
            let straight = if depth == 8 { [r, g, b] } else { color };
            let want = opaque_pixel(depth, Rgb, straight);
            for (got, want) in d.image.data[x].iter().zip(want) {
                assert!((got - want).abs() < 2e-3, "{depth}-bit pixel {x}: {:?} against {want}", d.image.data[x]);
            }
        }
        // at alpha 0 there is nothing to divide by: the sample stays as stored (the writer stores the colour)
        let stored = opaque_pixel(depth, Rgb, color);
        assert!(d.image.data[0].iter().zip(stored).all(|(a, b)| (a - b).abs() < 2e-3), "{depth}-bit: {:?}", d.image.data[0]);
    }
}

#[test]
fn a_gray_merged_image_is_read_as_stored() {
    use lcc_psd::ColorMode::Grayscale;
    for depth in [8u16, 16] {
        let bytes = faded(depth, Grayscale, &fade([100; 3]));
        let d = lcc_codecs::decode(&bytes, Default::default()).unwrap();
        let want = opaque_pixel(depth, Grayscale, [100; 3]);
        assert!(d.image.data[2].iter().zip(want).all(|(a, b)| (a - b).abs() < 2e-3), "{depth}-bit: {:?} against {want:?}", d.image.data[2]);
    }
}

/// A flat 2 × 1 32-bit RGB file whose unnamed fourth channel is transparency: `colors` as stored, then alphas.
fn float_file(color: [f32; 2], alpha: [f32; 2]) -> Vec<u8> {
    let mut b = b"8BPS\0\x01\0\0\0\0\0\0".to_vec();
    b.extend_from_slice(&4u16.to_be_bytes());
    b.extend_from_slice(&1u32.to_be_bytes());
    b.extend_from_slice(&2u32.to_be_bytes());
    b.extend_from_slice(&32u16.to_be_bytes());
    b.extend_from_slice(&3u16.to_be_bytes());
    b.extend_from_slice(&[0; 12]); // colour mode data, resources, layer and mask: empty
    b.extend_from_slice(&0u16.to_be_bytes()); // raw
    for plane in [color, color, color, alpha] {
        plane.iter().for_each(|v| b.extend_from_slice(&v.to_be_bytes()));
    }
    b
}

#[test]
fn a_float_merged_image_loses_its_white_matte_and_keeps_values_past_white() {
    let pixel = |color: f32, alpha: f32, x: usize| lcc_codecs::decode(&float_file([color; 2], [alpha; 2]), Default::default()).unwrap().image.data[x];
    // straight 0.5 and 3.0 at a quarter cover, matted
    for straight in [0.5f32, 3.0] {
        let matted = straight * 0.25 + 0.75;
        let (got, want) = (pixel(matted, 0.25, 0), pixel(straight, 1.0, 0));
        assert!(got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-4), "{got:?} against {want:?}");
    }
    // next to no alpha: the stored value, not a division by almost nothing
    for alpha in [0.0f32, 1e-30] {
        let got = pixel(1.0, alpha, 1);
        assert!(got.iter().all(|v| v.is_finite() && (0.5..2.0).contains(v)), "alpha {alpha}: {got:?}");
    }
}
