### TensorRT recovers when an FP16 engine won't build
- TensorRT now retries a model at FP32 when it cannot build an FP16 engine (for example "failed to create engine from network for fused node"), so NVIDIA cards keep TensorRT instead of falling back to the slower path on every start (issue #2786).
- The face-recognition status shows whether TensorRT runs at FP16 or FP32.
