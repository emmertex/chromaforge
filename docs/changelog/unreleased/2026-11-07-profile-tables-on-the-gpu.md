## Performance

- **Photos with a detailed camera profile develop on the graphics card again** (process V17).
  - A photo whose camera profile has a hue/saturation map or a look table (a camera calibration, an imported `.dcp`, a DNG's own profile) applies those tables after the white balance since process V17, and that step ran on the processor, along with the rest of its stage, on every render. The graphics card now applies the tables itself, matching the processor to within 1 level in 8-bit output.
