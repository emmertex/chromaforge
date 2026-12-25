## Fixes

- **TensorRT face recognition:** TensorRT engines now keep layer-normalization Pow/Reduce nodes in FP32 so face recognition engine builds no longer fail on fused nodes and fall back to CPU; the engine cache key is revised so old engines are rebuilt (#2582).
- **External ONNX Runtime bundle across restarts:** a saved TensorRT bundle that is missing at startup is retried instead of being treated as configured, so the runtime is picked up once the folder is back (#2582).
