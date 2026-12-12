## Fixes

- **Face recognition:** a face box that no detection matches (a loose XMP box or a hand-drawn one) is aligned by the landmarks the face model finds inside it, instead of being cut by its box, which matched people far less reliably and could suggest the wrong person (#1616). A box the face model finds no face in is left out of matching. The face embedding cache is rebuilt once after updating; names and regions are unchanged.
