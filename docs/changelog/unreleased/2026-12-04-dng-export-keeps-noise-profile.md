## Fixes

- **A DNG exported or converted as DNG keeps its noise profile and render hints:** the `NoiseProfile`, `BayerGreenSplit` and `DefaultUserCrop` tags (which most phone, Leica and Pentax DNGs carry) and the render hints `BestQualityScale`, `DefaultBlackRender`, `ColorimetricReference`, `ShadowScale` and `AntiAliasStrength` were dropped when the DNG was written again, so other converters lost the camera's noise model and demosaic hint. They are now kept as the file states them. A lossy DNG, whose picture is demosaiced and scaled, does not carry them.
