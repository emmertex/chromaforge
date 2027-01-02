use super::*;

/// The tests that change the saved library path take this lock: the path is process-wide state.
///
/// The tests that load the runtime take it too: the library that is loaded comes from the saved path, so a test
/// that changed the path must not run beside a test that loads the library (#2330).
static LIBRARY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Protobuf writers for a tiny ONNX model (the field numbers are ONNX's `onnx.proto`).
mod proto {
    fn varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }

    pub fn int(out: &mut Vec<u8>, field: u64, v: u64) {
        varint(out, field << 3);
        varint(out, v);
    }

    pub fn bytes(out: &mut Vec<u8>, field: u64, v: &[u8]) {
        varint(out, (field << 3) | 2);
        varint(out, v.len() as u64);
        out.extend_from_slice(v);
    }

    /// A float32 value-info for `name`, every dimension dynamic.
    fn value_info(name: &str, rank: usize) -> Vec<u8> {
        typed_info(name, rank, 1)
    }

    /// A value-info for `name` of ONNX element type `elem` (1 float, 7 int64, 10 float16), every dimension dynamic.
    fn typed_info(name: &str, rank: usize, elem: u64) -> Vec<u8> {
        let mut shape = Vec::new();
        for i in 0..rank {
            let mut dim = Vec::new();
            bytes(&mut dim, 2, format!("d{i}").as_bytes());
            bytes(&mut shape, 1, &dim);
        }
        let mut tensor = Vec::new();
        int(&mut tensor, 1, elem);
        bytes(&mut tensor, 2, &shape);
        let mut ty = Vec::new();
        bytes(&mut ty, 1, &tensor);
        let mut vi = Vec::new();
        bytes(&mut vi, 1, name.as_bytes());
        bytes(&mut vi, 2, &ty);
        vi
    }

    fn node(inputs: &[&str], output: &str, op: &str) -> Vec<u8> {
        let mut n = Vec::new();
        for i in inputs {
            bytes(&mut n, 1, i.as_bytes());
        }
        bytes(&mut n, 2, output.as_bytes());
        bytes(&mut n, 4, op.as_bytes());
        n
    }

    /// `y = h · f16(n) · w` for a half-precision vector `h` and an int64 vector `n`; `w` (3.0) is kept in the file
    /// `w.data` beside the model (external data), so only a session that opens the model file finds it.
    pub fn mixed_external() -> Vec<u8> {
        let mut w = Vec::new();
        int(&mut w, 2, 10); // FLOAT16, a scalar
        bytes(&mut w, 8, b"w");
        for (k, v) in [("location", "w.data"), ("offset", "0"), ("length", "2")] {
            let mut e = Vec::new();
            bytes(&mut e, 1, k.as_bytes());
            bytes(&mut e, 2, v.as_bytes());
            bytes(&mut w, 13, &e);
        }
        int(&mut w, 14, 1); // EXTERNAL
        let mut to = Vec::new();
        bytes(&mut to, 1, b"to");
        int(&mut to, 3, 10);
        int(&mut to, 20, 2); // INT
        let mut cast = node(&["n"], "c", "Cast");
        bytes(&mut cast, 5, &to);
        let mut graph = Vec::new();
        bytes(&mut graph, 1, &cast);
        bytes(&mut graph, 1, &node(&["h", "c"], "m", "Mul"));
        bytes(&mut graph, 1, &node(&["m", "w"], "y", "Mul"));
        bytes(&mut graph, 2, b"mixed");
        bytes(&mut graph, 5, &w);
        bytes(&mut graph, 11, &typed_info("h", 1, 10));
        bytes(&mut graph, 11, &typed_info("n", 1, 7));
        bytes(&mut graph, 12, &typed_info("y", 1, 10));
        let mut opset = Vec::new();
        int(&mut opset, 2, 17);
        let mut model = Vec::new();
        int(&mut model, 1, 8);
        bytes(&mut model, 7, &graph);
        bytes(&mut model, 8, &opset);
        model
    }

    /// `y = Relu(x · 2)` for a rank-`rank` float tensor `x`.
    pub fn relu_double(rank: usize) -> Vec<u8> {
        let mut two = Vec::new();
        int(&mut two, 2, 1); // FLOAT, a scalar
        bytes(&mut two, 8, b"two");
        bytes(&mut two, 9, &2f32.to_le_bytes());
        let mut graph = Vec::new();
        bytes(&mut graph, 1, &node(&["x", "two"], "m", "Mul"));
        bytes(&mut graph, 1, &node(&["m"], "y", "Relu"));
        bytes(&mut graph, 2, b"relu_double");
        bytes(&mut graph, 5, &two);
        bytes(&mut graph, 11, &value_info("x", rank));
        bytes(&mut graph, 12, &value_info("y", rank));
        let mut opset = Vec::new();
        int(&mut opset, 2, 17);
        let mut model = Vec::new();
        int(&mut model, 1, 8);
        bytes(&mut model, 7, &graph);
        bytes(&mut model, 8, &opset);
        model
    }
}

#[test]
fn shapes_are_checked() {
    assert!(Tensor::new(vec![1, 2, 3], vec![0.0; 6]).is_ok());
    assert!(Tensor::new(vec![1, 2, 3], vec![0.0; 5]).is_err());
    assert!(Tensor::new(vec![], vec![]).is_err());
    assert!(Tensor::new(vec![0, 3], vec![]).is_err());
    assert!(Tensor::new(vec![1; MAX_RANK + 1], vec![0.0]).is_err());
    assert!(check_shape(&[usize::MAX, 2], 4).is_err());
    assert!(check_shape(&[MAX_ELEMENTS + 1], MAX_ELEMENTS + 1).is_err());
}

#[test]
fn candidates_follow_the_setting() {
    let names = ["libonnxruntime.so"];
    assert!(candidates(Some(std::ffi::OsStr::new("off")), None, &names, true).is_empty());
    assert!(candidates(Some(std::ffi::OsStr::new(" OFF ")), None, &names, true).is_empty());
    assert_eq!(candidates(Some(std::ffi::OsStr::new("/x/libort.so")), None, &names, true), vec![PathBuf::from("/x/libort.so")]);
    // nothing set, no executable folder: only the bare names, and those only where allowed
    assert_eq!(candidates(None, None, &names, true), vec![PathBuf::from("libonnxruntime.so")]);
    assert!(candidates(None, None, &names, false).is_empty());
    // a folder that has the library
    let dir = std::env::temp_dir().join(format!("onnxrt-candidates-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    std::fs::write(dir.join("lib").join("libonnxruntime.so"), b"").unwrap();
    let found = candidates(None, Some(&dir), &names, false);
    assert_eq!(found, vec![dir.join("lib").join("libonnxruntime.so")]);
    std::fs::write(dir.join("libonnxruntime.so"), b"").unwrap();
    let override_folder = candidates(Some(dir.as_os_str()), None, &names, false);
    assert_eq!(override_folder, vec![dir.join("libonnxruntime.so")]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn providers_have_names_and_gpu_candidates() {
    for p in Provider::gpu_candidates() {
        assert!(p.is_gpu());
        assert!(!p.label().is_empty());
    }
    assert_eq!(Provider::TensorRt.id(), "tensorrt");
    assert_eq!(Provider::TensorRt.label(), "TensorRT");
    assert!(Provider::TensorRt.is_gpu());
    assert!(!Provider::Cpu.is_gpu());
}

/// A chosen library path is always saved, even when ONNX Runtime is already loaded: a shared library cannot be
/// swapped, so the answer says the path waits for the next start (#2330).
#[test]
fn a_chosen_library_is_saved_and_never_refused() {
    let _g = LIBRARY_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!("onnxrt-library-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let library = dir.join(library_names()[0]);
    std::fs::write(&library, b"").unwrap();

    // a path that does not exist is refused, and the saved path is untouched
    let before = library_override();
    let missing = dir.join("nothing-here.dll");
    assert!(set_library_override(Some(missing)).is_err());
    assert_eq!(library_override(), before);

    // a file is saved, whatever the runtime is doing
    let change = set_library_override(Some(library.clone())).unwrap();
    assert_eq!(library_override().as_deref(), Some(library.as_path()));
    // the path waits for the next start only when the library in use is a different one: the answer says which
    // one it is, and it says the same as the state the process is in
    let loaded = imp::peek().and_then(|rt| rt.ok()).map(|rt| rt.library.clone());
    let expected =
        if change_pending(Some(&library), loaded.as_deref(), imp::loaded_from_override()) { LibraryChange::AfterRestart } else { LibraryChange::Now };
    assert_eq!(change, expected);
    assert_eq!(change == LibraryChange::AfterRestart, library_change_pending());

    // a folder is saved too, and the library in it is found
    set_library_override(Some(dir.clone())).unwrap();
    assert_eq!(library_override().as_deref(), Some(dir.as_path()));
    assert_eq!(override_library_file(&dir).as_deref(), Some(library.as_path()));

    // automatic discovery again
    set_library_override(None).unwrap();
    assert_eq!(library_override(), None);

    let _ = std::fs::remove_dir_all(&dir);
}

/// The saved path and the library in use are told apart: a restart is needed only when they differ.
#[test]
fn a_pending_library_change_is_reported() {
    let _g = LIBRARY_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // nothing saved: nothing pending, unless another test already loaded a library from a path the user chose
    // (that library cannot be swapped in this process either, so the next start looks elsewhere)
    set_library_override(None).unwrap();
    assert_eq!(library_change_pending(), imp::loaded_from_override() && imp::library_in_use());

    let dir = std::env::temp_dir().join(format!("onnxrt-pending-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let library = dir.join(library_names()[0]);
    std::fs::write(&library, b"").unwrap();
    set_library_override(Some(library.clone())).unwrap();
    // the saved path is in force when nothing is loaded; when a library is in use, the path waits unless it names
    // that library
    let loaded = imp::peek().and_then(|rt| rt.ok()).map(|rt| rt.library.clone());
    assert_eq!(library_change_pending(), change_pending(Some(&library), loaded.as_deref(), imp::loaded_from_override()));

    // the same file under another name is the same file
    let link = dir.join("same-library");
    let _ = std::fs::hard_link(&library, &link);
    if link.exists() {
        assert!(same_file(&library, &link));
    }
    assert!(!same_file(&library, &dir.join("other")));
    let _ = std::fs::remove_dir_all(&dir);
    set_library_override(None).unwrap();
}

/// The decision a restart is asked for, for every state the process can be in: the library in use, the saved path,
/// and whether the library in use came from a path the user chose.
///
/// This is the behaviour that matters and cannot be reached without a runtime in the process: a shared library cannot
/// be swapped, so a path that is not the library in use waits for the next start (#2330).
#[test]
fn a_restart_is_asked_for_exactly_when_the_saved_path_is_not_the_library_in_use() {
    let dir = std::env::temp_dir().join(format!("onnxrt-pending-table-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let loaded = dir.join(library_names()[0]);
    std::fs::write(&loaded, b"").unwrap();
    let other = dir.join("another-library");
    std::fs::write(&other, b"").unwrap();
    // the same library under another name
    let link = dir.join("same-library");
    let _ = std::fs::hard_link(&loaded, &link);
    let same_under_another_name = link.exists();
    // the folder holding the library in use
    let folder = dir.join("bundle");
    std::fs::create_dir_all(&folder).unwrap();
    let in_folder = folder.join(library_names()[0]);
    let _ = std::fs::hard_link(&loaded, &in_folder);
    if !in_folder.exists() {
        std::fs::write(&in_folder, b"").unwrap();
    }

    // no library is loaded: the saved path is in force at once
    assert!(!change_pending(Some(&loaded), None, false), "nothing is loaded, so nothing waits");
    assert!(!change_pending(None, None, false), "nothing is loaded and nothing is saved");
    assert!(!change_pending(None, None, true), "nothing is loaded, so the choice is in force");

    // the library in use is the saved one: no restart
    assert!(!change_pending(Some(&loaded), Some(&loaded), false), "the saved path is the library in use");
    assert!(!change_pending(Some(&loaded), Some(&loaded), true), "the saved path is the library in use");

    // a hard link to the library in use is the same library: no restart (a symlink too, on Unix only)
    if same_under_another_name {
        assert!(!change_pending(Some(&link), Some(&loaded), false), "a hard link is the same library");
        assert!(!change_pending(Some(&loaded), Some(&link), false), "a hard link is the same library");
    }
    #[cfg(unix)]
    {
        let symlink = dir.join("symlinked-library");
        let _ = std::os::unix::fs::symlink(&loaded, &symlink);
        if symlink.exists() {
            assert!(!change_pending(Some(&symlink), Some(&loaded), false), "a symlink is the same library");
            assert!(!change_pending(Some(&loaded), Some(&symlink), false), "a symlink is the same library");
        }
    }

    // the folder holding the library in use: the library in it is the one in use
    assert!(!change_pending(Some(&folder), Some(&in_folder), false), "the folder holds the library in use");
    // a folder holding another library waits
    let other_folder = dir.join("other-bundle");
    std::fs::create_dir_all(&other_folder).unwrap();
    std::fs::write(other_folder.join(library_names()[0]), b"").unwrap();
    assert!(change_pending(Some(&other_folder), Some(&in_folder), false), "another folder waits");

    // another library: a restart, because the one in use cannot be swapped
    assert!(change_pending(Some(&other), Some(&loaded), false), "another library waits for the next start");
    assert!(change_pending(Some(&other), Some(&loaded), true), "another library waits for the next start");
    // a folder without the library in it cannot be the library in use
    let empty_folder = dir.join("empty-bundle");
    std::fs::create_dir_all(&empty_folder).unwrap();
    assert!(change_pending(Some(&empty_folder), Some(&loaded), false), "a folder without the library waits");

    // the choice was cleared while the library in use came from a path the user chose: the next start looks beside
    // the app again, so a restart is asked for
    assert!(change_pending(None, Some(&loaded), true), "the choice was cleared: the next start looks elsewhere");
    // the library in use came with the app, so clearing the choice changes nothing
    assert!(!change_pending(None, Some(&loaded), false), "the library in use came with the app");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The status says what is saved, what is loaded, and whether the app has to be started again.
#[test]
fn the_status_tells_saved_and_loaded_apart() {
    let _g = LIBRARY_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    set_library_override(None).unwrap();
    let empty = status();
    assert!(!empty.contains_key("configuredLibrary"));
    assert!(empty.contains_key("restartRequired"));

    let dir = std::env::temp_dir().join(format!("onnxrt-status-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let library = dir.join(library_names()[0]);
    std::fs::write(&library, b"").unwrap();
    set_library_override(Some(library.clone())).unwrap();
    let saved = status();
    assert_eq!(saved.get("configuredLibrary").map(String::as_str), library.to_str());
    let _ = std::fs::remove_dir_all(&dir);
    set_library_override(None).unwrap();
}

#[cfg(all(feature = "ort", not(any(target_arch = "wasm32", target_os = "android"))))]
#[test]
fn tensorrt_engine_cache_key_tracks_model_shape_runtime_device_and_precision() {
    let base = imp::tensorrt_cache_prefix(b"model-v1", "1.32.0", &[], &[1, 3, 224, 224], "0", 0, true);
    assert_eq!(base, imp::tensorrt_cache_prefix(b"model-v1", "1.32.0", &[], &[1, 3, 224, 224], "0", 0, true));
    assert_ne!(base, imp::tensorrt_cache_prefix(b"model-v2", "1.32.0", &[], &[1, 3, 224, 224], "0", 0, true));
    assert_ne!(base, imp::tensorrt_cache_prefix(b"model-v1", "1.32.0", &[], &[1, 3, 256, 256], "0", 0, true));
    assert_ne!(base, imp::tensorrt_cache_prefix(b"model-v1", "1.33.0", &[], &[1, 3, 224, 224], "0", 0, true));
    assert_ne!(base, imp::tensorrt_cache_prefix(b"model-v1", "1.32.0", &[], &[1, 3, 224, 224], "1", 0, true));
    assert_ne!(base, imp::tensorrt_cache_prefix(b"model-v1", "1.32.0", &[], &[1, 3, 224, 224], "0", 1, true));
    assert_ne!(base, imp::tensorrt_cache_prefix(b"model-v1", "1.32.0", &[], &[1, 3, 224, 224], "0", 0, false));
    let fixed = vec![("height".to_string(), 224)];
    assert_ne!(base, imp::tensorrt_cache_prefix(b"model-v1", "1.32.0", &fixed, &[1, 3, 224, 224], "0", 0, true));
    // a file name of 32 hex digits
    assert_eq!(base.len(), 32);
    assert!(base.bytes().all(|b| b.is_ascii_hexdigit()));
}

/// Two lists of named sizes whose bytes run together to the same thing if the names are not delimited: "ab" with
/// size 0 then "c", against "a" with size 98 ('b') then "\0c": they must not share an engine cache.
#[cfg(all(feature = "ort", not(any(target_arch = "wasm32", target_os = "android"))))]
#[test]
fn tensorrt_engine_cache_key_separates_names_from_sizes() {
    let one = vec![("ab".to_string(), 0i64), ("c".to_string(), 7)];
    let other = vec![("a".to_string(), i64::from(b'b')), ("\0c".to_string(), 7)];
    assert_ne!(
        imp::tensorrt_cache_prefix(b"m", "1.32.0", &one, &[1], "0", 0, true),
        imp::tensorrt_cache_prefix(b"m", "1.32.0", &other, &[1], "0", 0, true)
    );
}

/// The engine cache key carries the provider options revision, so a cache built by an earlier provider setup is not
/// mistaken for one built with the current options.
#[cfg(all(feature = "ort", not(any(target_arch = "wasm32", target_os = "android"))))]
#[test]
fn tensorrt_engine_cache_key_tracks_provider_options_revision() {
    use sha2::{Digest, Sha256};

    assert_eq!(imp::trt_options::TENSORRT_OPTIONS_REVISION, 2);
    let prefix = imp::tensorrt_cache_prefix(b"model-v1", "1.32.0", &[], &[1, 3, 224, 224], "0", 0, true);
    let mut key = Sha256::new();
    key.update(b"tensorrt-engine-cache-v2\0");
    key.update(b"model-v1");
    key.update(b"1.32.0");
    key.update(b"0");
    key.update(0u32.to_le_bytes());
    key.update([1u8]);
    key.update(4usize.to_le_bytes());
    for dimension in [1usize, 3, 224, 224] {
        key.update(dimension.to_le_bytes());
    }
    key.update(0usize.to_le_bytes());
    let digest = key.finalize();
    let expected = digest.iter().take(16).map(|b| format!("{b:02x}")).collect::<String>();
    assert_eq!(prefix, expected);
}

/// The TensorRT provider asks for layer normalization in FP32 so engines do not fail to build on fused layer-norm
/// nodes; the cache path and prefix are still attached when caching is on, and the provider registration carries
/// those options.
#[cfg(all(feature = "ort", not(any(target_arch = "wasm32", target_os = "android"))))]
#[test]
fn tensorrt_provider_uses_fp32_layer_norm_fallback_and_keeps_engine_cache() {
    let _g = LIBRARY_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let shape = [1usize, 3, 224, 224];
    let cache_dir = std::env::temp_dir().join(format!("lc-onnxrt-trt-options-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache_dir);
    let rt = Runtime {
        version: Some("1.32.0".into()),
        library: PathBuf::from("onnxruntime.dll"),
        providers: vec![Provider::Cpu, Provider::TensorRt],
        webgpu: None,
        webgpu_missing: None,
    };
    let plan = imp::tensorrt_options_for(&rt, b"model-v1", &[], &shape, Some(&cache_dir), "cuda=;nvidia=");
    assert!(plan.options.layer_norm_fp32_fallback);
    assert!(plan.options.fp16);
    let prefix = imp::tensorrt_cache_prefix(b"model-v1", "1.32.0", &[], &shape, "cuda=;nvidia=", 0, true);
    assert_eq!(plan.options.cache_path.as_deref(), Some(cache_dir.to_str().expect("UTF-8")));
    assert_eq!(plan.options.cache_prefix.as_deref(), Some(prefix.as_str()));
    assert_eq!(plan.message, format!("Building TensorRT engine ({prefix}); later runs reuse the disk cache"));
    let provider = imp::TensorRtPlan::into_provider(plan.options.clone());
    assert_eq!(<ort::ep::TensorRT as ort::ep::ExecutionProvider>::NAME, "TensorrtExecutionProvider");
    let _ = provider;
    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn version_comes_from_the_build_info() {
    if !compiled_in() {
        lcc_testkit::skip!(Feature, "built without the `ort` feature");
        return;
    }
    assert_eq!(imp::parse_version("ORT Build Info: git-branch=rel-1.32.0, git-commit-id=abc").as_deref(), Some("1.32.0"));
    assert_eq!(imp::parse_version("garbage"), None);
    // Microsoft's PyPI 1.32.0 build names no branch
    assert_eq!(imp::parse_version("ORT Build Info: git-branch=HEAD, git-commit-id=fab30a4, build type=Release"), None);
    assert_eq!(imp::parse_version("rel-"), None);
}

#[test]
fn hostile_model_files_are_errors() {
    let _g = LIBRARY_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!("onnxrt-hostile-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let empty = dir.join("empty.onnx");
    std::fs::write(&empty, b"").unwrap();
    // (with no runtime these are the stub's answer: an error that says why there is none; with one, the runtime's)
    assert!(Session::load(&empty, Want::Cpu { threads: 1 }).is_err());
    assert!(Session::load(&dir.join("missing.onnx"), Want::Cpu { threads: 1 }).is_err());
    assert!(Session::from_bytes(&[], Want::Cpu { threads: 1 }).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// What ONNX Runtime makes of files that are not models: errors every time, never a panic, and a model that was
/// damaged but still reads gives an answer of the shape the model declares or an error.
#[test]
fn damaged_model_bytes_are_errors_or_still_answer_in_the_declared_shape() {
    let Some(_) = library() else { return };
    let good = proto::relu_double(2);
    for bytes in [vec![0xff; 64], good[..good.len() / 2].to_vec(), b"not an onnx file".to_vec()] {
        assert!(Session::from_bytes(&bytes, Want::Cpu { threads: 1 }).is_err(), "{} bytes of damage loaded", bytes.len());
    }
    for i in (0..good.len()).step_by(7) {
        let mut flipped = good.clone();
        flipped[i] ^= 0x5a;
        let ran = Session::from_bytes(&flipped, Want::Cpu { threads: 1 }).and_then(|s| s.run_one(Tensor::new(vec![1, 2], vec![1.0, -1.0])?));
        if let Ok(y) = ran {
            assert_eq!(y.data.len(), y.shape.iter().product::<usize>(), "byte {i} flipped: the answer does not fill its shape");
        }
    }
}

/// The library for the tests that run a model, or a skip.
///
/// The lock is held while the library is loaded: the library that is loaded is the one the saved path names, so a
/// test that changes the saved path must not run at the same time (#2330).
fn library() -> Option<&'static Runtime> {
    if !compiled_in() {
        lcc_testkit::skip!(Feature, "built without the `ort` feature");
        return None;
    }
    let _g = LIBRARY_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match runtime() {
        Ok(rt) => Some(rt),
        Err(e) => {
            lcc_testkit::skip!(Model, "no ONNX Runtime library ({e}); set {} to one", lcc_brand::env_var("ONNXRUNTIME"));
            None
        }
    }
}

#[test]
fn a_model_runs_on_the_cpu() {
    let Some(rt) = library() else { return };
    assert!(rt.providers.contains(&Provider::Cpu));
    let s = Session::from_bytes(&proto::relu_double(2), Want::Cpu { threads: 1 }).unwrap();
    assert_eq!(s.provider(), Provider::Cpu);
    assert_eq!(s.inputs(), ["x"]);
    assert_eq!(s.outputs(), ["y"]);
    let y = s.run_one(Tensor::new(vec![2, 3], vec![1.0, -1.0, 0.5, -0.5, 3.0, 0.0]).unwrap()).unwrap();
    assert_eq!(y.shape, vec![2, 3]);
    assert_eq!(y.data, vec![2.0, 0.0, 1.0, 0.0, 6.0, 0.0]);
    assert!(s.describe().starts_with("ONNX Runtime"));
    if let Some(v) = &rt.version {
        assert!(s.describe().contains(v.as_str()));
    }
}

/// `y = float(ids) + x`: an int64 input beside a float32 one, as a language model's token ids and embeddings.
fn mixed_inputs() -> Vec<u8> {
    use crate::graph::{Attr, Dim, Graph};
    let mut g = Graph::new();
    g.input_i64("ids", &[Dim::Fixed(1), Dim::Named("n")]);
    g.input("x", &[Dim::Fixed(1), Dim::Named("n")]);
    let f = g.node("Cast", &["ids"], &[Attr::Int("to", 1)]);
    g.node_named("Add", &[&f, "x"], &[], "y");
    g.output("y", &[Dim::Fixed(1), Dim::Named("n")]);
    g.finish("mixed", 17).unwrap()
}

#[test]
fn int64_inputs_run_and_the_wrong_type_is_refused() {
    let Some(_) = library() else { return };
    let s = Session::from_bytes(&mixed_inputs(), Want::Cpu { threads: 1 }).unwrap();
    assert_eq!(s.inputs(), ["ids", "x"]);
    assert_eq!(s.input_types(), [crate::Elem::I64, crate::Elem::F32]);
    let ids = crate::Input::i64(vec![1, 3], vec![1, 2, 40_000]).unwrap();
    let x = crate::Input::F32(Tensor::new(vec![1, 3], vec![0.5, 0.5, 0.5]).unwrap());
    let y = s.run_inputs(&[ids.clone(), x.clone()]).unwrap();
    assert_eq!(y[0].data, vec![1.5, 2.5, 40_000.5]);
    // the types swapped, or f32 everywhere: refused before the runtime sees them
    assert!(s.run_inputs(&[x.clone(), ids]).is_err());
    assert!(s.run(&[Tensor::new(vec![1, 3], vec![0.0; 3]).unwrap(), Tensor::new(vec![1, 3], vec![0.0; 3]).unwrap()]).is_err());
    assert!(crate::Input::i64(vec![2, 2], vec![1]).is_err());
}

#[test]
fn half_and_integer_inputs_and_weights_beside_the_model_work() {
    let Some(_) = library() else { return };
    let dir = std::env::temp_dir().join(format!("lcc-onnxrt-external-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let model = proto::mixed_external();
    std::fs::write(dir.join("mixed.onnx"), &model).unwrap();
    std::fs::write(dir.join("w.data"), half::f16::from_f32(3.0).to_le_bytes()).unwrap();
    // read into memory, the weight file can't be found
    assert!(Session::from_bytes(&model, Want::Cpu { threads: 1 }).is_err());
    let s = Session::load_file(&dir.join("mixed.onnx"), Want::Cpu { threads: 1 }).unwrap();
    assert_eq!(s.input_types(), [Elem::F16, Elem::I64]);
    assert_eq!(s.input_dims("h"), Some(&[-1i64][..]));
    assert_eq!(s.input_dims("nothing"), None);
    let y = s.run_inputs(&[Input::F32(Tensor::new(vec![3], vec![1.0, -0.5, 2.0]).unwrap()), Input::i64(vec![3], vec![1, 2, -1]).unwrap()]).unwrap();
    assert_eq!(y.len(), 1);
    assert_eq!(y[0].shape, vec![3]);
    assert_eq!(y[0].data, vec![3.0, -3.0, -6.0]);
    // the wrong type for an input is refused before the runtime sees it
    let e = s.run_inputs(&[Input::i64(vec![1], vec![1]).unwrap(), Input::i64(vec![1], vec![1]).unwrap()]).unwrap_err();
    assert!(e.to_string().contains("`h`"), "{e}");
    let e = s.run(&[Tensor::new(vec![1], vec![1.0]).unwrap(), Tensor::new(vec![1], vec![1.0]).unwrap()]).unwrap_err();
    assert!(e.to_string().contains("`n`"), "{e}");
    // no file, a folder, an empty file
    assert!(Session::load_file(&dir.join("missing.onnx"), Want::Cpu { threads: 1 }).is_err());
    assert!(Session::load_file(&dir, Want::Cpu { threads: 1 }).is_err());
    std::fs::write(dir.join("empty.onnx"), b"").unwrap();
    assert!(Session::load_file(&dir.join("empty.onnx"), Want::Cpu { threads: 1 }).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bad_inputs_are_errors() {
    let Some(_) = library() else { return };
    let s = Session::from_bytes(&proto::relu_double(2), Want::Cpu { threads: 1 }).unwrap();
    // the wrong number of inputs, the wrong rank
    assert!(s.run(&[]).is_err());
    let t = Tensor::new(vec![2], vec![1.0, 2.0]).unwrap();
    assert!(s.run(&[t.clone(), t.clone()]).is_err());
    assert!(s.run_one(t).is_err());
    // a tensor whose data does not fill its shape never reaches the runtime
    assert!(s.run(&[Tensor { shape: vec![2, 2], data: vec![1.0] }]).is_err());
    // still works afterwards
    assert!(s.run_one(Tensor::new(vec![1, 1], vec![1.0]).unwrap()).is_ok());
}

#[test]
fn the_gpu_is_tried_and_says_why_not() {
    let Some(rt) = library() else { return };
    match Session::from_bytes(&proto::relu_double(4), Want::Gpu) {
        Ok(s) => {
            assert!(s.provider().is_gpu());
            let y = s.run_one(Tensor::new(vec![1, 1, 1, 2], vec![-1.0, 1.5]).unwrap()).unwrap();
            assert_eq!(y.data, vec![0.0, 3.0]);
        }
        Err(e) => {
            assert!(!e.to_string().is_empty());
            lcc_testkit::skip!(Gpu, "no ONNX Runtime GPU provider here ({e}); {} has {:?}", rt.library.display(), rt.providers);
        }
    }
}

#[test]
fn sessions_run_from_many_threads() {
    let Some(_) = library() else { return };
    let s = std::sync::Arc::new(Session::from_bytes(&proto::relu_double(1), Want::Cpu { threads: 1 }).unwrap());
    let handles: Vec<_> = (0..4)
        .map(|i| {
            let s = s.clone();
            std::thread::spawn(move || s.run_one(Tensor::new(vec![1], vec![i as f32]).unwrap()).unwrap().data[0])
        })
        .collect();
    let got: Vec<f32> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(got, vec![0.0, 2.0, 4.0, 6.0]);
}

#[test]
fn a_fixed_input_shape_names_its_free_dimensions() {
    let Some(_) = library() else { return };
    let model = proto::relu_double(2);
    for want in [Want::Cpu { threads: 1 }, Want::Gpu] {
        let s = match Session::from_bytes_for_shape(&model, want, &[2, 3]) {
            Ok(s) => s,
            Err(e) if matches!(want, Want::Gpu) => {
                lcc_testkit::skip!(Gpu, "no ONNX Runtime GPU provider here ({e})");
                continue;
            }
            Err(e) => panic!("{e}"),
        };
        let y = s.run_one(Tensor::new(vec![2, 3], vec![1.0, -1.0, 0.5, -0.5, 3.0, 0.0]).unwrap()).unwrap();
        assert_eq!(y.data, vec![2.0, 0.0, 1.0, 0.0, 6.0, 0.0], "{}", s.describe());
    }
    // a shape of the wrong rank, or one beyond any tensor, is refused at load
    assert!(Session::from_bytes_for_shape(&model, Want::Cpu { threads: 1 }, &[2, 3, 4]).is_err());
    assert!(Session::from_bytes_for_shape(&model, Want::Cpu { threads: 1 }, &[1; 64]).is_err());
    // an empty shape fixes nothing
    let s = Session::from_bytes_for_shape(&model, Want::Cpu { threads: 1 }, &[]).unwrap();
    assert_eq!(s.run_one(Tensor::new(vec![1, 1], vec![1.0]).unwrap()).unwrap().data, vec![2.0]);
}

/// A file with a `VS_VERSION_INFO` resource for `version`, laid out as in the plug-in's DLLs (two bytes of padding
/// between the key's terminator and the fixed-info signature).
fn version_resource(version: [u16; 4]) -> Vec<u8> {
    let mut b = b"MZ\x90\x00 some header bytes".to_vec();
    b.extend("VS_VERSION_INFO".encode_utf16().flat_map(u16::to_le_bytes));
    b.extend([0, 0, 0, 0]);
    b.extend(0xFEEF_04BDu32.to_le_bytes());
    b.extend(0x0001_0000u32.to_le_bytes());
    b.extend(((u32::from(version[0]) << 16) | u32::from(version[1])).to_le_bytes());
    b.extend(((u32::from(version[2]) << 16) | u32::from(version[3])).to_le_bytes());
    b.extend([0; 40]);
    b
}

#[test]
fn file_versions_are_read_from_the_resource() {
    assert_eq!(file_version_in(&version_resource([1, 32, 0, 1116])), Some([1, 32, 0, 1116]));
    assert_eq!(file_version_in(&version_resource([1, 31, 0, 1029])), Some([1, 31, 0, 1029]));
    // hostile: nothing, no key, a key with no signature, a file cut short anywhere
    assert_eq!(file_version_in(&[]), None);
    assert_eq!(file_version_in(b"MZ just bytes"), None);
    let mut no_sig = version_resource([1, 32, 0, 0]);
    let sig = no_sig.len() - 40 - 16; // the signature's first byte
    no_sig[sig] ^= 0xff;
    assert_eq!(file_version_in(&no_sig), None);
    let full = version_resource([1, 32, 0, 0]);
    for cut in 0..full.len() {
        let _ = file_version_in(&full[..cut]);
    }
}

#[test]
fn a_newer_windows_webgpu_plug_in_is_refused() {
    let dir = std::env::temp_dir().join(format!("onnxrt-webgpu-version-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let newer = dir.join("newer.dll");
    let tested = dir.join("tested.dll");
    let unversioned = dir.join("unversioned.dll");
    std::fs::write(&newer, version_resource([1, 32, 0, 1116])).unwrap();
    std::fs::write(&tested, version_resource([1, 31, 0, 1029])).unwrap();
    std::fs::write(&unversioned, b"MZ").unwrap();
    let why = webgpu_refusal(&newer, true, false).unwrap();
    assert!(why.contains("1.32") && why.contains(&lcc_brand::env_var("ONNXRUNTIME_WEBGPU_UNTESTED")), "{why}");
    // the setting allows it, other systems don't care, the tested one goes ahead
    assert!(webgpu_refusal(&newer, true, true).is_none());
    assert!(webgpu_refusal(&newer, false, false).is_none());
    assert!(webgpu_refusal(&tested, true, false).is_none());
    // a file whose version cannot be told is refused, not waved through (the gate fails closed), unless the setting
    // or another system makes the gate not apply
    let why = webgpu_refusal(&unversioned, true, false).expect("an unversioned plug-in is refused on Windows");
    assert!(why.contains("unversioned.dll") && why.contains(&lcc_brand::env_var("ONNXRUNTIME_WEBGPU_UNTESTED")), "{why}");
    assert!(webgpu_refusal(&unversioned, true, true).is_none());
    assert!(webgpu_refusal(&unversioned, false, false).is_none());
    // a folder where the file should be cannot be read: refused too
    assert!(webgpu_refusal(&dir, true, false).is_some());
    // a file that is not there has nothing to register: ONNX Runtime says so itself
    assert!(webgpu_refusal(&dir.join("missing.dll"), true, false).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Windows gate's decision is made on every platform, though the Windows file read behind it cannot be tried here:
/// each way a version can be unknown refuses (except a missing file), and the tested version is the boundary.
#[test]
fn an_unknown_webgpu_plug_in_version_fails_closed() {
    let path = Path::new("plug-in.dll");
    let setting = lcc_brand::env_var("ONNXRUNTIME_WEBGPU_UNTESTED");
    for why in [PeVersionUnknown::Unreadable, PeVersionUnknown::TooLarge, PeVersionUnknown::NoVersionResource] {
        let refused = webgpu_verdict(path, Err(why)).unwrap_or_else(|| panic!("{why:?} must refuse"));
        assert!(refused.contains("plug-in.dll") && refused.contains(&setting), "names the file and the way out: {refused}");
        assert!(refused.contains(why.describe()), "says why: {refused}");
    }
    assert_eq!(webgpu_verdict(path, Err(PeVersionUnknown::Missing)), None, "nothing to register");
    // the tested version (1.31) goes ahead, the next minor and the next major do not, the build number does not matter
    let (major, minor) = WEBGPU_TESTED_WINDOWS;
    assert_eq!(webgpu_verdict(path, Ok([major, minor - 1, 0, 0])), None);
    assert_eq!(webgpu_verdict(path, Ok([major, minor, 9, 9])), None);
    assert!(webgpu_verdict(path, Ok([major, minor + 1, 0, 0])).is_some());
    assert!(webgpu_verdict(path, Ok([major + 1, 0, 0, 0])).is_some());
    assert_eq!(webgpu_verdict(path, Ok([major - 1, 99, 0, 0])), None);
}

/// Why a version is unknown is told apart by the file: not there, not readable, no resource, and a file that fills the
/// read cap (cut, so the resource may be past it).
#[test]
fn a_plug_in_file_says_why_its_version_is_unknown() {
    let dir = lcc_testkit::TempDir::new("lc-onnxrt-pe-why");
    assert_eq!(pe_version_of(&dir.join("missing.dll")), Err(PeVersionUnknown::Missing));
    assert_eq!(pe_version_of(&dir), Err(PeVersionUnknown::Unreadable), "a folder is not a file to read");
    let bare = dir.join("bare.dll");
    std::fs::write(&bare, b"MZ").unwrap();
    assert_eq!(pe_version_of(&bare), Err(PeVersionUnknown::NoVersionResource));
    let good = dir.join("good.dll");
    std::fs::write(&good, version_resource([1, 31, 0, 7])).unwrap();
    assert_eq!(pe_version_of(&good), Ok([1, 31, 0, 7]));
    assert_eq!(pe_file_version(&good), Some([1, 31, 0, 7]));
    assert_eq!(pe_file_version(&bare), None);
    // the cap: a read that stopped at it (length == cap) says so; one byte short of it was the whole file
    let whole = b"MZ some bytes";
    let len = whole.len() as u64;
    assert_eq!(pe_version_in(whole, len + 1), Err(PeVersionUnknown::NoVersionResource));
    assert_eq!(pe_version_in(whole, len), Err(PeVersionUnknown::TooLarge));
    // a version found in the part that was read is a version, cut or not
    let found = version_resource([1, 30, 0, 0]);
    assert_eq!(pe_version_in(&found, found.len() as u64), Ok([1, 30, 0, 0]));
}

/// The one rule that decides where the library comes from also says whether it came from the saved path: the answer
/// is read off the same decision, so the "restart needed" bookkeeping cannot disagree with what was tried.
#[test]
fn the_environment_names_the_library_before_the_saved_path_does() {
    use std::ffi::OsStr;
    let saved = Path::new("/saved/libonnxruntime.so");
    let env_lib = OsStr::new("/env/libonnxruntime.so");
    // (environment, saved path) -> the candidates are the saved path's
    let cases: [(Option<&OsStr>, Option<&Path>, bool); 8] = [
        (None, Some(saved), true),
        (Some(OsStr::new("")), Some(saved), true),     // an empty setting names nothing
        (Some(env_lib), Some(saved), false),           // the environment wins
        (Some(OsStr::new("off")), Some(saved), false), // `off` is the environment's choice too
        (Some(OsStr::new("0")), Some(saved), false),
        (None, None, false),
        (Some(env_lib), None, false),
        (Some(OsStr::new("")), None, false),
    ];
    for (env, saved, from_saved) in cases {
        let (found, flag) = library_plan_of(env, saved, None);
        assert_eq!(flag, from_saved, "{env:?} {saved:?}");
        // the flag is what the candidates say: they are exactly the saved path's, or they are not
        assert_eq!(saved.is_some_and(|p| found == [p.to_path_buf()]), flag, "{env:?} {saved:?}: {found:?}");
    }
    assert_eq!(library_plan_of(Some(env_lib), Some(saved), None).0, vec![PathBuf::from(env_lib)]);
    assert!(library_plan_of(Some(OsStr::new("off")), Some(saved), None).0.is_empty(), "off means nowhere, not the saved path");
}

#[test]
fn a_fifo_an_empty_file_and_a_folder_are_no_model_and_the_fifo_is_not_opened() {
    let dir = lcc_testkit::TempDir::new("lc-onnxrt-model-fifo");
    let fifo = dir.join("model.onnx");
    if !lcc_testkit::make_fifo(&fifo) {
        lcc_testkit::skip!(System, "mkfifo is not available");
        return;
    }
    let got = lcc_testkit::within(10, move || super::read_model(&fifo)).expect("a FIFO must not be opened");
    assert!(got.is_err());
    let empty = dir.join("empty.onnx");
    std::fs::write(&empty, b"").unwrap();
    assert!(super::read_model(&empty).is_err(), "an empty file");
    assert!(super::read_model(&dir).is_err(), "a folder");
    let fine = dir.join("fine.onnx");
    std::fs::write(&fine, b"x").unwrap();
    assert_eq!(super::read_model(&fine).unwrap(), b"x", "one byte is a file");
}

#[test]
fn a_version_is_not_read_from_a_fifo() {
    let dir = lcc_testkit::TempDir::new("lc-onnxrt-pe-fifo");
    let fifo = dir.join("onnxruntime.dll");
    if !lcc_testkit::make_fifo(&fifo) {
        lcc_testkit::skip!(System, "mkfifo is not available");
        return;
    }
    assert_eq!(lcc_testkit::within(10, move || super::pe_file_version(&fifo)).expect("a FIFO must not be opened"), None);
}

/// The pure decisions of `imp.rs`: no runtime library is needed to run them.
#[cfg(all(feature = "ort", not(any(target_arch = "wasm32", target_os = "android"))))]
mod decisions {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn a_fixed_input_shape_is_checked_against_the_model_and_shared_names_must_agree() {
        // names shared by two dimensions take the size both want
        assert_eq!(imp::resolve_fixed("x", &[-1, -1, -1], &["n", "h", "n"], &[4, 8, 4]).unwrap(), vec![("n".to_string(), 4), ("h".to_string(), 8)]);
        // one name, two sizes: it stays free, and stays free however many more times it appears
        assert_eq!(imp::resolve_fixed("x", &[-1, -1], &["n", "n"], &[4, 5]).unwrap(), vec![]);
        assert_eq!(imp::resolve_fixed("x", &[-1, -1, -1], &["n", "n", "n"], &[4, 5, 4]).unwrap(), vec![]);
        assert_eq!(imp::resolve_fixed("x", &[-1, -1, -1], &["n", "n", "n"], &[4, 4, 5]).unwrap(), vec![]);
        // other names are not touched by the clash
        assert_eq!(imp::resolve_fixed("x", &[-1, -1, -1], &["n", "n", "h"], &[4, 5, 6]).unwrap(), vec![("h".to_string(), 6)]);
        // unnamed free dimensions fix nothing
        assert_eq!(imp::resolve_fixed("x", &[-1, -1], &["", ""], &[4, 5]).unwrap(), vec![]);
        assert_eq!(imp::resolve_fixed("x", &[-1, -1], &[], &[4, 5]).unwrap(), vec![], "a model that names none");
        // a size the model fixes itself must be the one the caller gives
        assert_eq!(imp::resolve_fixed("x", &[3, -1], &["", "n"], &[3, 9]).unwrap(), vec![("n".to_string(), 9)]);
        let e = imp::resolve_fixed("x", &[3, -1], &["", "n"], &[4, 9]).unwrap_err();
        assert!(matches!(&e, Error::Load(m) if m.contains("`x`")), "{e}");
        // ...even when the model gives fewer names than dimensions
        assert!(imp::resolve_fixed("x", &[-1, 3], &["n"], &[4, 5]).is_err());
        // the rank must be the same; a size no tensor has is refused
        assert!(imp::resolve_fixed("x", &[-1, -1], &["a", "b"], &[1, 2, 3]).is_err());
        assert!(imp::resolve_fixed("x", &[-1], &["a"], &[usize::MAX]).is_err());
    }

    #[test]
    fn outputs_are_capped_in_rank_size_and_sign() {
        assert_eq!(imp::output_dims(&[2, 3], 6).unwrap(), vec![2, 3]);
        // the rank: 8 dimensions are taken, 9 are not (the caller hands over at most MAX_RANK + 1 of them)
        assert!(imp::output_dims(&[1; MAX_RANK], 1).is_ok());
        assert!(imp::output_dims(&[1; MAX_RANK + 1], 1).is_err());
        // the number of values: MAX_ELEMENTS are taken, one more is not
        assert!(imp::output_dims(&[1], MAX_ELEMENTS).is_ok());
        assert!(imp::output_dims(&[1], MAX_ELEMENTS + 1).is_err());
        assert!(imp::check_output_len(MAX_ELEMENTS).is_ok());
        assert!(imp::check_output_len(MAX_ELEMENTS + 1).is_err());
        // a negative dimension (a free one the model never settled) is an error, not a huge unsigned number
        assert!(imp::output_dims(&[2, -1], 2).is_err());
        assert!(imp::output_dims(&[i64::MIN], 0).is_err());
        assert_eq!(imp::output_dims(&[], 1).unwrap(), Vec::<usize>::new(), "a scalar output has no dimensions");
    }

    /// The coupling that makes `MAX_RANK` real for outputs: the runtime's shape reaches `output_dims` cut to
    /// `MAX_RANK + 1` dimensions, so one more than is allowed is seen as too long. Nothing here needs a runtime library.
    #[test]
    fn an_output_one_dimension_too_long_is_seen_as_too_long() {
        let ones = |n: usize| std::iter::repeat_n(1i64, n);
        assert_eq!(imp::output_dims_of(ones(MAX_RANK), 1).unwrap().len(), MAX_RANK, "8 dimensions are taken");
        for n in [MAX_RANK + 1, MAX_RANK + 2, 1000] {
            assert!(imp::output_dims_of(ones(n), 1).is_err(), "{n} dimensions are too many");
        }
        // a shape that never ends is bounded by the cut, not collected
        assert!(imp::output_dims_of(std::iter::repeat(1i64), 1).is_err());
        // what is taken is still checked: a negative dimension, and too many values
        assert!(imp::output_dims_of([2, -1], 2).is_err());
        assert!(imp::output_dims_of([1], MAX_ELEMENTS + 1).is_err());
        // and the order is kept
        assert_eq!(imp::output_dims_of([4, 3, 2], 24).unwrap(), vec![4, 3, 2]);
    }

    /// A model's declared rank: `MAX_RANK` is taken, one more is not.
    #[test]
    fn a_declared_rank_is_taken_up_to_the_limit() {
        assert!(imp::check_declared_rank("x", 0).is_ok());
        assert!(imp::check_declared_rank("x", MAX_RANK).is_ok());
        let e = imp::check_declared_rank("x", MAX_RANK + 1).unwrap_err();
        assert!(matches!(&e, Error::Load(m) if m.contains("`x`") && m.contains(&(MAX_RANK + 1).to_string())), "{e}");
        assert!(imp::check_declared_rank("x", usize::MAX).is_err());
    }

    #[test]
    fn half_precision_inputs_that_would_become_infinite_are_refused() {
        let ok = imp::to_f16("h", &[0.0, -1.5, 65504.0, -65504.0, 65519.0]).unwrap();
        assert_eq!(ok[2].to_f32(), 65504.0);
        // 65520 is the first value that rounds to infinity
        for bad in [65520.0f32, -65520.0, 1e30, f32::MAX] {
            let e = imp::to_f16("h", &[1.0, bad]).unwrap_err();
            assert!(matches!(&e, Error::Input(m) if m.contains("`h`")), "{bad}: {e}");
        }
        // values that already are not finite are the caller's, not a conversion's doing
        let through = imp::to_f16("h", &[f32::INFINITY, f32::NAN]).unwrap();
        assert!(through[0].is_infinite() && through[1].is_nan());
    }

    #[test]
    fn graphics_cards_are_tried_in_order_and_the_ones_the_runtime_lacks_say_so() {
        let all = [Provider::TensorRt, Provider::WebGpu, Provider::DirectMl, Provider::CoreMl, Provider::Cuda, Provider::Cpu];
        let os = Provider::gpu_candidates();
        // TensorRT first, only when preferred
        let (tried, why) = imp::gpu_plan(true, &all);
        assert_eq!(tried.first(), Some(&Provider::TensorRt));
        assert_eq!(&tried[1..], os.iter().filter(|p| all.contains(p)).copied().collect::<Vec<_>>().as_slice());
        assert!(why.len() == os.iter().filter(|p| !all.contains(p)).count());
        let (tried, _) = imp::gpu_plan(false, &all);
        assert!(!tried.contains(&Provider::TensorRt), "TensorRT is only tried when it is preferred");
        assert_eq!(tried, os.iter().filter(|p| all.contains(p)).copied().collect::<Vec<_>>());
        // a runtime with no graphics-card provider: nothing is tried, and each candidate says it is missing
        let (tried, why) = imp::gpu_plan(true, &[Provider::Cpu]);
        assert!(tried.is_empty());
        assert_eq!(why.len(), os.len() + 1);
        assert!(why[0].contains(Provider::TensorRt.label()), "{why:?}");
        // the CPU is never a graphics-card candidate
        assert!(!imp::gpu_plan(true, &all).0.contains(&Provider::Cpu));
        // TensorRT preferred but missing: the others are still tried, and it is named as missing
        let without: Vec<Provider> = all.iter().copied().filter(|p| *p != Provider::TensorRt).collect();
        let (tried, why) = imp::gpu_plan(true, &without);
        assert!(!tried.contains(&Provider::TensorRt));
        assert!(why.iter().any(|w| w.contains(Provider::TensorRt.label())));
    }

    #[test]
    fn the_tensorrt_cache_setting_is_read_as_written() {
        use imp::CacheSetting::{Default, Dir, Off};
        assert_eq!(imp::cache_setting(None), Default);
        assert_eq!(imp::cache_setting(Some(OsStr::new(""))), Default);
        assert_eq!(imp::cache_setting(Some(OsStr::new("  \t"))), Default);
        for off in ["off", "OFF", "Disabled", "disabled"] {
            assert_eq!(imp::cache_setting(Some(OsStr::new(off))), Off, "{off}");
        }
        assert_eq!(imp::cache_setting(Some(OsStr::new("/var/trt"))), Dir("/var/trt".into()));
        // a folder is used exactly as written, not trimmed, and a name that is not text is not altered
        assert_eq!(imp::cache_setting(Some(OsStr::new(" /var/trt "))), Dir(" /var/trt ".into()));
        assert_eq!(imp::cache_setting(Some(OsStr::new("offline"))), Dir("offline".into()));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let raw = OsStr::from_bytes(b"/var/trt-\xff\xfe");
            assert_eq!(imp::cache_setting(Some(raw)), Dir(std::path::PathBuf::from(raw)));
        }
    }

    /// A load that failed is remembered for the files it tried; other files are tried afresh (#2330).
    #[test]
    fn a_failed_load_is_remembered_for_the_files_it_tried_and_other_files_are_tried_again() {
        let _g = LIBRARY_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if imp::library_in_use() || lcc_brand::env_os("ONNXRUNTIME").is_some() {
            lcc_testkit::skip!(Model, "a runtime is loaded or named by the environment, so the saved path is not what is tried");
            return;
        }
        let dir = lcc_testkit::TempDir::new("lc-onnxrt-failed-load");
        let (one, two) = (dir.join("one-libonnxruntime"), dir.join("two-libonnxruntime"));
        std::fs::write(&one, b"this is not a shared library").unwrap();
        std::fs::write(&two, b"neither is this").unwrap();
        let why = |path: &std::path::Path| {
            set_library_override(Some(path.to_path_buf())).unwrap();
            runtime().err().map(|e| e.to_string()).unwrap_or_default()
        };
        let first = why(&one);
        let second = why(&two);
        assert!(first.contains("one-libonnxruntime"), "{first}");
        assert!(second.contains("two-libonnxruntime"), "another file is tried, not answered from the memory: {second}");
        // the first again: the same answer
        assert_eq!(why(&one), first);
        set_library_override(None).unwrap();
        assert!(!imp::library_in_use(), "a file that could not be loaded is not in use");
    }
}
