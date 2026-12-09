## Fixes

- **Quick Develop white balance:** an unknown mode is refused up front, listing the presets, rather than failing once per photo.
- **Remembered objects:** `concepts.find` checks the object, its file and SAM 2.1 before it selects the photo; a change that changes nothing writes nothing; a find reports `unreadableExamples` when some stored examples were left out.
