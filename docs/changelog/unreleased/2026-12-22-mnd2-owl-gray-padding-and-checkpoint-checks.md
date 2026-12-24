## Fixes

- **OWLv2 padding and model-file checks:** the OWLv2 object finder behind Describe pads non-square photos with gray as the reference does (it was black), and OWLv2 and BiRefNet model files with wrong tensor shapes, an oversized attention window, no attention heads or a non-batch-norm layer where one is expected are refused with a clear error instead of loading; a BiRefNet deformable-convolution bias is now applied.
