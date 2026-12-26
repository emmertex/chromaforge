//! TensorRT execution-provider options kept apart from the `ort` bindings so the decisions can be checked without
//! loading ONNX Runtime.

/// Revision of the TensorRT engine settings. It is part of the engine cache key, so raising it after changing the
/// options makes the next session build its engine afresh instead of loading one made with older settings.
pub(crate) const TENSORRT_OPTIONS_REVISION: u16 = 2;

/// Options for the TensorRT provider. `layer_norm_fp32_fallback` asks TensorRT to keep layer-normalization Pow and
/// Reduce nodes in FP32 instead of trying to build them as part of a fused FP16 engine, which fails on some models
/// and driver stacks (#2582).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TensorRtOptions {
    pub device_id: u32,
    pub fp16: bool,
    pub layer_norm_fp32_fallback: bool,
    pub engine_cache: bool,
    pub cache_path: Option<String>,
    pub cache_prefix: Option<String>,
}

impl TensorRtOptions {
    /// The baseline options for a session; engine caching is attached by [`Self::with_engine_cache`].
    pub fn new(device_id: u32, fp16: bool) -> Self {
        Self { device_id, fp16, layer_norm_fp32_fallback: true, engine_cache: false, cache_path: None, cache_prefix: None }
    }

    /// Turn on the ONNX Runtime engine cache with the folder and file prefix it writes and reads.
    pub fn with_engine_cache(mut self, path: &str, prefix: &str) -> Self {
        self.engine_cache = true;
        self.cache_path = Some(path.to_string());
        self.cache_prefix = Some(prefix.to_string());
        self
    }
}
