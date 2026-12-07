## Performance

- **The subject model runs once per photo:** Subject and Background selections are kept with the library (`subject-masks/`), so an export of photos whose previews found their subject reads them back. The in-memory cache held the last 16 photos, so a large export ran the model again for nearly every photo. One lock around every model run became a lock per photo, so different photos run at once.
