## Performance

- **Cancelling an export stops sooner:** an Original or DNG export of a large file checks for a cancel between its steps (location checks, raw decode, colour, write), and a JPEG file size fit or a gain map or HDR encode checks between its full-size encodes, so a cancelled photo no longer runs to the end of its stages.
