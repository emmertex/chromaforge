### White balance for Sony DSC-F828 and DSC-V3 raw files
- SRF raw files now get an as-shot white balance, estimated from the picture inside the file. Before, the app read every one as daylight (D65), whatever the light was. If you had already edited such a photo, its colours may change.
- The masked black columns at the edge of the sensor are no longer counted as part of the picture area, so a DNG exported from the file leaves them out too.
