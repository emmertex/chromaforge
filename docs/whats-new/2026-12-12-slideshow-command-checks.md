### Slideshow commands check what they are given
- `view.slideshow` names a photo that is not in the library (as `slideshow.export` does) instead of leaving it out, and `slideSecs` works as the alias of `interval` even when `interval` is null.
- The export buttons' commands (`slideshow.exportJpeg`, `exportPdf`, `exportVideo`) pass every parameter of `slideshow.export` on, so `template`, `settings` and `path` work and a misspelled one is refused. `size` is the long side for a video too. The export's first reply says `warning`, and the size of a video is the even size it is made at.
- The command list names the parameters of the slideshow export commands, in the app and without a window; without a window, `template` can also name a template of the earlier templates folder.
