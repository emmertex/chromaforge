## Fixes

- **The 8-bit picture that comes with an HDR render is the same on the graphics card as on the processor:** the card dithered it (a quarter of the pixels of a smooth gradient differed by one level, and the histogram made from it); the processor rounds. Both round.
- **A burnt-out video sample no longer turns white on the graphics card only:** positive infinity in a video frame was graded as white by the card and as black by the processor; both read it as black now, like NaN.
