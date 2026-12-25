---
title: Process versions
description: How a photo's edit is interpreted, and Update to Current Process.
sidebar:
  order: 15
---

- Every photo remembers the **process** its settings were made with. New looks ship as a new process, so existing edits never change by themselves.
- **Update to Current Process Version** (**Settings** menu) moves a photo to the latest, **V17**; **Reset** also does. **Settings ▸ Process Version** sets any version on the open photo.
- V2: Highlights and Shadows keep fine detail. V3: Dehaze. V4: Sharpening Radius and Detail. V5: bright saturated colours keep hue. V6: AI Denoise amount. V7: Grain. V8: dithered 8-bit output, a gentler highlight roll-off, joint colour noise reduction. V9: Calibration primary Saturation no longer bends hue (blues). V10: the Tone Curve (strongest on red, green and blue channel curves) works in a fixed wide colour space before the export conversion, as in Lightroom, so an edit looks the same exported to sRGB, Display P3 or ProPhoto; Brightness and Levels move into that space with it, still before the curve. V11: Noise Reduction's Contrast slider works. V12: Heal matches colour and brightness from the edge of the spot. V13: high-ISO shadows stay neutral instead of turning magenta. V14: colour noise reduction keeps fine colour detail (small leaves, flowers in foliage), most of all in small exports, by filtering the camera sensor's own noise. V15: lens corrections, straightening, perspective and colour-fringe correction resample with a sharper filter (clamped Catmull-Rom, no halos): about 92 % of the fine detail is kept where bilinear kept about 80 %; slightly more of the sensor noise shows. V16: V14's colour noise reduction for pixel-shift, HDR and panorama merges too. V17: Lightroom Classic edits look much closer to Lightroom Classic. Highlights and Shadows follow each picture's own tones, clipped highlights fade smoothly into the recovered areas, the Tone Curve, Color Mixer and Calibration follow measured responses, and camera profiles apply after the white balance. Video clips render with V16 at most.
- V1 is frozen. Bug fixes land in place; deliberate changes of look do not.
