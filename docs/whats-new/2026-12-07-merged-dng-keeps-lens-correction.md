### Merged DNGs keep the lens correction
- A merged DNG made from a raw file whose lens correction is a DNG 1.6 `WarpRectilinear2` now carries that correction. Before, it was written in a form the app itself then refused to read, so Enable Profile Corrections found nothing in the merged file.
- A DNG whose lens or flat-field numbers are not finite, or are absurdly large, no longer fills the picture with black or garbage: those corrections are left out.
