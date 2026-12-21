### A custom ONNX Runtime library can be chosen at any time
- Settings ▸ Performance ▸ External ONNX Runtime library or bundle folder: the library or bundle folder you choose is saved even when ONNX Runtime is already loaded, instead of being refused. The app says when it has to be started again for the new library to take effect.
- The row tells the saved path and the library in use apart, so it is clear which one the AI features use now and which one waits for the next start.
- ONNX Runtime is no longer loaded before an AI feature needs it, so a custom library can be chosen and checked right away.
- A library that failed to load is tried again with the path saved in the meantime, so a broken default can be replaced without a restart.
