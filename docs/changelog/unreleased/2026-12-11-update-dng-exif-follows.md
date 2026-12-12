## Fixes

- **Update DNG corrects the camera's date and location (#1638):** besides the XMP, Update DNG Preview & Metadata now rewrites the Exif `DateTimeOriginal` in place when the photo's full capture time differs, and drops the GPS directory when the location was cleared (blanking its bytes) or replaces it with a new one holding only the new latitude and longitude. A reader that takes Exif first no longer brings the old values back. The command's result reports `exifDate` and `exifGps` per file.
