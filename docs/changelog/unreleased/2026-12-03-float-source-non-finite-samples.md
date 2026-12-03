## Fixes

- **One bad sample in an HDR file no longer blacks out the picture below it:** an EXR or float TIFF holding a single +infinity (or NaN) sample made Highlights/Shadows, Clarity, Texture and Dehaze turn the rest of its row and column to NaN, which renders black. Float files now read +infinity as the brightest value a half float can hold (65504) and NaN or −infinity as black, in the working space; finite samples are untouched.
