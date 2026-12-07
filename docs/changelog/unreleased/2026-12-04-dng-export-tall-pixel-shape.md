## Fixes

- **A Nikon D1X or D1H raw exported as DNG keeps its pixel shape:** these cameras store the frame squashed 2:1 and the app stretches it on development, but the DNG written from one carried no `DefaultScale`, so the DNG read back (here and in other converters) was the squashed picture. The DNG now states the pixel shape; a lossy DNG, which stores the already stretched picture, is not stretched a second time.
