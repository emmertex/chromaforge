## Import, export and formats

- **Smooth Skin is the same on every graphics card:** the faces that shape Smooth Skin and the Retouch parts are now found by the processor, so a photo gets the same ones on every card and in every library, and exports the same file (#1938). The face finder had been on whichever card won a speed check, and each card places a face a little differently: of 60 photos imported once on an RTX 5070 and once on an RTX 4070 SUPER, 28 exported differently. Detect Faces still uses the graphics card.
