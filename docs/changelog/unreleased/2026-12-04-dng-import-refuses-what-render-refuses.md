## Import

- **A DNG the app cannot render is no longer imported as an editable raw:** the quick header read of a DNG skipped three checks the full decode applies, so a DNG with a compression the app does not read (LZW, PackBits and the like), an interleave factor outside 1 to 16, or a GoPro GPR with an unusable CFA pattern or several tiles was imported as editable and failed at its first render. These files are now recognised at import and show their embedded preview.
