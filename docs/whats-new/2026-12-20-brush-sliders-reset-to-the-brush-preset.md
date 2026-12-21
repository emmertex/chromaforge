### Brush sliders go back to the brush's own values
- A double click on a brush slider's name (Size, Feather, Flow, Density) now goes back to the brush's standard value (Size 15, Feather 50, Flow 60, Density 100); it used to go to the slider's lowest value. The brush, Auto Mask range and overlay Opacity sliders set their value with the same `ui.set` command a script or a control surface uses.
