## Fixes

- **A busy graphics card is told from a lost one by what failed, not by its message:** the readback compared the wait's error text with the text of a timeout to decide between "this render goes to the CPU" and "replace the device", so a rewording in the graphics library would have turned every slow export into a lost device (and, after five, no GPU). The failure is a typed value now.
- **A screenshot after the window's graphics device is lost reports it instead of crashing:** the screenshot/frame capture waited on the window's device directly, and the graphics library panics on a lost device; it also waited for the whole queue (an export's work too) instead of its own copy. It uses the same panic-safe wait as the renderer and waits for its own submission.
