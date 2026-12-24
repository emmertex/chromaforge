## Fixes

- **Face models and graphics cards:** the card check for the face detector and recognition nets runs on the card before it is published to other work (matching the people-model path), a card giving non-numeric values mid-run is dropped with a processor fallback, and the processor timing in the speed comparison no longer runs with the card attached.
- **tflite models:** an operator whose options table declares another kind than the operator takes is refused with an actionable error.
