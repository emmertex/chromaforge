//! The weights are `facebook/sam2.1-hiera-tiny` (Apache-2.0) in Hugging Face format (its

//! Modified work (Apache License 2.0, §4(b)): ported by the project contributors in 2026 from

//! `processing_sam2.py`, `image_processing_sam2.py`), Copyright The HuggingFace Team and Meta

use std::path::Path;

use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;

use crate::hiera::{FPN, FpnNeck, Hiera, HieraConfig};
use crate::mask::{IMAGENET_MEAN, IMAGENET_STD, preprocess_normalized};
use crate::tracker::{Click, Decoded, Features, Tracker};
use crate::{Error, Prediction, Result, WEIGHTS_FILE, weights};

pub const SAM2_MASK_SIDE: usize = 256;

pub const SAM2_INPUT: usize = 1024;

const CONFIG_FILE: &str = "config.json";

pub fn is_sam2_dir(dir: &Path) -> bool {
    dir.join(WEIGHTS_FILE).is_file() && read_config(dir).is_ok()
}

fn read_config(dir: &Path) -> Result<serde_json::Value> {
    let path = dir.join(CONFIG_FILE);
    let meta = std::fs::metadata(&path).map_err(|_| Error::Sam2Missing(dir.to_path_buf()))?;
    if meta.len() > 1 << 20 {
        return Err(Error::Sam2(format!("{}: too large for a config file", path.display())));
    }
    let text = std::fs::read_to_string(&path).map_err(|e| Error::Sam2(format!("{}: {e}", path.display())))?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| Error::Sam2(format!("{}: {e}", path.display())))?;
    match v.get("model_type").and_then(|t| t.as_str()) {
        Some("sam2" | "sam2_video") => Ok(v),
        other => Err(Error::Sam2(format!("{}: not a SAM 2 model (model_type {other:?})", path.display()))),
    }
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
        if clicks.len() > 1024 {
            return Err(Error::Sam2(format!("too many clicks ({})", clicks.len())));
        }
        let p = self.decoder.predict(&enc.features, clicks, multimask).map_err(sam2_err)?;
        Ok(Prediction { logits: p.logits, score: p.iou * crate::sigmoid(p.object_score) })
    }

    pub fn segment_box(&self, enc: &Sam2Encoded, rect: [f32; 4], clicks: &[Click]) -> Result<Prediction> {
        if !rect.iter().all(|v| v.is_finite()) || rect[2] <= rect[0] || rect[3] <= rect[1] {
            return Err(Error::Sam2(format!("not a box: {rect:?}")));
        }
        if clicks.len() > 1024 {
            return Err(Error::Sam2(format!("too many clicks ({})", clicks.len())));
        }
        let rect = rect.map(|v| v.clamp(0.0, 1.0));
        let p = self.decoder.predict_prompt(&enc.features, clicks, Some(rect), false).map_err(sam2_err)?;
        Ok(Prediction { logits: p.logits, score: p.iou * crate::sigmoid(p.object_score) })
    }

    pub fn decode(&self, enc: &Sam2Encoded, clicks: &[Click]) -> Result<Decoded> {
        if clicks.is_empty() {
            return Err(Error::Sam2("no clicks".into()));
        }
        self.decoder.decode(&enc.features, clicks).map_err(sam2_err)
    }

    pub fn sparse_embeddings(&self, clicks: &[Click]) -> Result<Tensor> {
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
}
