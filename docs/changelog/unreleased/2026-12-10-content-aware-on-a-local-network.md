## Develop

- **Content-Aware Remove runs on a local AI network:** the old patch-copying fill smeared grass, blurred skin and piled
  wrong patches into the spot. The Content-Aware tool and a brushed Remove stroke now use MI-GAN (MIT licence, a 28 MB
  download that arrives the first time you use the tool), or LaMa (Apache-2.0, 208 MB, usually the cleanest
  result on large areas) when you download it and choose it in Settings > AI Models. Both run on this computer
  (LaMa on ONNX Runtime where the app has it, about ten times faster), on a window of your photo at the network's
  native size, and only the spot's own pixels are replaced at
  full resolution, so 24 MP photos work. The photo's grain is added back over the fill.
