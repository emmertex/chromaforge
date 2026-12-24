### Canon raws: levels, crop and white balance
- Canon sRAW and mRAW files read As Shot temperature and tint from the white balance the camera recorded, instead of from a neutral value unrelated to the scene. If you had already edited such a photo, its colours may change, and where the aspect crop now applies, masks and crops may sit differently.
- An in-camera aspect ratio now crops an sRAW or mRAW file when the file states it in the picture's own pixels and the camera's JPEG has the same shape.
- A CR2 with no measurable dark border takes the black level the camera recorded, where the app knows where to find it, so the picture is not washed out.
- A CR3 that states no black or white level no longer counts lit border columns or bright masked rows when measuring it.
- A C-RAW file from a camera whose black level the app doesn't recognise is decoded whole for thumbnails and quick previews, so these match the full picture.
- A CR2 with a damaged slice layout is reported as corrupt instead of opening as a scrambled picture.
- A CR2 whose image area runs past the sensor's right or bottom edge keeps its dark left and top borders out of the picture, as a CR3 does.
