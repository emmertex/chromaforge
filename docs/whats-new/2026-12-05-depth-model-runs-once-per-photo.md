### The depth model runs once per photo at every size
- Lens Blur and Depth Range masks no longer run the depth model again when the same photo is shown larger, zoomed to 100% or exported; they reuse the depth map made for the photo, as the Subject and scene selections already did.
- A depth or selection result from a model that was replaced while it was still running is no longer kept for the new model.
