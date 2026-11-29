## Fixes

- **Update DNG and Adobe's DNGs:** Update DNG Preview & Metadata refused a DNG written by Adobe software only when its `Software` tag said "Adobe"; it now uses the camera database's list of Adobe's names (Lightroom, Camera Raw, DNG Converter, Photoshop), kept in one place (`lcc_raw::software`) that both read, in every directory of the file.
