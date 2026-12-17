### Layout image and graphic limits, Secondary Display Compare
- A layout image of 8000 by 8000 pixels (or anything over about 16 megapixels with a longest side under 8192) is now reduced before it is scaled, so it no longer takes about a gigabyte of memory to show; choosing several layout images in a row decodes only the last one.
- A graphic file over 256 MB (a layout image or a watermark logo) says it is over that limit. An EXR graphic over about 33 megapixels is no longer read: the limit counts 16 bytes a pixel for it, half the pixels of the other formats.
- The Secondary Display's Compare follows the selection, and no longer fixes the pair the main window's Compare opens with.
