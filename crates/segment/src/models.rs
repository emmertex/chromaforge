//! The models here are Apache-2.0 or MIT and ungated; their default download location is the

use std::path::Path;

use lcc_fetch::FileSpec;

#[derive(Debug)]
pub struct ModelInfo {
    pub key: &'static str,

    pub dir_name: &'static str,
    pub title: &'static str,

    pub purpose: &'static str,
    pub files: &'static [FileSpec<'static>],
    pub license_name: &'static str,
    pub license_url: &'static str,

    pub page_url: &'static str,

    pub default_mirrors: &'static [&'static str],

    pub mirrors_env: &'static str,

    pub offered: bool,

    pub companions: &'static [Companion],

    pub credit: &'static str,
}

#[derive(Debug)]
pub struct Companion {
    pub file: FileSpec<'static>,

    pub base: &'static str,
}

impl ModelInfo {
    pub fn size(&self) -> u64 {
        self.files.iter().chain(self.companions.iter().map(|c| &c.file)).filter_map(|f| f.size).sum()
    }

    pub fn missing_companions(&self, dir: &Path) -> Vec<&'static Companion> {
        self.companions
            .iter()
            .filter(|c| !matches!((std::fs::metadata(dir.join(c.file.name)), c.file.size), (Ok(m), Some(size)) if m.is_file() && m.len() == size))
            .collect()
    }

    pub fn installed_in(&self, dir: &Path) -> bool {
        self.files.iter().all(|f| match (std::fs::metadata(dir.join(f.name)), f.size) {
            (Ok(m), Some(size)) => m.is_file() && m.len() == size,
            (Ok(m), None) => m.is_file(),
            (Err(_), _) => false,
        })
    }

    pub fn mirrors(&self, env: Option<&str>, file: Option<&Path>) -> Vec<String> {
        lcc_fetch::mirrors(env, file, self.default_mirrors)
    }

    pub fn mirrors_file_name(&self) -> String {
        format!("{}-mirrors.txt", self.dir_name)
    }
}

pub const SAM2_FILES: &[FileSpec<'static>] = &[
    FileSpec { name: "config.json", size: Some(5_695), sha256: Some("860aff9751b139d83a4ad7df1e5535416fded533e0ead02625edbefcb9953cce"), max: 5_695 },
    FileSpec {
        name: "model.safetensors",
        size: Some(155_908_064),
        sha256: Some("48c14467e5cf9e51870511feb72c89688e82dd74523142c0538b663e193ac2a7"),
        max: 155_908_064,
    },
];

pub const DESCRIBE_FILES: &[FileSpec<'static>] = &[
    FileSpec { name: "config.json", size: Some(414), sha256: Some("ba9df8c25a4b8461887dd0a93d9252c9cd84697fe8d49a9d8794ce409af9acb2"), max: 414 },
    FileSpec {
        name: "vocab.json",
        size: Some(1_059_962),
        sha256: Some("e089ad92ba36837a0d31433e555c8f45fe601ab5c221d4f607ded32d9f7a4349"),
        max: 1_059_962,
    },
    FileSpec {
        name: "merges.txt",
        size: Some(524_619),
        sha256: Some("9fd691f7c8039210e0fced15865466c65820d09b63988b0174bfe25de299051a"),
        max: 524_619,
    },
    FileSpec {
        name: "model.safetensors",
        size: Some(619_918_824),
        sha256: Some("e1e130b9e404cf91a75ad45644c1da9d7fa5284085eecc864266a6923efb99e7"),
        max: 619_918_824,
    },
];

/// OWLv2 (Apache-2.0 code + weights, Google): boxes what a Describe mask names, SAM 2.1 segments them, so Describe
/// works without SAM 3 (ported from OneSlips' fork, MASK-DESCRIBE). Trained on WebLI pseudo-labels; on-request download.
pub const DESCRIBE: ModelInfo = ModelInfo {
    key: "describe",
    dir_name: "owlv2-base-patch16-ensemble",
    title: lcc_brand::msgid("OWLv2 object finder"),
    purpose: lcc_brand::msgid("Describe: select what you type (with SAM 2.1)"),
    files: DESCRIBE_FILES,
    license_name: "Apache-2.0",
    license_url: "https://huggingface.co/google/owlv2-base-patch16-ensemble",
    page_url: "https://huggingface.co/google/owlv2-base-patch16-ensemble",
    default_mirrors: &["https://huggingface.co/google/owlv2-base-patch16-ensemble/resolve/cfd3195ba4ea9592eec887ded089f4c08eff231d"],
    mirrors_env: "DESCRIBE_MIRRORS",
    offered: true,
    companions: &[],
    credit: "",
};

pub const DEPTH_FILES: &[FileSpec<'static>] = &[
    FileSpec { name: "config.json", size: Some(950), sha256: Some("c56698d3643dde1f83ea2212759e6b31a22b8f827246a36dd007ee8a22b3ff75"), max: 950 },
    FileSpec {
        name: "model.safetensors",
        size: Some(99_173_660),
        sha256: Some("3152477ce0d8d6978d76b995120de97cb5b928701fd0f817769f59e249a16b70"),
        max: 99_173_660,
    },
];

pub const SAM2: ModelInfo = ModelInfo {
    key: "sam2",
    dir_name: "sam2.1-hiera-tiny",
    title: "SAM 2.1",
    purpose: lcc_brand::msgid("Object masks: click what to select (an open alternative to SAM 3)"),
    files: SAM2_FILES,
    license_name: "Apache-2.0",
    license_url: "https://github.com/facebookresearch/sam2/blob/main/LICENSE",
    page_url: "https://huggingface.co/facebook/sam2.1-hiera-tiny",
    default_mirrors: &["https://huggingface.co/facebook/sam2.1-hiera-tiny/resolve/de431c4043854a71d8101e17995dfe596bf101a5"],
    mirrors_env: "SAM2_MIRRORS",
    offered: true,
    companions: &[],
    credit: "",
};

pub const DEPTH: ModelInfo = ModelInfo {
    key: "depth",
    dir_name: "depth-anything-v2-small",
    title: "Depth Anything V2 Small",
    purpose: lcc_brand::msgid("Depth Range masks: how near or far each part of a photo is"),
    files: DEPTH_FILES,
    license_name: "Apache-2.0",
    license_url: "https://huggingface.co/depth-anything/Depth-Anything-V2-Small-hf",
    page_url: "https://huggingface.co/depth-anything/Depth-Anything-V2-Small-hf",
    default_mirrors: &["https://huggingface.co/depth-anything/Depth-Anything-V2-Small-hf/resolve/5426e4f0f36572d16453bbda7a8389317b1bef99"],
    mirrors_env: "DEPTH_MIRRORS",
    offered: true,
    companions: &[],
    credit: "",
};

pub const SCENE_FILES: &[FileSpec<'static>] = &[
    FileSpec { name: "config.json", size: Some(6_426), sha256: Some("de222958bcd41d63e57059ffb42bfedbe6dddc6f8ac61529af8558e86667d2cc"), max: 6_426 },
    FileSpec {
        name: "model.safetensors",
        size: Some(95_927_796),
        sha256: Some("516b0b23acace639cc27739593881dda1c0010b3bec06aae138b615717fb8855"),
        max: 95_927_796,
    },
];

/// EoMT-S (MIT code + weights, TU/e Mobile Perception Systems lab), trained on COCO panoptic (annotations CC BY 4.0,
/// credited with the model; maintainer decision 2026-11-03: on-request download).
pub const SCENE: ModelInfo = ModelInfo {
    key: "scene",
    dir_name: "eomt-s-coco",
    title: lcc_brand::msgid("EoMT scene"),
    purpose: lcc_brand::msgid("Sky, Landscape and People masks: what is sky, water, plants or a person"),
    files: SCENE_FILES,
    license_name: "MIT",
    license_url: "https://github.com/tue-mps/eomt/blob/master/LICENSE",
    page_url: "https://huggingface.co/tue-mps/coco_panoptic_eomt_small_640_2x",
    default_mirrors: &["https://huggingface.co/tue-mps/coco_panoptic_eomt_small_640_2x/resolve/10f5326794a8ce7e0e975791033ae1c13aec3767"],
    mirrors_env: "SCENE_MIRRORS",
    offered: true,
    companions: &[],
    credit: lcc_brand::msgid("Trained on COCO (cocodataset.org); COCO annotations © the COCO Consortium, CC BY 4.0"),
};

const fn spec(f: &lcc_tflite::models::ModelFile) -> FileSpec<'static> {
    FileSpec { name: f.name, size: Some(f.size), sha256: Some(f.sha256), max: f.size }
}

const TF_PEOPLE: &lcc_tflite::models::ModelFile = &lcc_tflite::models::PEOPLE.files[0];
const TF_FACE: &lcc_tflite::models::ModelFile = &lcc_tflite::models::FACE.files[0];
const TF_FACE_FAR: &lcc_tflite::models::ModelFile = &lcc_tflite::models::FACE.files[1];

pub const PEOPLE_FILES: &[FileSpec<'static>] = &[spec(TF_PEOPLE)];

pub const FACE_FILES: &[FileSpec<'static>] = &[spec(TF_FACE)];

pub const PEOPLE: ModelInfo = ModelInfo {
    key: lcc_tflite::models::PEOPLE.key,
    dir_name: lcc_tflite::models::PEOPLE.dir_name,
    title: lcc_brand::msgid("MediaPipe people"),
    purpose: lcc_brand::msgid("Retouch: face and body skin (Smooth Skin, Find Blemishes)"),
    files: PEOPLE_FILES,
    license_name: lcc_tflite::models::PEOPLE.license_name,
    license_url: lcc_tflite::models::PEOPLE.license_url,
    page_url: lcc_tflite::models::PEOPLE.page_url,
    default_mirrors: &["https://storage.googleapis.com/mediapipe-models/image_segmenter/selfie_multiclass_256x256/float32/1"],
    mirrors_env: "PEOPLE_MIRRORS",
    offered: true,
    companions: &[],
    credit: "",
};

pub const FACE: ModelInfo = ModelInfo {
    key: lcc_tflite::models::FACE.key,
    dir_name: lcc_tflite::models::FACE.dir_name,
    title: lcc_brand::msgid("MediaPipe faces"),
    purpose: lcc_brand::msgid("Faces: Detect Faces, eyes, lips and teeth for Retouch"),
    files: FACE_FILES,
    license_name: lcc_tflite::models::FACE.license_name,
    license_url: lcc_tflite::models::FACE.license_url,
    page_url: lcc_tflite::models::FACE.page_url,
    default_mirrors: &["https://storage.googleapis.com/mediapipe-models/face_landmarker/face_landmarker/float16/1"],
    mirrors_env: "FACE_MIRRORS",
    offered: true,

    companions: &[Companion { file: spec(TF_FACE_FAR), base: "https://storage.googleapis.com/mediapipe-assets" }],
    credit: "",
};

/// MI-GAN 512, Places2 (`andraniksargsyan/migan`, the ONNX export of Picsart AI Research's `migan_512_places2`):
/// the model behind Remove's Content-Aware fill. The file takes the picture and the mask and gives the filled picture.
pub const MIGAN_FILES: &[FileSpec<'static>] = &[FileSpec {
    name: "migan.onnx",
    size: Some(29_546_882),
    sha256: Some("593eba0b7e04730f1b61c0a3cbca68d97d8d6a7ff5c6a44a7b9d7fcd880fc5ae"),
    max: 29_546_882,
}];

/// LaMa (big-lama, Places2 + Places Challenge; the ONNX export `Carve/LaMa-ONNX`, `lama_fp32.onnx`, fixed 512 × 512).
pub const LAMA_FILES: &[FileSpec<'static>] = &[FileSpec {
    name: "lama_fp32.onnx",
    size: Some(208_044_816),
    sha256: Some("1faef5301d78db7dda502fe59966957ec4b79dd64e16f03ed96913c7a4eb68d6"),
    max: 208_044_816,
}];

/// MI-GAN: code and weights are MIT (Picsart AI Research; `LICENSE` and `LICENSE-WEIGHTS` in the repository, checked
/// 2026-12-09). Trained on Places2, a research dataset whose terms the maintainers should know before a release.
pub const MIGAN: ModelInfo = ModelInfo {
    key: "migan",
    dir_name: "migan-512",
    title: "MI-GAN",
    purpose: lcc_brand::msgid("Content-Aware fill for Remove (small and fast; the default)"),
    files: MIGAN_FILES,
    license_name: "MIT",
    license_url: "https://github.com/Picsart-AI-Research/MI-GAN/blob/main/LICENSE-WEIGHTS",
    page_url: "https://github.com/Picsart-AI-Research/MI-GAN",
    default_mirrors: &["https://huggingface.co/andraniksargsyan/migan/resolve/1538c135034b8cfe7a8472f34d09c8a5a45b17a7"],
    mirrors_env: "MIGAN_MIRRORS",
    offered: true,
    companions: &[],
    credit: lcc_brand::msgid("Trained on Places2 (MIT CSAIL)."),
};

/// LaMa: Apache-2.0 (Samsung Research; the `LICENSE` file of the repository and the Hugging Face model card, checked
/// 2026-12-09).
pub const LAMA: ModelInfo = ModelInfo {
    key: "lama",
    dir_name: "lama-512",
    title: "LaMa",
    purpose: lcc_brand::msgid("Content-Aware fill for Remove (large and slower; may fill big areas better)"),
    files: LAMA_FILES,
    license_name: "Apache-2.0",
    license_url: "https://github.com/advimman/lama/blob/main/LICENSE",
    page_url: "https://github.com/advimman/lama",
    default_mirrors: &["https://huggingface.co/Carve/LaMa-ONNX/resolve/c3c0c9e468934d62e79c329e35d82dd09ff8c444"],
    mirrors_env: "LAMA_MIRRORS",
    offered: true,
    companions: &[],
    credit: lcc_brand::msgid("Trained on Places2 (MIT CSAIL)."),
};

/// FLUX.2 [klein] 4B for generative fill on this computer (issue #1865): the ONNX export
/// `cgb/flux2-klein-4b-onnx-webgpu` (Apache-2.0, like Black Forest Labs' weights it was made from): Qwen3-4B text
/// encoder at 4 bits, the transformer at 8 bits, the VAE encoder and decoder in float. Sizes and SHA-256 from the
/// repository's file listing at the pinned revision (2026-12-11). The graphs read their weights from the `.data` files
/// beside them, so every file sits in one folder.
pub const FLUX2_KLEIN_FILES: &[FileSpec<'static>] = &[
    FileSpec {
        name: "text_encoder_q4.onnx",
        size: Some(5_341_471),
        sha256: Some("e1670f1d203cf2e5cadecce4b2c13d436eefa228a66b7bc6bc629074e9dc0a1b"),
        max: 5_341_471,
    },
    FileSpec {
        name: "text_encoder_q4-00000.data",
        size: Some(1_599_733_760),
        sha256: Some("ed37b81331f4eda3bc150448f2d360b4e42951c57dcb9874ec8d0c7c78fa6f6d"),
        max: 1_599_733_760,
    },
    FileSpec {
        name: "text_encoder_q4-00001.data",
        size: Some(594_170_880),
        sha256: Some("89040c34be052e09698afad17bfea3e1158306369612ae347655dfbd4cfa0f3f"),
        max: 594_170_880,
    },
    FileSpec {
        name: "transformer_q8.onnx",
        size: Some(4_991_601),
        sha256: Some("1c56c0b6ce5ce474a5ae5cc126ec3201516540e7f743de308dc07c9e72fb6102"),
        max: 4_991_601,
    },
    FileSpec {
        name: "transformer_q8-00000.data",
        size: Some(1_585_446_912),
        sha256: Some("80aa4b75cdab0395f4374c51eecb59e005a6f81b3e573dddd9826a865bcd11be"),
        max: 1_585_446_912,
    },
    FileSpec {
        name: "transformer_q8-00001.data",
        size: Some(1_566_572_544),
        sha256: Some("32576185e1f0ab3937141b0c57acad1f37f298c5e7951b3367096c129e5eca28"),
        max: 1_566_572_544,
    },
    FileSpec {
        name: "transformer_q8-00002.data",
        size: Some(981_258_240),
        sha256: Some("5062b615c62206a2dad22ce01fec6f674b0421336179cadec93fec77d1b2b455"),
        max: 981_258_240,
    },
    FileSpec {
        name: "vae_encoder.onnx",
        size: Some(596_081),
        sha256: Some("f7cc93e70cc3a9555cb7bf1b02d2eaab83d706cf0a4ddf6da86dffb56daf05f9"),
        max: 596_081,
    },
    FileSpec {
        name: "vae_encoder.onnx.data",
        size: Some(137_756_672),
        sha256: Some("9ac7e0847f5b1a6a077ad38688042a53bc004e986d15dc8c0e37a962aad68671"),
        max: 137_756_672,
    },
    FileSpec {
        name: "vae_decoder.onnx",
        size: Some(760_826),
        sha256: Some("05f3f6de75b760d5f3b6cbd6efa40ddc8bb7bc4dad58c1dabc85e96383871a7d"),
        max: 760_826,
    },
    FileSpec {
        name: "vae_decoder.onnx.data",
        size: Some(198_508_544),
        sha256: Some("357f7da253bfb9e3d5762a4f64fd126eae53b8b79466b7da2da2784d5fce89ae"),
        max: 198_508_544,
    },
];

/// The model's tokenizer, kept under `tokenizer/` in the repository.
const FLUX2_KLEIN_TOKENIZER: FileSpec<'static> = FileSpec {
    name: "tokenizer.json",
    size: Some(11_422_654),
    sha256: Some("aeb13307a71acd8fe81861d94ad54ab689df773318809eed3cbe794b4492dae4"),
    max: 11_422_654,
};

const FLUX2_KLEIN_REVISION: &str = "https://huggingface.co/cgb/flux2-klein-4b-onnx-webgpu/resolve/3bffc0efef1d9f84727036cdbc44df3b6ab51131";

/// FLUX.2 [klein] 4B: Apache-2.0 (the weights' model card at black-forest-labs/FLUX.2-klein-4B, and the export's;
/// checked 2026-12-11). Its 9B sibling is under a non-commercial licence and is not offered.
pub const FLUX2_KLEIN: ModelInfo = ModelInfo {
    key: "flux2-klein",
    dir_name: "flux2-klein-4b",
    title: "FLUX.2 klein 4B",
    purpose: lcc_brand::msgid(
        "Generative Fill on this computer: Remove and Generate with a prompt, nothing sent anywhere (about 6.7 GB; best with a graphics card with 8 GB of memory)",
    ),
    files: FLUX2_KLEIN_FILES,
    license_name: "Apache-2.0",
    license_url: "https://huggingface.co/black-forest-labs/FLUX.2-klein-4B",
    page_url: "https://huggingface.co/cgb/flux2-klein-4b-onnx-webgpu",
    default_mirrors: &[FLUX2_KLEIN_REVISION],
    mirrors_env: "FLUX2_KLEIN_MIRRORS",
    offered: true,
    companions: &[Companion {
        file: FLUX2_KLEIN_TOKENIZER,
        base: "https://huggingface.co/cgb/flux2-klein-4b-onnx-webgpu/resolve/3bffc0efef1d9f84727036cdbc44df3b6ab51131/tokenizer",
    }],
    credit: lcc_brand::msgid("FLUX.2 [klein] by Black Forest Labs; text encoder Qwen3-4B by Alibaba Cloud (Apache-2.0); ONNX export by cgb."),
};

/// Every model of this registry, in display order.
pub const MODELS: &[&ModelInfo] = &[&PEOPLE, &FACE, &SAM2, &DESCRIBE, &SCENE, &DEPTH, &MIGAN, &LAMA, &FLUX2_KLEIN];

pub fn by_key(key: &str) -> Option<&'static ModelInfo> {
    MODELS.iter().copied().find(|m| m.key == key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_model_is_pinned_and_has_a_location() {
        for m in MODELS {
            assert!(by_key(m.key).is_some());
            assert!(!m.default_mirrors.is_empty() && m.default_mirrors.iter().all(|u| u.starts_with("https://")), "{}", m.key);
            assert!(m.files.iter().all(|f| f.size.is_some() && f.sha256.is_some()), "{}", m.key);
            assert!(m.size() > 0);
        }
        assert!(by_key("nope").is_none());
    }

    #[test]
    fn the_mediapipe_entries_download_what_lcc_tflite_pins() {
        for (m, tf) in [(&PEOPLE, &lcc_tflite::models::PEOPLE), (&FACE, &lcc_tflite::models::FACE)] {
            let names: Vec<&str> = m.files.iter().chain(m.companions.iter().map(|c| &c.file)).map(|f| f.name).collect();
            let pinned: Vec<&str> = tf.files.iter().map(|f| f.name).collect();
            assert_eq!(names, pinned, "{}", m.key);
            for f in tf.files {
                let base = m.companions.iter().find(|c| c.file.name == f.name).map_or(m.default_mirrors[0], |c| c.base);
                assert_eq!(format!("{base}/{}", f.name), f.url);
            }
        }
    }

    #[test]
    fn the_describe_entry_downloads_what_the_detector_loads() {
        let d = by_key("describe").unwrap();
        assert!(d.offered && d.default_mirrors.iter().all(|u| u.starts_with("https://huggingface.co/google/")));
        assert!(crate::owl::OWL_FILES.iter().all(|f| d.files.iter().any(|s| s.name == *f)), "the loader's files are the pinned ones");
    }

    #[test]
    fn installed_needs_every_file_at_its_size() {
        let dir = std::env::temp_dir().join(format!("lcc-models-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!SAM2.installed_in(&dir));
        std::fs::write(dir.join("config.json"), vec![b' '; 5_695]).unwrap();
        std::fs::write(dir.join("model.safetensors"), b"short").unwrap();
        assert!(!SAM2.installed_in(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
