## Fixes

- **Huge healing spots:** a spot that needs more than half of the computer's memory is now left out, with a message, where rendering it could close the app. Your other edits still render.
  - The message comes once for a spot and names the first photos it was seen on; the same spot synced to other photos is not announced again.
  - Only a very large spot is left out: one that needs more than half of the computer's memory (on the web, 2 GB), or more than can be had at the time. A picture without its spot is not kept as a preview or thumbnail.
  - Judged by the spot's size at the photo's full resolution, so previews and exports leave out the same spots. An export larger than the photo needs more, and may leave out a spot the preview shows.
  - Update DNG Preview & Metadata leaves a file as it is rather than write a preview without its spot.
