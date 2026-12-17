//! ONNX Runtime [`TileRunner`] via [`lcc_onnxrt`].

use std::path::Path;

use lcc_onnxrt::{Session, Tensor, Want};

use crate::manifest::DenoiserManifest;
use crate::run::{Error, TileRunner};

pub struct OrtRunner {
    session: Session,
    channels: usize,
    tile: usize,
    out_len: usize,
}

impl OrtRunner {
    pub fn load(path: &Path, manifest: &DenoiserManifest, want: Want) -> Result<OrtRunner, Error> {
        crate::manifest::validate(manifest).map_err(|e| Error::Load(e.to_string()))?;
        let tile = manifest.tile as usize;
        let channels = manifest.domain.in_channels();
        let out_side = manifest.domain.scale().checked_mul(tile).ok_or_else(|| Error::Load("the tile is too large".into()))?;
        let out_len = out_side.checked_mul(out_side).and_then(|n| n.checked_mul(3)).ok_or_else(|| Error::Load("the tile is too large".into()))?;
        // Fixed tile size lets ORT plan tensor shapes.
        let session = Session::load_for_shape(path, want, &[1, channels, tile, tile]).map_err(|e| Error::Load(e.to_string()))?;
        if session.inputs().len() != 1 || session.outputs().len() != 1 {
            return Err(Error::Load("the model does not have one input and one output".into()));
        }
        Ok(OrtRunner { session, channels, tile, out_len })
    }

    pub fn describe(&self) -> String {
        self.session.describe()
    }

    pub fn on_gpu(&self) -> bool {
        self.session.provider().is_gpu()
    }
}

impl TileRunner for OrtRunner {
    fn run(&self, input: &[f32]) -> Result<Vec<f32>, Error> {
        let want = self.channels.saturating_mul(self.tile).saturating_mul(self.tile);
        if input.len() != want {
            return Err(Error::Input(format!("a tile of {} values, the model takes {want}", input.len())));
        }
        let x = Tensor::new(vec![1, self.channels, self.tile, self.tile], input.to_vec()).map_err(|e| Error::Input(e.to_string()))?;
        let y = self.session.run_one(x).map_err(|e| Error::Runtime(e.to_string()))?;
        if y.data.len() != self.out_len {
            return Err(Error::Model(format!("{} values for a tile, {} were expected", y.data.len(), self.out_len)));
        }
        Ok(y.data)
    }
}

#[cfg(all(test, feature = "runtime"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::manifest::{Domain, Gain};

    fn manifest(tile: u32) -> DenoiserManifest {
        DenoiserManifest {
            id: "synthetic".into(),
            name: "Synthetic".into(),
            version: "1".into(),
            licence: Default::default(),
            source: None,
            sha256: None,
            size_bytes: None,
            provenance: "synthetic test".into(),
            domain: Domain::BayerToRgb,
            tile,
            overlap: 16,
            gain: Gain::None,
        }
    }

    fn model(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("lc-ort-{name}-{}.onnx", std::process::id()));
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn agrees_with_the_cpu_runner() {
        let path = model("unet", &crate::synthetic::unet_onnx(64, 5, 1, 7));
        let m = manifest(64);
        let ort = match OrtRunner::load(&path, &m, Want::Cpu { threads: 1 }) {
            Ok(r) => r,
            Err(e) => {
                lcc_testkit::skip!(Model, "no ONNX Runtime: {e}");
                let _ = std::fs::remove_file(&path);
                return;
            }
        };
        let cpu = crate::runtime::CpuRunner::load(&path, &m).unwrap();
        let x = crate::runtime::check_tile(64);
        let w = worst(&ort.run(&x).unwrap(), &cpu.run(&x).unwrap());
        assert!(w < 1e-4, "ONNX Runtime and the CPU runner differ by {w}");
        assert!(ort.run(&x[..10]).is_err());
        let _ = std::fs::remove_file(&path);
    }

    fn worst(a: &[f32], b: &[f32]) -> f32 {
        assert_eq!(a.len(), b.len());
        let scale = b.iter().fold(0f32, |m, v| m.max(v.abs())).max(1e-12);
        a.iter().zip(b).fold(0f32, |m, (p, q)| m.max((p - q).abs())) / scale
    }

    #[test]
    fn agrees_with_the_cpu_runner_on_the_graphics_card() {
        let path = model("unet-gpu", &crate::synthetic::unet_onnx(64, 5, 1, 7));
        let m = manifest(64);
        let ort = match OrtRunner::load(&path, &m, Want::Gpu) {
            Ok(r) => r,
            Err(e) => {
                lcc_testkit::skip!(Gpu, "no ONNX Runtime graphics-card provider: {e}");
                let _ = std::fs::remove_file(&path);
                return;
            }
        };
        assert!(ort.on_gpu(), "{}", ort.describe());
        let cpu = crate::runtime::CpuRunner::load(&path, &m).unwrap();
        let x = crate::runtime::check_tile(64);
        let w = worst(&ort.run(&x).unwrap(), &cpu.run(&x).unwrap());
        assert!(w < 1e-3, "{} and the CPU runner differ by {w}", ort.describe());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    #[ignore = "needs LC_SR_MODEL: the realesr-general-x4v3 ONNX export, and a graphics card"]
    fn the_real_upscaler_agrees_with_the_cpu_runner() {
        let model = std::env::var_os("LC_SR_MODEL").expect("set LC_SR_MODEL");
        let path = Path::new(&model);
        let m = DenoiserManifest { domain: Domain::RgbToRgb4x, ..manifest(64) };
        let cpu = crate::runtime::CpuRunner::load(path, &m).unwrap();
        let (x, _) = crate::runtime::test_tile_for(Domain::RgbToRgb4x, 64);
        let t = std::time::Instant::now();
        let b = cpu.run(&x).unwrap();
        let cpu_ms = t.elapsed().as_secs_f64() * 1e3;
        for want in [Want::Cpu { threads: 0 }, Want::Gpu] {
            let ort = OrtRunner::load(path, &m, want).unwrap();
            let t = std::time::Instant::now();
            let a = ort.run(&x).unwrap();
            let ms = t.elapsed().as_secs_f64() * 1e3;
            let w = worst(&a, &b);
            println!("{}: worst {w:.2e}, first tile {ms:.0} ms (CPU runner {cpu_ms:.0} ms)", ort.describe());
            assert!(w < 1e-3, "{} and the CPU runner differ by {w}", ort.describe());
        }
    }

    #[test]
    fn hostile_files_and_manifests_are_errors() {
        let path = model("garbage", b"\x08\xff\xff\xff\xff\xff\xff\xff\xff\xff\x01garbage");
        assert!(OrtRunner::load(&path, &manifest(64), Want::Cpu { threads: 1 }).is_err());
        assert!(OrtRunner::load(&path, &manifest(u32::MAX), Want::Gpu).is_err());
        assert!(OrtRunner::load(Path::new("/nonexistent/model.onnx"), &manifest(64), Want::Gpu).is_err());
        let _ = std::fs::remove_file(&path);
    }
}
