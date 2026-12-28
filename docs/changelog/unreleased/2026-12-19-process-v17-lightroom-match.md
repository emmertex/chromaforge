## Develop

- **Process V17, closer to Lightroom Classic:** Highlights, Shadows, Exposure, Contrast, the Tone Curve and the Color Mixer respond as they do there. Edited photos keep their look until you choose Update to Current Process.
  - Highlights down brings back clipped skies with a smooth fade; clipped highlights keep one warm hue. Split Toning and Calibration follow measured responses. Video clips render at most at process V16.
  - Process V17: under a negative Exposure, a raw's bright tones near the sensor's clip render lighter than a plain gain puts them, as in Lightroom Classic exports (about +2.2 L* at the clip, +1 at one stop below it, nothing from 4.5 stops; fully from −1 EV, in proportion above), keeping their colour. Exposure 0 and above render exactly as before (`negev_lift`, CPU and GPU).
- **HDR starts with a Headroom of 2.3 stops**, Lightroom Classic's default. Edits that already have HDR on keep their value.
