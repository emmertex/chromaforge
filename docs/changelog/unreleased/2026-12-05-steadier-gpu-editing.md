## Fixes

- **Steadier GPU editing on Windows:** a window resize during a slider drag keeps the render device, the device stages and the buffer pool stay within the card's memory, the windows and tiles of a zoomed view share the frame's colour noise model, and the GPU renderer uses a device of its own by default (#1937).
