## Fixes

- **Automatic XMP writing:** a sidecar the app has never read is no longer overwritten when it says something different or can't be read. The photo shows as a conflict until you read or save its metadata.
  - One case is not covered yet: a sidecar that could not be read during a Lightroom catalog import.
- **Changes not yet saved:** editing the capture time or a video's trim now shows the photo as changed in the catalog (once the app has read or saved its sidecar again), and so does a first save to a sidecar that failed.
  - A library saved by this version can no longer be opened by an older version of the app.
