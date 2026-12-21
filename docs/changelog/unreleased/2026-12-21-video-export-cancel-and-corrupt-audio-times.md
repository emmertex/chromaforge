## Fixes

- **Video: cancel and corrupt audio times:** the 16-bit PCM sound path of a ProRes (MOV) export checks Cancel as the AAC path does; playback takes an audio block that claims a gap of more than an hour as continuing the track instead of queueing that much silence.
