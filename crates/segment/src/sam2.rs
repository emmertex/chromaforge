//! The weights are `facebook/sam2.1-hiera-tiny` (Apache-2.0) in Hugging Face format (its

//! Modified work (Apache License 2.0, §4(b)): ported by the project contributors in 2026 from

//! `processing_sam2.py`, `image_processing_sam2.py`), Copyright The HuggingFace Team and Meta

use std::path::Path;

use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;

use crate::hiera::{FPN, FpnNeck, Hiera, HieraConfig};
use crate::mask::{IMAGENET_MEAN, IMAGENET_STD, preprocess_normalized};
use crate::tracker::{Click, Decoded, Features, Tracker};
use crate::{Error, MAX_CLICKS, Prediction, Result, WEIGHTS_FILE, weights};

pub const SAM2_MASK_SIDE: usize = 256;

pub const SAM2_INPUT: usize = 1024;
const _: () = assert!(SAM2_MASK_SIDE == SAM2_INPUT / 4, "the mask side is the input side over 4");

const CONFIG_FILE: &str = "config.json";

/// The largest config.json read (the real one is under 6 KB).
const MAX_CONFIG: u64 = 1 << 20;

pub fn is_sam2_dir(dir: &Path) -> bool {
    dir.join(WEIGHTS_FILE).is_file() && read_config(dir).is_ok()
}

fn read_config(dir: &Path) -> Result<serde_json::Value> {
    let path = dir.join(CONFIG_FILE);
    if std::fs::metadata(&path).is_err() {
        return Err(Error::Sam2Missing(dir.to_path_buf()));
    }
    // the shared capped read: a pipe or folder is refused, and a file that grows while being read stops at the cap
    let bytes = crate::plain_file::read_capped(&path, MAX_CONFIG).map_err(sam2_err)?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| Error::Sam2(format!("{}: {e}", path.display())))?;
    match v.get("model_type").and_then(|t| t.as_str()) {
        Some("sam2" | "sam2_video") => Ok(v),
        other => Err(Error::Sam2(format!("{}: not a SAM 2 model (model_type {other:?})", path.display()))),
    }
}

/// At most [`MAX_CLICKS`] clicks, like SAM 3; every entry point that takes clicks applies it.
fn check_click_count(clicks: &[Click]) -> Result<()> {
    if clicks.len() > MAX_CLICKS {
        return Err(Error::Sam2(format!("at most {MAX_CLICKS} clicks, not {}", clicks.len())));
    }
    Ok(())
}

/// A box in normalised image coordinates, clamped to the image and then required to have area:
/// a box wholly outside the image clamps to nothing and is refused.
fn check_box(rect: [f32; 4]) -> Result<[f32; 4]> {
    let not_a_box = || Error::Sam2(format!("not a box: {rect:?}"));
    if !rect.iter().all(|v| v.is_finite()) {
        return Err(not_a_box());
    }
    let clamped = rect.map(|v| v.clamp(0.0, 1.0));
    if clamped[2] <= clamped[0] || clamped[3] <= clamped[1] {
        return Err(not_a_box());
    }
    Ok(clamped)
}

fn sam2_err(e: Error) -> Error {
    match e {
        Error::Model(m) => Error::Sam2(m),
        e => e,
    }
}

pub struct Sam2 {
    device: Device,
    image: usize,
    backbone: Hiera,
    neck: FpnNeck,

    no_memory: Tensor,
    decoder: Tracker,
}

pub struct Sam2Encoded {
    features: Features,
}

impl Sam2 {
    pub fn load(dir: &Path) -> Result<Self> {
        Self::load_on(dir, crate::best_device())
    }

    pub fn load_cpu(dir: &Path) -> Result<Self> {
        Self::load_on(dir, Device::Cpu)
    }

    pub fn load_on(dir: &Path, device: Device) -> Result<Self> {
        Self::load_inner(dir, device).map_err(sam2_err)
    }

    fn load_inner(dir: &Path, device: Device) -> Result<Self> {
        if !dir.join(WEIGHTS_FILE).is_file() {
            return Err(Error::Sam2Missing(dir.to_path_buf()));
        }
        let cfg = HieraConfig::from_json(&read_config(dir)?)?;
        if cfg.image != SAM2_INPUT {
            return Err(Error::Model(format!(
                "config.json has image_size {}; only {SAM2_INPUT}-pixel SAM 2 models are supported (the masks are {SAM2_MASK_SIDE} × {SAM2_MASK_SIDE})",
                cfg.image
            )));
        }
        let w = weights::Weights::open(&dir.join(WEIGHTS_FILE))?;
        let vb = VarBuilder::from_backend(Box::new(weights::Backend(w)), DType::F32, device.clone());
        let backbone = Hiera::new(&cfg, vb.pp("vision_encoder.backbone"))?;
        let neck = FpnNeck::new(&cfg, vb.pp("vision_encoder.neck"))?;
        let no_memory = vb.get((1, 1, FPN), "no_memory_embedding")?.reshape((1, FPN, 1, 1))?;
        let decoder = Tracker::with_geometry(vb.clone(), cfg.image, cfg.grid())?;
        Ok(Self { device, image: cfg.image, backbone, neck, no_memory, decoder })
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    pub fn mask_side(&self) -> usize {
        self.image / 4
    }

    pub fn encode(&self, rgb: &[u8], w: usize, h: usize) -> Result<Sam2Encoded> {
        let pixels = preprocess_normalized(rgb, w, h, self.image, IMAGENET_MEAN, IMAGENET_STD).map_err(sam2_err)?;
        let pixels = Tensor::from_vec(pixels, (1, 3, self.image, self.image), &self.device)?;
        self.encode_pixels(&pixels)
    }

    pub fn encode_pixels(&self, pixels: &Tensor) -> Result<Sam2Encoded> {
        self.encode_inner(pixels).map_err(sam2_err)
    }

    fn encode_inner(&self, pixels: &Tensor) -> Result<Sam2Encoded> {
        let stages = self.backbone.forward(&pixels.to_device(&self.device)?)?;
        let levels = self.neck.forward(&stages)?;
        let [l0, l1, l2] = &levels[..] else { return Err(Error::Model("neck: expected three levels".into())) };
        let l2 = l2.broadcast_add(&self.no_memory)?;
        Ok(Sam2Encoded { features: self.decoder.features(&[l0.clone(), l1.clone(), l2])? })
    }

    pub fn segment_clicks(&self, enc: &Sam2Encoded, clicks: &[Click]) -> Result<Prediction> {
        self.segment_clicks_with(enc, clicks, clicks.len() == 1)
    }

    pub fn segment_clicks_with(&self, enc: &Sam2Encoded, clicks: &[Click], multimask: bool) -> Result<Prediction> {
        if clicks.is_empty() {
            return Err(Error::Sam2("no clicks".into()));
        }
        check_click_count(clicks)?;
        let p = self.decoder.predict(&enc.features, clicks, multimask).map_err(sam2_err)?;
        Ok(Prediction { logits: p.logits, score: p.iou * crate::sigmoid(p.object_score) })
    }

    pub fn segment_box(&self, enc: &Sam2Encoded, rect: [f32; 4], clicks: &[Click]) -> Result<Prediction> {
        let rect = check_box(rect)?;
        check_click_count(clicks)?;
        let p = self.decoder.predict_prompt(&enc.features, clicks, Some(rect), false).map_err(sam2_err)?;
        Ok(Prediction { logits: p.logits, score: p.iou * crate::sigmoid(p.object_score) })
    }

    pub fn decode(&self, enc: &Sam2Encoded, clicks: &[Click]) -> Result<Decoded> {
        if clicks.is_empty() {
            return Err(Error::Sam2("no clicks".into()));
        }
        check_click_count(clicks)?;
        self.decoder.decode(&enc.features, clicks).map_err(sam2_err)
    }

    pub fn sparse_embeddings(&self, clicks: &[Click]) -> Result<Tensor> {
        check_click_count(clicks)?;
        self.decoder.embed_clicks(clicks).map_err(sam2_err)
    }

    pub fn encoder_stages(&self, pixels: &Tensor) -> Result<(Vec<Tensor>, Vec<Tensor>)> {
        let stages = self.backbone.forward(&pixels.to_device(&self.device)?).map_err(sam2_err)?;
        let levels = self.neck.forward(&stages).map_err(sam2_err)?;
        Ok((stages, levels))
    }
}

impl Sam2Encoded {
    pub fn features(&self) -> (&Tensor, &Tensor, &Tensor) {
        (&self.features.image, &self.features.s0, &self.features.s1)
    }

    pub fn embedding(&self) -> Result<(Vec<f32>, usize, usize)> {
        let (_, c, h, w) = self.features.image.dims4().map_err(|e| Error::Sam2(e.to_string()))?;
        if h != w || c == 0 {
            return Err(Error::Sam2(format!("unexpected embedding shape {c} × {h} × {w}")));
        }
        let hwc =
            self.features.image.permute((0, 2, 3, 1)).and_then(|t| t.contiguous()).and_then(|t| t.flatten_all()).and_then(|t| t.to_vec1::<f32>());
        let values = hwc.map_err(|e| Error::Sam2(e.to_string()))?;
        Ok((values, h, c))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> lcc_testkit::TempDir {
        lcc_testkit::TempDir::new(&format!("lc-sam2-{name}"))
    }

    #[test]
    fn missing_or_garbage_model_dirs_are_errors() {
        let d = tmp("empty");
        assert!(!is_sam2_dir(&d));
        let e = Sam2::load_on(&d, Device::Cpu).err().unwrap().to_string();
        assert!(e.contains("SAM 2 model files not found"), "{e}");

        std::fs::write(d.join(WEIGHTS_FILE), b"not safetensors").unwrap();
        std::fs::write(d.join(CONFIG_FILE), br#"{"model_type": "sam3"}"#).unwrap();
        assert!(!is_sam2_dir(&d));
        assert!(Sam2::load_on(&d, Device::Cpu).err().unwrap().to_string().contains("not a SAM 2 model"));
        std::fs::write(d.join(CONFIG_FILE), br#"{"model_type": "sam2_video"}"#).unwrap();
        assert!(is_sam2_dir(&d));
        let e = Sam2::load_on(&d, Device::Cpu).err().unwrap().to_string();
        assert!(e.starts_with("SAM 2 model:"), "{e}");
        std::fs::write(d.join(CONFIG_FILE), b"{ broken").unwrap();
        assert!(Sam2::load_on(&d, Device::Cpu).is_err());
    }

    #[test]
    fn click_counts_and_boxes_are_checked() {
        let click = Click { x: 0.5, y: 0.5, positive: true };
        assert!(check_click_count(&vec![click; MAX_CLICKS]).is_ok());
        assert!(check_click_count(&vec![click; MAX_CLICKS + 1]).unwrap_err().to_string().contains("at most"));
        assert!(check_click_count(&[]).is_ok());

        assert_eq!(check_box([0.1, 0.2, 0.6, 0.9]).unwrap(), [0.1, 0.2, 0.6, 0.9]);
        assert_eq!(check_box([-0.5, -0.5, 1.5, 2.0]).unwrap(), [0.0, 0.0, 1.0, 1.0], "a box spilling over the edge is cut to the image");
        assert!(check_box([0.5, 0.5, 0.5, 0.9]).is_err(), "no width");
        assert!(check_box([0.1, 0.5, 0.6, 0.5]).is_err(), "no height");
        assert!(check_box([0.6, 0.1, 0.1, 0.9]).is_err(), "right of left");
        assert!(check_box([2.0, 2.0, 3.0, 3.0]).is_err(), "wholly outside the image, to the bottom right");
        assert!(check_box([-1.0, -1.0, 0.0, 0.0]).is_err(), "wholly outside the image, to the top left");
        assert!(check_box([0.0, 0.0, 0.0, f32::NAN]).is_err() && check_box([0.0, 0.0, f32::INFINITY, 1.0]).is_err());
        assert!(check_box([0.0, 0.0, 1.0e-6, 1.0e-6]).is_ok(), "a tiny box still has area");
    }

    /// A SAM 2 with zero weights and a small decoder (128-pixel input, 8 × 8 grid): enough to run
    /// every public entry point that takes clicks, with features of the matching shapes.
    fn zero_model() -> (Sam2, Sam2Encoded) {
        let map = candle_nn::VarMap::new();
        let vb = VarBuilder::from_varmap(&map, DType::F32, &Device::Cpu);
        let cfg = HieraConfig::tiny();
        let decoder = Tracker::with_geometry(vb.clone(), 128, 8).unwrap();
        let level = |side: usize| Tensor::zeros((1, FPN, side, side), DType::F32, &Device::Cpu).unwrap();
        let features = decoder.features(&[level(32), level(16), level(8)]).unwrap();
        let model = Sam2 {
            device: Device::Cpu,
            image: 128,
            backbone: Hiera::new(&cfg, vb.pp("vision_encoder.backbone")).unwrap(),
            neck: FpnNeck::new(&cfg, vb.pp("vision_encoder.neck")).unwrap(),
            no_memory: vb.get((1, 1, FPN), "no_memory_embedding").unwrap().reshape((1, FPN, 1, 1)).unwrap(),
            decoder,
        };
        (model, Sam2Encoded { features })
    }

    #[test]
    fn every_public_entry_point_refuses_more_than_the_click_cap() {
        let (m, enc) = zero_model();
        let click = Click { x: 0.5, y: 0.5, positive: true };
        let (at, over) = (vec![click; MAX_CLICKS], vec![click; MAX_CLICKS + 1]);
        let rect = [0.1, 0.1, 0.9, 0.9];
        let refused = |e: Error| e.to_string().contains("at most");

        assert!(refused(m.segment_clicks(&enc, &over).unwrap_err()), "segment_clicks");
        assert!(refused(m.segment_clicks_with(&enc, &over, false).unwrap_err()), "segment_clicks_with");
        assert!(refused(m.segment_box(&enc, rect, &over).unwrap_err()), "segment_box");
        assert!(refused(m.decode(&enc, &over).err().unwrap()), "decode");
        assert!(refused(m.sparse_embeddings(&over).unwrap_err()), "sparse_embeddings");

        // exactly the cap goes through every one of them
        assert!(m.segment_clicks(&enc, &at).is_ok(), "segment_clicks at the cap");
        assert!(m.segment_clicks_with(&enc, &at, false).is_ok(), "segment_clicks_with at the cap");
        assert!(m.segment_box(&enc, rect, &at).is_ok(), "segment_box at the cap");
        assert!(m.decode(&enc, &at).is_ok(), "decode at the cap");
        assert!(m.sparse_embeddings(&at).is_ok(), "sparse_embeddings at the cap");
    }

    #[test]
    fn the_model_must_match_the_geometry_the_masks_are_read_at() {
        let d = tmp("size");
        std::fs::write(d.join(WEIGHTS_FILE), b"not safetensors").unwrap();
        std::fs::write(d.join(CONFIG_FILE), br#"{"model_type": "sam2", "image_size": 512}"#).unwrap();
        let e = Sam2::load_on(&d, Device::Cpu).err().unwrap().to_string();
        assert!(e.contains("image_size 512") && e.contains("1024"), "{e}");
        std::fs::write(d.join(CONFIG_FILE), br#"{"model_type": "sam2", "image_size": 1024}"#).unwrap();
        let e = Sam2::load_on(&d, Device::Cpu).err().unwrap().to_string();
        assert!(!e.contains("image_size"), "{e}");
    }

    #[test]
    fn the_downloader_and_the_loader_agree_on_the_files() {
        let names: Vec<&str> = crate::models::SAM2_FILES.iter().map(|f| f.name).collect();
        assert!(names.contains(&WEIGHTS_FILE) && names.contains(&CONFIG_FILE), "{names:?}");
    }

    #[test]
    fn the_config_is_size_capped_and_must_be_a_regular_file() {
        let d = tmp("config-limits");
        std::fs::write(d.join(WEIGHTS_FILE), b"x").unwrap();
        let padded = |len: u64| {
            let mut v = br#"{"model_type": "sam2"}"#.to_vec();
            v.resize(len as usize, b' ');
            v
        };
        std::fs::write(d.join(CONFIG_FILE), padded(MAX_CONFIG)).unwrap();
        assert!(read_config(&d).is_ok(), "exactly the cap is read");
        std::fs::write(d.join(CONFIG_FILE), padded(MAX_CONFIG + 1)).unwrap();
        assert!(read_config(&d).unwrap_err().to_string().contains("more than the"));
        assert!(!is_sam2_dir(&d));

        // a directory (or, on unix, a FIFO that would block the read) is not a config file
        std::fs::remove_file(d.join(CONFIG_FILE)).unwrap();
        std::fs::create_dir(d.join(CONFIG_FILE)).unwrap();
        assert!(read_config(&d).unwrap_err().to_string().contains("not a regular file"));
        std::fs::remove_dir(d.join(CONFIG_FILE)).unwrap();
        #[cfg(unix)]
        {
            if std::process::Command::new("mkfifo").arg(d.join(CONFIG_FILE)).status().is_ok_and(|s| s.success()) {
                assert!(read_config(&d).unwrap_err().to_string().contains("not a regular file"));
                assert!(!is_sam2_dir(&d));
            }
        }
    }
}
