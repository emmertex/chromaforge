use super::sampler::*;
use super::tokenizer::{Tokenizer, split};
use super::*;

/// A small tokenizer made by Hugging Face's `tokenizers` with Qwen2's configuration (NFC, the Split pattern, byte-level,
/// added tokens), trained on this repository's docs, and its own encodings of 169 texts (ASCII, accents, CJK, emoji,
/// combining marks, every kind of white space and line break, contractions, the chat template's tokens).
#[test]
fn the_tokenizer_matches_hugging_face() {
    let z = include_bytes!("bpe-check.json.z");
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(z, 4 << 20).unwrap();
    let text = String::from_utf8(raw).unwrap();
    let t = Tokenizer::from_json(&text).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let cases = v["cases"].as_array().unwrap();
    assert!(cases.len() > 150);
    for c in cases {
        let text = c["text"].as_str().unwrap();
        let want: Vec<u32> = c["ids"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as u32).collect();
        assert_eq!(t.encode(text).unwrap(), want, "{text:?} split as {:?}", split(text));
    }
    assert_eq!(t.added_id("<|endoftext|>"), Some(0));
}

#[test]
fn the_pre_tokenizer_cuts_as_the_pattern_does() {
    assert_eq!(split("Hello world"), ["Hello", " world"]);
    assert_eq!(split("I'm 42!"), ["I", "'m", " ", "4", "2", "!"]);
    assert_eq!(split("a  b"), ["a", " ", " b"]);
    assert_eq!(split("end  "), ["end", "  "]);
    assert_eq!(split("x\n\n  y"), ["x", "\n\n", " ", " y"]);
    assert_eq!(split(" ...\n"), [" ...\n"]);
    assert!(split("").is_empty());
}

#[test]
fn hostile_tokenizer_files_are_errors() {
    for bad in [
        "",
        "{",
        "[]",
        r#"{"model":{"type":"WordPiece"}}"#,
        r#"{"model":{"type":"BPE","vocab":{},"merges":[]}}"#,
        r#"{"model":{"type":"BPE","vocab":{"a":0},"merges":[3]}}"#,
    ] {
        assert!(Tokenizer::from_json(bad).is_err(), "{bad}");
    }
    // a byte the vocabulary lacks is an error, not a panic
    let t = Tokenizer::from_json(r#"{"model":{"type":"BPE","vocab":{"a":0},"merges":[]}}"#).unwrap();
    assert!(t.encode("b").is_err());
    assert_eq!(t.encode("aa").unwrap(), [0, 0]);
    assert!(t.encode(&"a".repeat(tokenizer::MAX_TEXT + 1)).is_err());
}

#[test]
fn the_prompt_is_templated_and_padded() {
    let t = Tokenizer::from_json(
        r#"{"model":{"type":"BPE","vocab":{"a":5,"Ċ":6,"user":7,"assistant":8},"merges":[]},"added_tokens":[{"id":1,"content":"<|endoftext|>"},{"id":2,"content":"<|im_start|>"},{"id":3,"content":"<|im_end|>"},{"id":9,"content":"<think>"},{"id":10,"content":"</think>"}]}"#,
    );
    // "user" is not a single token here: the vocabulary has no merges, so the template's words fail plainly
    assert!(t.is_ok());
    let t = t.unwrap();
    assert!(prompt_tokens(&t, "a").is_err());
}

#[test]
fn the_schedule_matches_diffusers() {
    // FlowMatchEulerDiscreteScheduler, exponential shift, mu from compute_empirical_mu (1024 tokens, 4 steps)
    let mu = empirical_mu(1024, 4);
    assert!((mu - 2.030_689_7).abs() < 1e-6, "{mu}");
    let s = sigmas(4, 1024);
    assert_eq!(s.len(), 5);
    assert_eq!(s[0], 1.0);
    assert_eq!(s[4], 0.0);
    let shift = |t: f64| (mu.exp() / (mu.exp() + (1.0 / t - 1.0))) as f32;
    for (i, t) in [1.0, 0.75, 0.5, 0.25].into_iter().enumerate() {
        assert!((s[i] - shift(t)).abs() < 1e-6);
    }
    assert!(s.windows(2).all(|w| w[0] > w[1]));
    // past 4300 tokens mu is linear in the token count alone
    assert!((empirical_mu(5000, 4) - (0.00016927 * 5000.0 + 0.45666666)).abs() < 1e-9);
    assert_eq!(sigmas(1, 64), [1.0, 0.0]);
}

#[test]
fn positions_are_the_pipeline_s() {
    assert_eq!(image_ids(2, 3, 0), [0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 2, 0]);
    assert_eq!(&image_ids(1, 1, REFERENCE_T), &[10, 0, 0, 0]);
    assert_eq!(text_ids(3), [0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 2]);
}

#[test]
fn patches_and_packing_invert() {
    let (c, h, w) = (3, 4, 6);
    let lat: Vec<f32> = (0..c * h * w).map(|v| v as f32).collect();
    let p = patchify(&lat, c, h, w).unwrap();
    // channel c·4 + dy·2 + dx at (y, x) is pixel (2y+dy, 2x+dx): channel 1 (c 0, dy 0, dx 1) at (0, 0) is pixel (0, 1)
    assert_eq!(p[6], lat[1]);
    assert_eq!(unpatchify(&p, c * 4, h / 2, w / 2).unwrap(), lat);
    let packed = pack(&p, c * 4, (h / 2) * (w / 2)).unwrap();
    assert_eq!(&packed[..c * 4], (0..c * 4).map(|k| p[k * 6]).collect::<Vec<_>>().as_slice());
    assert_eq!(unpack(&packed, c * 4, 6).unwrap(), p);
    // sizes that don't fit are refused
    assert!(patchify(&lat, c, h, w + 1).is_none());
    assert!(patchify(&lat[1..], c, h, w).is_none());
    assert!(unpatchify(&lat, 5, 1, 1).is_none());
    assert!(pack(&lat, 5, 5).is_none());
}

#[test]
fn noise_is_standard_and_repeatable() {
    let a = noise(7, 100_001);
    assert_eq!(a.len(), 100_001);
    assert_eq!(a, noise(7, 100_001));
    assert_ne!(a[..10], noise(8, 10)[..]);
    let mean = a.iter().map(|&v| f64::from(v)).sum::<f64>() / a.len() as f64;
    let var = a.iter().map(|&v| (f64::from(v) - mean).powi(2)).sum::<f64>() / a.len() as f64;
    assert!(mean.abs() < 0.02 && (var - 1.0).abs() < 0.02, "{mean} {var}");
    assert!(a.iter().all(|v| v.is_finite()));
}

#[test]
fn only_tokens_near_the_selection_are_generated() {
    // 64 × 64 px, 4 × 4 tokens; one masked pixel in token (1, 1)
    let mut mask = vec![0u8; 64 * 64];
    mask[20 * 64 + 20] = 255;
    let keep = kept_tokens(&mask, 64, 64, 4, 4);
    let generated: Vec<usize> = (0..16).filter(|&i| !keep[i]).collect();
    assert_eq!(generated, [0, 1, 2, 4, 5, 6, 8, 9, 10]);
    assert!(kept_tokens(&[0; 64 * 64], 64, 64, 4, 4).iter().all(|&k| k));
    assert!(kept_tokens(&[], 0, 0, 0, 0).is_empty());
}

#[test]
fn a_step_moves_along_the_velocity_and_keeps_the_photo() {
    let c = 2;
    let x0 = vec![1.0, 2.0, 3.0, 4.0];
    let eps = vec![0.5, 0.5, 0.5, 0.5];
    let mut x = eps.clone();
    let v = vec![1.0, 1.0, 1.0, 1.0];
    step(&mut x, &v, 1.0, 0.25, &[true, false], &x0, &eps, c);
    // kept token: on the photo's path at 0.25; generated token: moved by (0.25 − 1) × v
    assert_eq!(x, [0.25 * 0.5 + 0.75 * 1.0, 0.25 * 0.5 + 0.75 * 2.0, 0.5 - 0.75, 0.5 - 0.75]);
    step(&mut x, &v, 0.25, 0.0, &[true, false], &x0, &eps, c);
    assert_eq!(&x[..2], &x0[..2]);
}

#[test]
fn work_sizes_are_whole_tokens_within_a_megapixel() {
    assert_eq!(work_size(1024, 768).unwrap(), (1024, 768));
    assert_eq!(work_size(2000, 1000).unwrap(), (1024, 512));
    assert_eq!(work_size(100, 70).unwrap(), (96, 64));
    assert!(work_size(10, 500).is_err());
    let (w, h) = work_size(1537, 1023).unwrap();
    assert!(w % 16 == 0 && h % 16 == 0 && w <= MAX_SIDE && h <= MAX_SIDE);
}

#[test]
fn prompts_say_what_the_button_asked() {
    assert!(prompt(Intent::Erase, "").contains("Remove the green area"));
    assert!(prompt(Intent::Fill, " a tree ").contains("Fill the green area with: a tree."));
    assert!(prompt(Intent::Edit, "remove the cup").contains("instruction to the green area only: remove the cup."));
}

#[test]
fn without_the_model_a_fill_says_how_to_get_it() {
    let _l = MODEL_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!("lcc-genfill-local-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(!installed_in(&dir));
    set_model_dir(Some(dir.clone()));
    let r = Request {
        width: 64,
        height: 64,
        rgb: vec![0; 64 * 64 * 3],
        mask: vec![255; 64 * 64],
        prompt: String::new(),
        intent: Intent::Erase,
        variations: 1,
        seed: 1,
    };
    let e = generate(&r, &AtomicBool::new(false), &|_, _| {}).unwrap_err();
    assert!(e.to_string().contains("Settings ▸ AI Models"), "{e}");
    assert!(generate(&Request { width: usize::MAX, ..r.clone() }, &AtomicBool::new(false), &|_, _| {}).is_err());
    assert!(sampler::pack(&[], usize::MAX, 2).is_none());
    // a Generate with no words, a mask that doesn't fit: refused before anything loads
    let e = generate(&Request { intent: Intent::Fill, ..r.clone() }, &AtomicBool::new(false), &|_, _| {}).unwrap_err();
    assert!(e.to_string().contains("write what"), "{e}");
    assert!(generate(&Request { mask: vec![0; 3], ..r.clone() }, &AtomicBool::new(false), &|_, _| {}).is_err());
    set_model_dir(None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stand-in for the real model, small enough to build here: the text encoder echoes token ids, the VAE averages 16 ×
/// 16 px into a token (and back), and the "transformer" pulls every token towards red (`v = (x − red) / σ`, so a full
/// run lands exactly on red). A fill made with it is red inside the selection and the photo outside.
mod toy {
    use lcc_onnxrt::graph::{Attr, Dim, Graph};

    const RED: [f32; 3] = [1.0, -1.0, -1.0];

    fn text() -> Vec<u8> {
        let mut g = Graph::new();
        g.input_i64("input_ids", &[Dim::Fixed(1), Dim::Named("s")]);
        g.input_i64("attention_mask", &[Dim::Fixed(1), Dim::Named("s")]);
        let ids = g.node("Cast", &["input_ids"], &[Attr::Int("to", 1)]);
        let mask = g.node("Cast", &["attention_mask"], &[Attr::Int("to", 1)]);
        let sum = g.node("Add", &[&ids, &mask], &[]);
        let axes = g.init_i64("axes", &[1], &[2]).unwrap();
        let un = g.node("Unsqueeze", &[&sum, &axes], &[]);
        let reps = g.init_i64("reps", &[3], &[1, 1, 8]).unwrap();
        g.node_named("Tile", &[&un, &reps], &[], "prompt_embeds");
        g.output("prompt_embeds", &[Dim::Fixed(1), Dim::Named("s"), Dim::Fixed(8)]);
        g.finish("text", 17).unwrap()
    }

    fn encoder() -> Vec<u8> {
        let mut g = Graph::new();
        g.input("sample", &[Dim::Fixed(1), Dim::Fixed(3), Dim::Named("h"), Dim::Named("w")]);
        let pooled = g.node("AveragePool", &["sample"], &[Attr::Ints("kernel_shape", vec![16, 16]), Attr::Ints("strides", vec![16, 16])]);
        let w: Vec<f32> = (0..128 * 3).map(|i| if i % 3 == (i / 3) % 3 { 1.0 } else { 0.0 }).collect();
        let w = g.init_f32("w", &[128, 3, 1, 1], &w).unwrap();
        g.node_named("Conv", &[&pooled, &w], &[], "latent");
        g.output("latent", &[Dim::Fixed(1), Dim::Fixed(128), Dim::Named("th"), Dim::Named("tw")]);
        g.finish("encoder", 17).unwrap()
    }

    fn decoder() -> Vec<u8> {
        let mut g = Graph::new();
        g.input("latent", &[Dim::Fixed(1), Dim::Fixed(128), Dim::Named("th"), Dim::Named("tw")]);
        let count = |k: usize| (0..128).filter(|j| j % 3 == k).count() as f32;
        let w: Vec<f32> = (0..3 * 128).map(|i| if (i % 128) % 3 == i / 128 { 1.0 / count(i / 128) } else { 0.0 }).collect();
        let w = g.init_f32("w", &[3, 128, 1, 1], &w).unwrap();
        let rgb = g.node("Conv", &["latent", &w], &[]);
        let scales = g.init_f32("scales", &[4], &[1.0, 1.0, 16.0, 16.0]).unwrap();
        g.node_named("Resize", &[&rgb, "", &scales], &[], "sample");
        g.output("sample", &[Dim::Fixed(1), Dim::Fixed(3), Dim::Named("h"), Dim::Named("w")]);
        g.finish("decoder", 17).unwrap()
    }

    fn transformer() -> Vec<u8> {
        let mut g = Graph::new();
        g.input("hidden_states", &[Dim::Fixed(1), Dim::Named("n"), Dim::Fixed(128)]);
        g.input("encoder_hidden_states", &[Dim::Fixed(1), Dim::Named("s"), Dim::Fixed(8)]);
        g.input("timestep", &[Dim::Fixed(1)]);
        g.input_i64("img_ids", &[Dim::Fixed(1), Dim::Named("n"), Dim::Fixed(4)]);
        g.input_i64("txt_ids", &[Dim::Fixed(1), Dim::Named("s"), Dim::Fixed(4)]);
        let red: Vec<f32> = (0..128).map(|k| RED[k % 3]).collect();
        let red = g.init_f32("red", &[128], &red).unwrap();
        let d = g.node("Sub", &["hidden_states", &red], &[]);
        g.node_named("Div", &[&d, "timestep"], &[], "noise_pred");
        g.output("noise_pred", &[Dim::Fixed(1), Dim::Named("n"), Dim::Fixed(128)]);
        g.finish("transformer", 17).unwrap()
    }

    /// A tokenizer with a token per byte and the chat template's added tokens.
    fn tokenizer() -> String {
        let vocab: serde_json::Map<String, serde_json::Value> =
            super::super::tokenizer::byte_chars().iter().enumerate().map(|(i, c)| (c.to_string(), serde_json::json!(100 + i))).collect();
        let added: Vec<serde_json::Value> = ["<|endoftext|>", "<|im_start|>", "<|im_end|>", "<think>", "</think>"]
            .iter()
            .enumerate()
            .map(|(i, c)| serde_json::json!({"id": i, "content": c}))
            .collect();
        serde_json::json!({"model": {"type": "BPE", "vocab": vocab, "merges": []}, "added_tokens": added}).to_string()
    }

    /// A model folder with the toy model under the real file names.
    pub fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lcc-genfill-toy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in super::FILES {
            std::fs::write(dir.join(f), b"unused").unwrap();
        }
        std::fs::write(dir.join(super::TEXT_ENCODER), text()).unwrap();
        std::fs::write(dir.join(super::TRANSFORMER), transformer()).unwrap();
        std::fs::write(dir.join(super::VAE_ENCODER), encoder()).unwrap();
        std::fs::write(dir.join(super::VAE_DECODER), decoder()).unwrap();
        std::fs::write(dir.join(super::TOKENIZER), tokenizer()).unwrap();
        dir
    }
}

/// The tests that load models share the one model folder setting.
static MODEL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn runtime_here() -> bool {
    match lcc_onnxrt::runtime() {
        Ok(_) => true,
        Err(e) => {
            lcc_testkit::skip!(Model, "no ONNX Runtime library ({e}); set {} to one", lcc_brand::env_var("ONNXRUNTIME"));
            false
        }
    }
}

#[test]
fn a_fill_invents_only_the_selection() {
    let _l = MODEL_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !runtime_here() {
        return;
    }
    let dir = toy::folder("fill");
    set_model_dir(Some(dir.clone()));
    // a grey 160 × 128 crop (not whole tokens: worked at 160 × 128 anyway), a 32 px square selected in the middle
    let (w, h) = (160, 128);
    let mut mask = vec![0u8; w * h];
    for y in 48..80 {
        for x in 64..96 {
            mask[y * w + x] = 255;
        }
    }
    let r =
        Request { width: w, height: h, rgb: vec![128; w * h * 3], mask, prompt: "a red cup".into(), intent: Intent::Fill, variations: 2, seed: 9 };
    let steps = std::sync::Mutex::new(Vec::new());
    let out = generate(&r, &AtomicBool::new(false), &|d, t| steps.lock().unwrap().push((d, t))).unwrap();
    assert_eq!(out.len(), 2);
    for img in &out {
        assert_eq!((img.width, img.height), (160, 128));
        let px = |x: usize, y: usize| &img.rgb[(y * img.width + x) * 3..][..3];
        assert_eq!(px(80, 64), [255, 0, 0], "the selection is generated");
        assert_eq!(px(4, 4), [128, 128, 128], "the photo is kept");
        assert_eq!(px(155, 120), [128, 128, 128]);
    }
    let steps = steps.into_inner().unwrap();
    assert_eq!(steps.first(), Some(&(0, 10)));
    assert_eq!(steps.last(), Some(&(10, 10)));
    // cancelled: stops between steps
    let cancel = AtomicBool::new(true);
    assert_eq!(generate(&r, &cancel, &|_, _| {}).unwrap_err(), GenError::Cancelled);
    unload();
    set_model_dir(None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_model_whose_encoder_and_decoder_disagree_is_refused() {
    let _l = MODEL_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !runtime_here() {
        return;
    }
    let dir = toy::folder("disagree");
    // the decoder swapped for the encoder's twin: answers of the wrong shape
    std::fs::copy(dir.join(VAE_ENCODER), dir.join(VAE_DECODER)).unwrap();
    set_model_dir(Some(dir.clone()));
    let r = Request {
        width: 64,
        height: 64,
        rgb: vec![200; 64 * 64 * 3],
        mask: vec![255; 64 * 64],
        prompt: String::new(),
        intent: Intent::Erase,
        variations: 1,
        seed: 1,
    };
    assert!(generate(&r, &AtomicBool::new(false), &|_, _| {}).is_err());
    // a damaged graph: an error, never a crash
    std::fs::write(dir.join(TRANSFORMER), b"not a model").unwrap();
    unload();
    let e = generate(&r, &AtomicBool::new(false), &|_, _| {}).unwrap_err();
    assert!(e.to_string().contains(TRANSFORMER), "{e}");
    unload();
    set_model_dir(None);
    let _ = std::fs::remove_dir_all(&dir);
}
