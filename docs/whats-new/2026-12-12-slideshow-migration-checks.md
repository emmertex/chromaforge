### Slideshow settings brought over from the earlier slideshow
- A template file from the earlier slideshow is read with a size limit that holds (256 KB): a file that is too large, or a folder, pipe or device in its place, is refused instead of being read whole. A folder of more than 1000 template files reads the first 1000 and says how many it left out.
- A template that has no name takes its file's name, as it did before, and a template whose `version` is not a whole number from 1 is refused instead of being read as if it were fine.
- A template's background picture is looked up in the library, as the settings' own was, instead of being dropped.
- Text overlays and the watermark keep the aperture of `{exposure}` (it becomes `{Exposure} at {Aperture}`), and `{iso}` and the other tokens the Slideshow module has keep working in any case. A token it doesn't have (`{folder}`, `{city}`, `{keywords}`, `{seq}`…) stays as typed.
- A title screen's text is drawn in the colour of the earlier identity plate unless the screen set its own, and a slide time with no fade time named still has the fade taken off it, as the earlier slideshow counted it.
- A colour written like `#+f+f+f` is no longer read as a colour, and a watermark text is cut at the same length as the other texts.
- The app remembers which libraries' earlier slideshow settings it has brought over for 256 libraries, each as a whole; past that the oldest library is forgotten entirely, so reopening one never brings a single section over again as a second, partly default template.
- A background task that ends unexpectedly says so in your language again ("… failed"), with what went wrong after it.
