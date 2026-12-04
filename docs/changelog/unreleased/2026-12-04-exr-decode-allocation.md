## Fixes

- **A huge or hostile EXR is refused instead of ending the program:** an EXR that claims a very large size now fails with a "too large" error when the memory cannot be had, instead of aborting the app (the web and 32-bit builds were exposed first). An EXR is also read straight into its colour and alpha storage, 16 bytes a pixel at the most, where it used to be read into a whole-picture buffer and copied (about twice that at its peak); the memory limit counts those 16 bytes, so an EXR of up to about 268 MP (2^28 pixels) opens with the default 4 GiB limit.
