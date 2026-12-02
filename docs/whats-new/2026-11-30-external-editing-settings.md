### A new External Editing page, and more ways to hand a photo over
- Settings gains its own External Editing page: the editors Photo ▸ Edit In offers, listed in one place. Add an editor, click its row, and fill in its name, application, launch options and the file it hands over. The Application field lists the photo editors found on this machine, with Browse… for anything else (issue #1315).
- New **Edit in Default Editor** hands the copy to the operating system's application for its file type.
- Copy formats now include PNG (8/16-bit), scene-linear OpenEXR (16/32-bit, Rec. 2020) and, for a raw, a DNG with the edits in its XMP. TIFF copies take 32-bit float, and the colour spaces gain Rec. 2020.
- Every editor can add **+XMP**: an Edit a Copy or Edit Original file gets the photo's metadata and edits as an XMP sidecar beside it, for raw developers that read Lightroom-style sidecars.
