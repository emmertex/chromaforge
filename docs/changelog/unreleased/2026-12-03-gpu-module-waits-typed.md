## Fixes

- **A slow AI Denoise, face or CLIP job on a healthy graphics card no longer switches the card off:** those modules waited on their own device and treated every failed wait, a timeout included, as a broken card. Only a lost device is retired now (a wait that panics, as the graphics library's do once a device is lost, counts as one whatever its message says); a timeout fails that one job (the processor redoes it).
- **A denoise tile or video frame too large for the card's workgroup limit fails that job, not the card:** the dispatch was handed to the device, which rejects it as a validation error and was then taken for failed.
