## Improvements

- **A publish run can be stopped:** its activity row shows `done/total` and a ✕. The `publish.run` command shows a row too, but the control port, the CLI and MCP run it in one step, so it can't be stopped from there. A stopped run, by the ✕, `activity.cancel` or Quit Anyway, ends between photos and still calls the service's `finish` (a plug-in's `publish.end` with `cancelled: true`); the photos already sent stay recorded, so the next run sends only the rest.
