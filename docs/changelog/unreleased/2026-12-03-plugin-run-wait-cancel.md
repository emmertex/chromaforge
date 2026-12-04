## Fixes

- **A replaced render stops waiting for another render's plug-in run:** a render that a newer edit had replaced still sat waiting for another render's full-resolution plug-in filter run to finish (an export's, say), holding its thread and queueing more behind it. The wait now ends when the render is cancelled.
