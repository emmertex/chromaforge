## Develop

- **Raws keep the camera's midtones and shadows (process V17)** instead of rendering darker, and colourful dark frames no longer show blotchy noise. Photos on an older process keep their look.
  - The tone curve fitted to a raw's embedded camera JPEG is smoothed so it has no kinks (which posterized skin on some Sony bodies), and the smoothing lowered the curve through the shadows and midtones by up to a tenth of a stop, so such raws rendered darker than the camera and Lightroom (mid-grey 0.458 instead of the fitted 0.491 on a Canon EOS R5 C). The smoothed curve now keeps the fitted level along its whole length, without bringing the kinks back. On Lightroom's exports of eight R5 C test raws the default render is 1.5 levels closer on held-out shots (7.5 instead of 9.0 RMS). Process V17 only: photos on an older process keep the fit they had.
  - A dark frame from a Sony body in 12-bit uncompressed mode is no longer read on the wrong levels, which made it purple.
