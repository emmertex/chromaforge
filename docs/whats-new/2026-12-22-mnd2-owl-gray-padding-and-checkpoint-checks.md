### Describe without SAM 3 and Subject: padding and damaged model files
- The OWLv2 object finder behind Describe (when SAM 3 is not installed) pads a non-square photo with gray, as the model was trained, instead of black, so objects near the padded edge are found more reliably.
- A damaged or mismatched OWLv2 or BiRefNet (Subject) model file is now refused with an error that names the problem (wrong tensor shape, an oversized attention window, no attention heads, a normalisation layer of another kind) instead of loading and giving wrong results or running out of memory.
- A BiRefNet model file that stores a bias on its deformable convolutions now has it applied.
