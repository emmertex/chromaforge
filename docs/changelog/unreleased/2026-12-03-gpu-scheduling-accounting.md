## Fixes

- **Graphics-card scheduling stops being fooled by quick failures and small renders:** a successful GPU render is no longer thrown away and redone on the CPU because a different graphics card was waiting out a pause; a thumbnail no longer undoes the memory back-off an out-of-memory export just earned (eight of them restored the whole budget, so the next two large exports collided again); and a card that fails each export photo at once no longer counts the photo as work done, so it stops looking like the fastest and being offered the next one first.
