## Fixes

- **Import from Another Library shows what it leaves out:** the preview counts records that couldn't be read, log changes that couldn't be applied and names in collections that are in neither library; `catalog.import` returns them as `readLeftOut`, `readEventsFailed` and `droppedTotal` (with `read` and `dropped`).
- **Test Integrity reports what a repair would change:** `catalog.checkIntegrity` returns `inconsistencies` (found at open, never changed), and the passed message says how many there are.
