## Fixes

- **Publishing Canon raws to Immich 4 works again**; their capture times were refused.
  - A photo's capture time goes to Immich as a UTC date-time with milliseconds, so a raw whose capture time has fractions of a second and no zone (as Canon raws record it) publishes instead of failing with "expected ISO 8601 datetime string" on Immich 4.0.1. The same goes for pushing sidecars and uploading versions. A publish run's failed photos and their reasons are now in the app log.
