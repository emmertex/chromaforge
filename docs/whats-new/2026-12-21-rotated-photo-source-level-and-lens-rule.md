### A photo turned with Rotate Left/Right gets the sharpness its crop needs; clips and Preview-only raws agree with their render
- A cropped photo that was turned a quarter (Rotate Left/Right) is shown and exported from a source sized for its turned frame, not for the unturned one, so a tight crop of a landscape photo turned upright no longer reads a source that is too small.
- The tools that place a position on the picture (Remove, Cable detect, Generative Fill, Expand edges) and the stand-in a loupe shows while a render is made treat a raw that is shown from its embedded preview as it renders, with no lens correction, as the sizes and masks already did.
- A clip carrying an edit its render doesn't draw (a vignette, say) now recognises its own latest picture as a stand-in.
