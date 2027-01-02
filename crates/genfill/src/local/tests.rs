use super::sampler::*;
use super::tokenizer::{Tokenizer, split};
use super::*;
use crate::cloud::marked_prompt;
use serde_json::json;
use std::path::Path;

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

/// A tokenizer file with a token per byte (id 100 + the byte), the chat template's tokens (ids 0 to 4) and Qwen2's
/// normalizer and pre-tokenizer.
fn byte_tokenizer() -> serde_json::Value {
    let vocab: serde_json::Map<String, serde_json::Value> =
        tokenizer::byte_chars().iter().enumerate().map(|(i, c)| (c.to_string(), json!(100 + i))).collect();
    let added: Vec<serde_json::Value> = ["<|endoftext|>", "<|im_start|>", "<|im_end|>", "<think>", "</think>"]
        .iter()
        .enumerate()
        .map(|(i, c)| json!({"id": i, "content": c}))
        .collect();
    json!({
        "normalizer": {"type": "NFC"},
        "pre_tokenizer": {"type": "Sequence", "pretokenizers": [
            {"type": "Split", "pattern": {"Regex": tokenizer::SPLIT_PATTERN}, "behavior": "Isolated", "invert": false},
            {"type": "ByteLevel", "add_prefix_space": false, "trim_offsets": false, "use_regex": false},
        ]},
        "model": {"type": "BPE", "vocab": vocab, "merges": []},
        "added_tokens": added,
    })
}

fn load(v: &serde_json::Value) -> Result<Tokenizer, String> {
    Tokenizer::from_json(&v.to_string())
}

#[test]
fn hostile_tokenizer_files_are_errors() {
    for bad in ["", "{", "[]"] {
        assert!(Tokenizer::from_json(bad).is_err(), "{bad}");
    }
    let good = byte_tokenizer();
    assert!(load(&good).is_ok());
    // one thing wrong at a time: `at` is where, `None` removes it
    let bad: &[(&str, Option<serde_json::Value>)] = &[
        ("/model/type", Some(json!("WordPiece"))),
        ("/model/vocab", Some(json!({}))),
        ("/model/vocab/a", Some(json!("5"))),
        ("/model/vocab/a", Some(json!(-1))),
        ("/model/vocab/a", Some(json!(1u64 << 32))),
        ("/model/merges", Some(json!([3]))),
        ("/added_tokens", None),
        ("/added_tokens", Some(json!({}))),
        ("/added_tokens/0", Some(json!("<|endoftext|>"))),
        ("/added_tokens/0/id", None),
        ("/added_tokens/0/id", Some(json!("0"))),
        ("/added_tokens/0/id", Some(json!(1u64 << 32))),
        ("/added_tokens/0/content", None),
        ("/added_tokens/0/content", Some(json!(""))),
        ("/normalizer", None),
        ("/normalizer", Some(json!(null))),
        ("/normalizer/type", Some(json!("NFKC"))),
        ("/pre_tokenizer", None),
        ("/pre_tokenizer/type", Some(json!("ByteLevel"))),
        ("/pre_tokenizer/pretokenizers", Some(json!([]))),
        ("/pre_tokenizer/pretokenizers/0/type", Some(json!("Whitespace"))),
        ("/pre_tokenizer/pretokenizers/0/pattern/Regex", Some(json!("\\s+"))),
        ("/pre_tokenizer/pretokenizers/0/behavior", Some(json!("Removed"))),
        ("/pre_tokenizer/pretokenizers/0/invert", Some(json!(true))),
        ("/pre_tokenizer/pretokenizers/1/type", Some(json!("Metaspace"))),
        ("/pre_tokenizer/pretokenizers/1/add_prefix_space", Some(json!(true))),
        ("/pre_tokenizer/pretokenizers/1/add_prefix_space", None),
        ("/pre_tokenizer/pretokenizers/1/use_regex", Some(json!(true))),
        ("/pre_tokenizer/pretokenizers/1/use_regex", None),
    ];
    for (at, value) in bad {
        let mut v = good.clone();
        let (parent, key) = at.rsplit_once('/').unwrap();
        let parent = v.pointer_mut(parent).unwrap();
        match (parent, value) {
            (serde_json::Value::Array(a), Some(x)) => a[key.parse::<usize>().unwrap()] = x.clone(),
            (serde_json::Value::Object(o), Some(x)) => drop(o.insert(key.to_string(), x.clone())),
            (serde_json::Value::Object(o), None) => assert!(o.remove(key).is_some(), "{at}"),
            _ => panic!("{at}"),
        }
        assert!(load(&v).is_err(), "{at} = {value:?}");
    }
    for name in tokenizer::TEMPLATE_TOKENS {
        let mut v = good.clone();
        v["added_tokens"].as_array_mut().unwrap().retain(|t| t["content"] != name);
        assert!(load(&v).unwrap_err().contains(name));
    }
    // a byte the vocabulary lacks is an error, not a panic
    let mut v = good;
    v["model"]["vocab"] = json!({"a": 0});
    let t = load(&v).unwrap();
    assert!(t.encode("b").is_err());
    assert_eq!(t.encode("aa").unwrap(), [0, 0]);
    assert!(t.encode(&"a".repeat(tokenizer::MAX_TEXT + 1)).is_err());
}

#[test]
fn a_very_long_piece_is_not_merged() {
    let mut v = byte_tokenizer();
    v["model"]["vocab"] = json!({"a": 1, "aa": 2});
    v["model"]["merges"] = json!([["a", "a"]]);
    let t = load(&v).unwrap();
    let max = tokenizer::MAX_WORD_SYMBOLS;
    let count = |n: usize| t.encode(&"a".repeat(n)).unwrap().len();
    assert_eq!(count(max - 1), max / 2);
    assert_eq!(count(max), max / 2);
    // past it every byte is a token of its own: nothing is lost
    assert_eq!(t.encode(&"a".repeat(max + 1)).unwrap(), vec![1; max + 1]);
}

fn bytes(s: &str) -> impl Iterator<Item = i64> + '_ {
    s.bytes().map(|b| 100 + i64::from(b))
}

#[test]
fn the_prompt_is_templated_and_padded() {
    let t = load(&byte_tokenizer()).unwrap();
    let (ids, mask) = prompt_tokens(&t, "hi").unwrap();
    // <|im_start|> 1, <|im_end|> 2, <think> 3, </think> 4, padding <|endoftext|> 0
    let mut want = vec![1];
    want.extend(bytes("user\nhi"));
    want.push(2);
    want.extend(bytes("\n"));
    want.push(1);
    want.extend(bytes("assistant\n"));
    want.push(3);
    want.extend(bytes("\n\n"));
    want.push(4);
    want.extend(bytes("\n\n"));
    assert_eq!((ids.len(), mask.len()), (TEXT_TOKENS, TEXT_TOKENS));
    assert_eq!(ids[..want.len()], want[..]);
    assert!(ids[want.len()..].iter().all(|&i| i == 0));
    assert!(mask[..want.len()].iter().all(|&m| m == 1) && mask[want.len()..].iter().all(|&m| m == 0));
}

#[test]
fn a_prompt_past_the_model_s_tokens_is_refused_not_cut() {
    let t = load(&byte_tokenizer()).unwrap();
    let template = prompt_tokens(&t, "").unwrap().1.iter().filter(|&&m| m == 1).count();
    let room = TEXT_TOKENS - template;
    for n in [room - 1, room] {
        let (ids, mask) = prompt_tokens(&t, &"a".repeat(n)).unwrap();
        assert_eq!(mask.iter().filter(|&&m| m == 1).count(), template + n);
        // the template's end is still there
        assert_eq!(ids[template + n - 3], 4);
    }
    let e = prompt_tokens(&t, &"a".repeat(room + 1)).unwrap_err().to_string();
    assert!(e.contains("513 tokens") && e.contains("512"), "{e}");
}

#[test]
fn the_crop_s_pixels_become_planes_from_minus_one_to_one() {
    let t = image_tensor(&[0, 128, 255, 255, 0, 64], 2, 1, 2, 1).unwrap();
    assert_eq!(t.shape, [1, 3, 1, 2]);
    let mid = |v: f32| v / 255.0 * 2.0 - 1.0;
    let want = [-1.0, 1.0, mid(128.0), -1.0, 1.0, mid(64.0)];
    assert!(t.data.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6), "{:?}", t.data);
    assert!(image_tensor(&[0; 5], 2, 1, 2, 1).is_err());
}

#[test]
fn an_answer_that_is_not_numbers_is_an_error_not_a_black_picture() {
    let answer = |v: f32| Tensor::new(vec![1, 3, 1, 1], vec![v, -2.0, 2.0]).unwrap();
    assert_eq!(to_rgb(&answer(0.0)).unwrap().rgb, [128, 0, 255]);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(to_rgb(&answer(bad)).is_err(), "{bad}");
        assert!(finite(&[0.0, bad], "model").is_err(), "{bad}");
    }
    assert!(finite(&[f32::MAX, f32::MIN], "model").is_ok());
    // the transformer's answer, for the generated tokens alone or with the reference's after them
    let said = |count: usize, v: f32| {
        let mut data = vec![0.5; count * TOKEN_CHANNELS];
        data[3] = v;
        Tensor::new(vec![1, count, TOKEN_CHANNELS], data).unwrap()
    };
    for count in [2, 4] {
        assert_eq!(velocity(&said(count, 0.0), 2).unwrap().len(), 2 * TOKEN_CHANNELS);
        assert!(velocity(&said(count, f32::NAN), 2).is_err());
    }
    for count in [1, 3, 5] {
        assert!(velocity(&said(count, 0.0), 2).is_err(), "{count}");
    }
}

#[test]
fn an_encoder_and_decoder_that_differ_by_more_than_the_limit_disagree() {
    assert!(round_trip_agrees(0.079_999));
    assert!(round_trip_agrees(0.08));
    assert!(!round_trip_agrees(0.080_001));
    assert!(!round_trip_agrees(f64::NAN));
    assert!(!round_trip_agrees(f64::INFINITY));
}

#[test]
fn the_model_is_kept_until_its_files_change_or_it_is_unloaded() {
    let kept: Kept<u32> = Kept::new();
    let (a, b) = (Path::new("a"), Path::new("b"));
    let stamp = |len| vec![(len, None)];
    let loads = std::cell::Cell::new(0);
    let next = || {
        loads.set(loads.get() + 1);
        Ok(loads.get())
    };
    let first = kept.get(a, stamp(1), next).unwrap();
    assert_eq!((*first, *kept.get(a, stamp(1), next).unwrap()), (1, 1));
    // replaced files, another folder
    assert_eq!(*kept.get(a, stamp(2), next).unwrap(), 2);
    assert_eq!(*kept.get(b, stamp(2), next).unwrap(), 3);
    // unloaded: freed at once, and loaded again when next wanted
    let held = std::sync::Arc::downgrade(&kept.get(b, stamp(2), next).unwrap());
    kept.unload();
    assert!(held.upgrade().is_none());
    assert_eq!(*kept.get(b, stamp(2), next).unwrap(), 4);
    // unloaded while loading: the caller gets it, and it is not kept
    let got = kept
        .get(a, stamp(1), || {
            kept.unload();
            Ok(9)
        })
        .unwrap();
    let held = std::sync::Arc::downgrade(&got);
    drop(got);
    assert!(held.upgrade().is_none());
    // a failed load keeps nothing
    assert!(kept.get(a, stamp(1), || Err(GenError::Local("no".into()))).is_err());
    assert_eq!(*kept.get(a, stamp(1), next).unwrap(), 5);
}

/// Each of the download's files counts, at exactly its pinned size.
#[test]
fn the_installed_check_asks_for_every_file_at_its_size() {
    let _l = MODEL_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let want = expected();
    assert_eq!(want.len(), crate::flux2_klein::FILES.len() + 1);
    assert!(want.iter().all(|(_, size)| size.is_some_and(|s| s > 0)), "{want:?}");
    assert!(want.contains(&(TOKENIZER, crate::flux2_klein::TOKENIZER.size)));
    for name in [TEXT_ENCODER, TRANSFORMER, VAE_ENCODER, VAE_DECODER] {
        assert!(want.iter().any(|(n, _)| *n == name), "{name}");
    }
}

#[test]
fn a_model_file_of_another_size_is_not_installed() {
    let dir = std::env::temp_dir().join(format!("lcc-genfill-sizes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("folder")).unwrap();
    let file = dir.join("a");
    let has = |size| stamp(&dir, &[("a", size)]).is_some();
    assert!(!has(Some(4)) && !has(None), "missing");
    std::fs::write(&file, b"").unwrap();
    assert!(!has(Some(0)) && !has(None), "empty");
    std::fs::write(&file, b"1234").unwrap();
    assert!(has(Some(4)) && has(None));
    assert!(!has(Some(3)) && !has(Some(5)));
    assert!(stamp(&dir, &[("folder", None)]).is_none());
    // every file counts, and a changed one shows
    assert!(stamp(&dir, &[("a", None), ("b", None)]).is_none());
    let before = stamp(&dir, &[("a", None)]).unwrap();
    std::fs::write(&file, b"12345").unwrap();
    assert_ne!(stamp(&dir, &[("a", None)]).unwrap(), before);
    let _ = std::fs::remove_dir_all(&dir);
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
    assert!(marked_prompt(Intent::Erase, "").contains("Remove the green area"));
    assert!(marked_prompt(Intent::Fill, " a tree ").contains("Fill the green area with: a tree."));
    assert!(marked_prompt(Intent::Edit, "remove the cup").contains("instruction to the green area only: remove the cup."));
    for intent in [Intent::Erase, Intent::Fill, Intent::Edit] {
        assert!(marked_prompt(intent, "x").starts_with("Part of this photo is painted solid bright green."));
    }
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

    /// A model folder with the toy model under the real file names.
    pub fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lcc-genfill-toy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (f, _) in super::expected() {
            std::fs::write(dir.join(f), b"unused").unwrap();
        }
        std::fs::write(dir.join(super::TEXT_ENCODER), text()).unwrap();
        std::fs::write(dir.join(super::TRANSFORMER), transformer()).unwrap();
        std::fs::write(dir.join(super::VAE_ENCODER), encoder()).unwrap();
        std::fs::write(dir.join(super::VAE_DECODER), decoder()).unwrap();
        std::fs::write(dir.join(super::TOKENIZER), super::byte_tokenizer().to_string()).unwrap();
        dir
    }
}

/// The tests that load models share the one model folder setting.
static MODEL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A stand-in model is in use: its files are not of the real model's sizes.
pub(super) static STAND_IN: AtomicBool = AtomicBool::new(false);

/// The stand-in model in `dir` as the model folder, until dropped.
struct StandIn(std::path::PathBuf);

impl StandIn {
    fn new(name: &str) -> StandIn {
        let dir = toy::folder(name);
        STAND_IN.store(true, Ordering::Relaxed);
        set_model_dir(Some(dir.clone()));
        StandIn(dir)
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        set_model_dir(None);
        unload();
        STAND_IN.store(false, Ordering::Relaxed);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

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
    let stand_in = StandIn::new("fill");
    let dir = stand_in.0.clone();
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
    // kept between fills, loaded again after `unload` or a replaced file, gone with a removed one
    let kept = model().unwrap();
    assert!(std::sync::Arc::ptr_eq(&kept, &model().unwrap()));
    unload();
    let again = model().unwrap();
    assert!(!std::sync::Arc::ptr_eq(&kept, &again));
    std::fs::write(dir.join(TRANSFORMER.replace(".onnx", "-00000.data")), b"replaced").unwrap();
    assert!(!std::sync::Arc::ptr_eq(&again, &model().unwrap()));
    std::fs::remove_file(dir.join(VAE_DECODER)).unwrap();
    assert!(!available());
    assert!(model().is_err());
}

#[test]
fn a_model_whose_encoder_and_decoder_disagree_is_refused() {
    let _l = MODEL_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !runtime_here() {
        return;
    }
    let stand_in = StandIn::new("disagree");
    let dir = stand_in.0.clone();
    // the decoder swapped for the encoder's twin: answers of the wrong shape
    std::fs::copy(dir.join(VAE_ENCODER), dir.join(VAE_DECODER)).unwrap();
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
    let e = generate(&r, &AtomicBool::new(false), &|_, _| {}).unwrap_err();
    assert!(e.to_string().contains(TRANSFORMER), "{e}");
}
