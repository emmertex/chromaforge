### Exported TIFFs carry EXIF; HDR JPEG XL says PQ
- A TIFF export now holds the camera details, capture time, GPS position, creator and copyright as EXIF as well as XMP, so programs that read only EXIF see them.
- OpenEXR files hold no metadata: an export that included some now says, per file, what it was written without.
- An HDR JPEG XL export with **Lossless** on now says its colours are PQ, as a lossy one does; it used to declare them linear light, so other apps showed its tones wrongly.
