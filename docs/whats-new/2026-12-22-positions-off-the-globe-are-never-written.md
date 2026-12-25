### Positions that are not places
- A GPS position that is not a place on the globe (a latitude past 90 or a longitude past 180, left by a damaged record) is now left out of the XMP packet and sidecar as well as the Exif and OpenEXR files, so a later Original export of that file is no longer refused for GPS it "can't read as a position". An altitude that is not a number is left out of all three.
