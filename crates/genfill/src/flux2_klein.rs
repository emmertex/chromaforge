//! The files of FLUX.2 [klein] 4B as generative fill on this computer reads them, with their pinned sizes and
//! hashes. This is the only list of them: the download (`lcc_segment::models::FLUX2_KLEIN`) and the code that loads the
//! model (`local`) both read it.

use lcc_fetch::FileSpec;

/// FLUX.2 [klein] 4B for generative fill on this computer (issue #1865): the ONNX export
/// `cgb/flux2-klein-4b-onnx-webgpu` (Apache-2.0, like Black Forest Labs' weights it was made from): Qwen3-4B text
/// encoder at 4 bits, the transformer at 8 bits, the VAE encoder and decoder in float. Sizes and SHA-256 from the
/// repository's file listing at the pinned revision (2026-12-11). The graphs read their weights from the `.data` files
/// beside them, so every file sits in one folder.
pub const FILES: &[FileSpec<'static>] = &[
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
pub const TOKENIZER: FileSpec<'static> = FileSpec {
    name: "tokenizer.json",
    size: Some(11_422_654),
    sha256: Some("aeb13307a71acd8fe81861d94ad54ab689df773318809eed3cbe794b4492dae4"),
    max: 11_422_654,
};
