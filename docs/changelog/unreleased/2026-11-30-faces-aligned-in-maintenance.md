## Library

- **Face suggestions after Face Maintenance:** since 26.48.1, Recognize Existing Faces, Rebuild All Embeddings and Rebuild Named Faces cut every face by its box instead of aligning it with the face model's landmarks, which made name suggestions far less reliable, above all with SFace (#1616). They align again, as the background scan does, and faces embedded in the meantime are embedded once more.
