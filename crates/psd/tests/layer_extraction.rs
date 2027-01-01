//! Reading pixels out of a file that does not have what they need.

use lcc_psd::layer::MAX_LAYER_CHANNELS;
use lcc_psd::{ChannelData, ColorMode, Compression, LayerRecord, MaskData, PsdError, PsdFile, Rect, Version, testgen};

fn flat(mode: ColorMode) -> PsdFile {
    testgen::merged_only(Version::Psd, mode, 8, Compression::Raw, 2, 2)
}

fn channel(id: i16, data: Vec<u8>) -> ChannelData {
    ChannelData { id, compression: Some(Compression::Raw), data }
}

#[test]
fn an_indexed_image_without_its_palette_is_an_error_not_black() {
    let mut file = flat(ColorMode::Indexed);
    assert!(file.composite_rgba8().is_ok());
    file.color_mode_data.truncate(767);
    assert!(file.composite_rgba8().is_err());

    file.layers_mut().push(LayerRecord { rect: Rect::from_xywh(0, 0, 1, 1), channels: vec![channel(0, vec![0])], ..Default::default() });
    assert!(file.layer(0).unwrap().rgba8().is_err(), "a layer has no palette of its own");
}

/// Without the mask record there is no rectangle to read the mask's samples as.
#[test]
fn a_mask_channel_with_no_mask_record_is_an_error() {
    for (id, mask) in [(-2, MaskData::None), (-3, MaskData::Raw(vec![0; 5]))] {
        let mut file = flat(ColorMode::Rgb);
        file.layers_mut().push(LayerRecord {
            rect: Rect::from_xywh(0, 0, 2, 2),
            channels: vec![channel(id, vec![9; 4])],
            mask,
            ..Default::default()
        });
        let layer = file.layer(0).unwrap();
        assert!(layer.user_mask().unwrap().is_err(), "channel {id}");
        assert!(layer.channel_bytes(id).is_err(), "channel {id}");
    }
}

#[test]
fn a_merged_channel_index_past_the_end_is_an_error() {
    let file = flat(ColorMode::Rgb);
    for index in [3, usize::MAX / 2, usize::MAX] {
        assert!(file.image_data.decode_channel(&file.header, index).is_err(), "{index}");
    }
}

#[test]
fn a_layer_takes_the_channel_limit_and_no_more() {
    for n in [MAX_LAYER_CHANNELS, MAX_LAYER_CHANNELS + 1] {
        let mut file = flat(ColorMode::Rgb);
        let channels = (0..n).map(|i| channel(i as i16, Vec::new())).collect();
        file.layers_mut().push(LayerRecord { channels, ..Default::default() });
        let read = PsdFile::from_bytes(&file.to_bytes().unwrap());
        if n == MAX_LAYER_CHANNELS {
            assert_eq!(read.unwrap().layers()[0].channels.len(), usize::from(n));
        } else {
            assert!(matches!(read, Err(PsdError::LimitExceeded(_))), "{read:?}");
        }
    }
}
