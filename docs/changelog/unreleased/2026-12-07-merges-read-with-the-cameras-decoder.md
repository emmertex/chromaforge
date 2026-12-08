## Fixes

- **Merge and Enhance frames use the camera's chosen raw decoder:** `lcc_merge`'s loaders take the decode as a hook beside the repair hook, and every merge, Pixel Shift and Enhance caller passes `raw_decoder::decode_with` of the photo's own reader, so the decoder in the cache keys is the one that read the file. A camera's decoder choice is a key of its own (`raw_decoder::reader_for`), not every camera's at once, and a denoised product's name carries the camera body's confirmed pixels.
