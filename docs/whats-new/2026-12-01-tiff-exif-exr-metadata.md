### Exported TIFFs carry EXIF; OpenEXR says what it leaves out
- A TIFF export now holds the camera details, capture time, GPS position, creator and copyright as EXIF as well as XMP, so programs that read only EXIF see them.
- OpenEXR files hold no metadata: an export that included some now says, per file, what it was written without.
