## Performance

- **Zoomed in, only what is on screen renders:** after an edit at 1:1 the visible part of the photo renders once,
  with the border its filters need, instead of a separate render for every 1024 px tile on screen and a ring of
  tiles around them. A pan renders just the strip that came into view, and an undo shows the earlier pixels at once.
- **The picture follows a slider drag zoomed in:** a large view drafts at half size while the slider moves and
  turns sharp when it rests, held or let go.
- **Fixed:** a drag render that took longer than a few dozen slider steps was thrown away, so the picture stood
  still until the slider was let go.
