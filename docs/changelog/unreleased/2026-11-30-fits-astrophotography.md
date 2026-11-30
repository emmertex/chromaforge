## Import, export and formats

- **FITS (astrophotography):** `.fits`, `.fit` and `.fts` files from astro cameras and stacking software import as raw photos: 8-, 16- and 32-bit integer and 32- and 64-bit floating-point samples, a monochrome frame, a colour-filter-array frame (demosaiced from the file's `BAYERPAT`, with `XBAYOFF` / `YBAYOFF`) or red, green and blue planes; the header's `DATE-OBS`, `EXPTIME`, `INSTRUME`, `OBJECT` and `FOCALLEN` fill the photo's metadata (#1604). Read by the app's own decoder on every platform. Suggested by @Under-The-Moonlight-Stars.
