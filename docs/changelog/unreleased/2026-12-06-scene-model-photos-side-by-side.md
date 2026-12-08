## Performance

- **Sky, Landscape and People masks find two photos at once:** the scene model runs for each photo on its own, so an export runs it on both graphics cards side by side. Two renders of the same photo still share one run (#1969).
