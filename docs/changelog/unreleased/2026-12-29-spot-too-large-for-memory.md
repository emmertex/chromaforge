## Fixes

- **Huge healing spots:** a spot needing more than half of the computer's memory could close the app. It is now left out on screen, with a message, and the photo can't be exported until the spot is smaller.
  - A photo with such a spot can't be exported, printed or used in a slideshow until the spot is made smaller or split. No file is written without it, and one already there is left as it was.
  - On screen your other edits still render. The message comes once for a spot and names the first photos it was seen on.
  - Only a very large spot is affected: one that needs more than half of the computer's memory (on the web, 2 GB), or more than can be had at the time. A picture without its spot is not kept as a preview or thumbnail.
  - Judged by the spot's size at the photo's full resolution, so previews and exports treat the same spots this way. An export larger than the photo needs more, and may fail on a spot the preview shows.
  - Update DNG Preview & Metadata leaves a file as it is rather than write a preview without its spot.
