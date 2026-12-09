### Merged DNGs keep the lens correction
- A merged DNG made from a raw file whose lens correction is a DNG 1.6 `WarpRectilinear2` now carries that correction. Before, it was written in a form the app itself then refused to read, so Enable Profile Corrections found nothing in the merged file.
