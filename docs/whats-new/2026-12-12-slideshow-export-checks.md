### Slideshow export checks
- A slideshow export never replaces one of your photos' own files or their sidecars: if a frame, PDF or movie would be written onto one, the export stops before it writes anything and says which file it is (the app, the command line and the MCP server alike).
- A slideshow export that stops part way, because a photo can't be rendered or you cancelled it, removes the frames it had written, and says which photo failed.
- Slideshow files are named exactly as you asked, or the export says why it can't: a name with a slash, a colon or another character a file name can't hold, or a Windows device name, is refused instead of being quietly rewritten to another file. A JPEG slideshow `path` that is a file name (`show.jpg`), `size` together with `width` and `height`, and `codec` on a PDF or JPEG export are refused too.
- A misspelled or unknown setting or parameter in `slideshow.export`, `slideshow.renderSlide` or a `settings` change (`quailty`, `playback.slideDuration`) is refused with the names that are valid, instead of being ignored.
- A slide preview (`slideshow.renderSlide`) refuses a backdrop picture that can't be read, as the export does, instead of showing a slide without it.
- A backdrop picture must be a regular file of at most 256 MiB; a device or a pipe in its place no longer makes the app read until memory runs out.
- A slideshow movie is at most 4096 pixels a side and 4096 × 2304 pixels, so a very large size can no longer ask for gigabytes per frame.
- Two templates of the same name in different folders are reported when a command names that name, instead of the first one being used.
