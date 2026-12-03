## Fixes

- **Render to DNG with HDR:** the Export preview treats it as an HDR output, as the file written already is (highlights above white kept). Every format's bit depth, alpha and HDR behaviour now comes from one table, so the Export dialog, the preview and the encoders can no longer disagree.
