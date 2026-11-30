## Fixes

- **Face scan GPU selection and device loss:** prevented duplicate enumerations of an integrated GPU from being treated as a second card for face models, honored cached slower-than-CPU face benchmark results on restart, and guarded `egui-wgpu` queue submission against panicking on `Lost` device errors (#1735).
