## Import, export and formats

- **Importing a photo again gives the same Smooth Skin:** the faces that shape Smooth Skin and the Retouch parts are now found by the processor, from a picture the processor makes from the file, so each import of a photo gets the same ones and exports the same file (#1938). Before, the face finder and its picture used the graphics card or the processor depending on how busy the card was, and each places a face a little differently: of 60 photos imported twice on one RTX 4070 SUPER, 47 exported differently. Detect Faces still uses the graphics card.
