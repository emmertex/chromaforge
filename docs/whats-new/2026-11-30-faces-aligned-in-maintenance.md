### Face Maintenance aligns faces again
- Since 26.48.1, Recognize Existing Faces, Rebuild All Embeddings and Rebuild Named Faces cut every face by its box instead of aligning it with the face model's landmarks, so name suggestions became far less reliable, above all with SFace (issue #1616). They align again, as the background scan always did.
- Faces embedded in the meantime are embedded once more after the update, because nothing recorded which way each was cut.
