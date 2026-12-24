### Graphics-card checks for face and people models
- A graphics card is only used for face and people models after its answers match the processor's on a test picture, and a card that returns a value that is not a number no longer passes that check.
- The check runs before the card is handed to the rest of the app, so a card that gets it wrong is never used for a photo in the meantime.
- A card that is measured slower than the processor for a model is remembered and not measured again for it.
- On Linux, TensorRT engines are kept in the app's cache folder under its lowercase name, so engines built before are built once more.
