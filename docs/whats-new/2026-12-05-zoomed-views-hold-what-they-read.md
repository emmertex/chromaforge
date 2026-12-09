### Zoomed views hold everything an effect reads around a window, and say when they cannot
- A zoomed-in view that is drawn in windows now grows each window by what the effects read around it in one defined order, so an AI-generated patch that lies just outside the window, within the reach of Defringe, is drawn whole instead of cut at the window's edge.
- When a window needs more than one render can hold (a spot that copies from far away, together with an effect's reach), the app keeps showing the whole-frame picture instead of a window that would differ from the export.
- Two windows that fall on the same part of the picture no longer render it twice.
