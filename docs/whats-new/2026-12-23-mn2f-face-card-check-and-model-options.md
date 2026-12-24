### Face-model graphics-card check and model-file options
- The graphics-card check for the face detector and face recognition now runs on the card before it is handed to the rest of the app, as it already did for people models: a card that gives wrong or non-numeric answers is never used for a photo while it is being checked.
- A card that returns non-numeric values while a face model is running is dropped and the photo is finished on the processor, instead of the run failing.
- A tflite model file whose operator settings are of a different kind than the operator needs is refused with a message naming the operator, instead of being read with unrelated values.
